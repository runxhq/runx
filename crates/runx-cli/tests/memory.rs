//! `runx/memory` across calls, as a host drives it: what's kept, what an
//! index and a search give a turn, and what a correction or a disable changes
//! (memory.md, §9's memory row). Each test keeps entries in its own home and
//! reads them back from the CLI.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use serde_json::{Value, json};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// A workspace holding a copy of the package, and a home of its own.
pub(crate) struct Memory {
    pub(crate) root: PathBuf,
}

/// The run's authority over memory's streams: `targets` on `private`, read
/// and written, from the package as a workspace or the runx home binds it.
fn authority(targets: &[&str]) -> String {
    let targets = targets
        .iter()
        .flat_map(|target| {
            [
                format!("project:memory/{target}"),
                format!("runx/memory/{target}"),
            ]
        })
        .collect::<Vec<_>>();
    json!({"delegations": [{"connector": "private", "terms": [{
        "verbs": ["read", "write"],
        "bounds": {
            "operations": ["private/*"],
            "scopes": ["store.read", "store.append"],
            "targets": targets,
            "packages": ["project:memory", "runx/memory"],
        },
    }]}]})
    .to_string()
}

const EVERY_STREAM: &[&str] = &["said:*", "observed:*"];

impl Memory {
    pub(crate) fn new(name: &str) -> TestResult<Self> {
        let root = crate::support::temp_root(name);
        fs::create_dir_all(root.join("home"))?;
        let package = crate::support::repo_root()?.join("skills/memory");
        let copy = root.join("skills/memory");
        for entry in walk(&package)? {
            let relative = entry.strip_prefix(&package)?;
            fs::create_dir_all(
                copy.join(relative)
                    .parent()
                    .ok_or("a file has a directory")?,
            )?;
            fs::copy(&entry, copy.join(relative))?;
        }
        Ok(Self { root })
    }

    fn runx(&self, args: &[&str]) -> TestResult<Output> {
        Ok(crate::support::unsigned_runx_command_at(&self.root)
            .env("RUNX_CWD", &self.root)
            .args(args)
            .output()?)
    }

    /// `method` run with `inputs` under `targets`, its JSON output.
    fn run(&self, method: &str, inputs: Value, targets: &[&str]) -> TestResult<Value> {
        let file = format!("inputs-{method}.json");
        fs::write(self.root.join(&file), inputs.to_string())?;
        let output = self.runx(&[
            "skill",
            &format!("skills/memory#{method}"),
            "--inputs",
            &file,
            "--run-authority",
            &authority(targets),
            "--json",
        ])?;
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    fn completed(&self, method: &str, inputs: Value) -> TestResult<Value> {
        let ran = self.run(method, inputs, EVERY_STREAM)?;
        assert_eq!(ran["outcome"], "completed", "{ran}");
        Ok(ran["result"].clone())
    }

    /// The person's words, kept once a resume approves them.
    pub(crate) fn remember(&self, inputs: Value) -> TestResult<String> {
        let (result, _) = self.remember_shown(inputs)?;
        Ok(result["handle"].as_str().ok_or("no handle")?.to_owned())
    }

    /// The person's words, kept once a resume approves them: the run's
    /// result, and what the gate showed the person beside its reason.
    fn remember_shown(&self, inputs: Value) -> TestResult<(Value, Value)> {
        let paused = self.run("remember", inputs, EVERY_STREAM)?;
        assert_eq!(paused["status"], "needs_approval", "{paused}");
        let run_id = paused["run_id"].as_str().ok_or("no run id")?.to_owned();
        let read: Value =
            serde_json::from_slice(&self.runx(&["history", &run_id, "--json"])?.stdout)?;
        let shown = gate_summary(&read, "memory.remember")?;
        fs::write(
            self.root.join("approve.json"),
            crate::support::bind_resume(&read, json!({"approvals": {"memory.remember": true}}))?
                .to_string(),
        )?;
        let resumed: Value = serde_json::from_slice(
            &self
                .runx(&["resume", &run_id, "approve.json", "--json"])?
                .stdout,
        )?;
        assert_eq!(resumed["outcome"], "completed", "{resumed}");
        Ok((resumed["result"].clone(), shown))
    }

    /// What `method`'s gate `gate` asks the person, its run left waiting.
    fn asks(&self, method: &str, gate: &str, inputs: Value) -> TestResult<String> {
        let paused = self.run(method, inputs, EVERY_STREAM)?;
        assert_eq!(paused["status"], "needs_approval", "{paused}");
        let run_id = paused["run_id"].as_str().ok_or("no run id")?.to_owned();
        let read: Value =
            serde_json::from_slice(&self.runx(&["history", &run_id, "--json"])?.stdout)?;
        let mut stack = vec![&read];
        while let Some(value) = stack.pop() {
            match value {
                Value::Object(object) => {
                    if object.get("id").and_then(Value::as_str) == Some(gate)
                        && let Some(reason) = object.get("reason").and_then(Value::as_str)
                    {
                        return Ok(reason.to_owned());
                    }
                    stack.extend(object.values());
                }
                Value::Array(items) => stack.extend(items),
                _ => {}
            }
        }
        Err(format!("no gate {gate} in {read}").into())
    }

    /// A change a gate decides, approved on resume.
    pub(crate) fn approved(&self, method: &str, gate: &str, inputs: Value) -> TestResult<Value> {
        let paused = self.run(method, inputs, EVERY_STREAM)?;
        assert_eq!(paused["status"], "needs_approval", "{paused}");
        let run_id = paused["run_id"].as_str().ok_or("no run id")?.to_owned();
        let read: Value =
            serde_json::from_slice(&self.runx(&["history", &run_id, "--json"])?.stdout)?;
        fs::write(
            self.root.join("approve.json"),
            crate::support::bind_resume(&read, json!({"approvals": {gate: true}}))?.to_string(),
        )?;
        let resumed: Value = serde_json::from_slice(
            &self
                .runx(&["resume", &run_id, "approve.json", "--json"])?
                .stdout,
        )?;
        assert_eq!(resumed["outcome"], "completed", "{resumed}");
        Ok(resumed["result"].clone())
    }

    fn observe(&self, text: &str, date: &str) -> TestResult<String> {
        self.observe_with(observation(text, date))
    }

    fn observe_with(&self, inputs: Value) -> TestResult<String> {
        let kept = self.completed("observe", inputs)?;
        Ok(kept["handle"].as_str().ok_or("no handle")?.to_owned())
    }

    pub(crate) fn index(&self, max_characters: Option<u64>) -> TestResult<(Vec<Value>, bool)> {
        let (entries, omitted, _) = self.index_with(json!({}), max_characters)?;
        Ok((entries, omitted))
    }

    /// The index with `extra` inputs, its entries, whether it cut any, and
    /// whether the standing rules alone passed its budget.
    fn index_with(
        &self,
        extra: Value,
        max_characters: Option<u64>,
    ) -> TestResult<(Vec<Value>, bool, bool)> {
        let mut inputs = json!({"levels": [{"level": "personal"}]});
        if let Some(max) = max_characters {
            inputs["max_characters"] = json!(max);
        }
        for (name, value) in extra.as_object().ok_or("inputs are an object")? {
            inputs[name] = value.clone();
        }
        let result = self.completed("index", inputs)?;
        Ok((
            entries(&result["entries"])?,
            result["entries_omitted"] == true,
            result["over_budget"] == true,
        ))
    }

    /// What the store counted while the index of the personal streams ran,
    /// from a process that ran it alone.
    fn counted_index(&self) -> TestResult<Value> {
        fs::write(
            self.root.join("inputs-index.json"),
            json!({"levels": [{"level": "personal"}]}).to_string(),
        )?;
        let counts = self.root.join("counts.json");
        let output = crate::support::unsigned_runx_command_at(&self.root)
            .env("RUNX_CWD", &self.root)
            .env("RUNX_PERF_COUNTS_PATH", &counts)
            .args([
                "skill",
                "skills/memory#index",
                "--inputs",
                "inputs-index.json",
                "--run-authority",
                &authority(EVERY_STREAM),
                "--json",
            ])
            .output()?;
        let ran: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(ran["outcome"], "completed", "{ran}");
        Ok(serde_json::from_slice(&fs::read(&counts)?)?)
    }

    fn search(&self, query: &str) -> TestResult<Vec<Value>> {
        let result = self.completed(
            "search",
            json!({"levels": [{"level": "personal"}], "query": query}),
        )?;
        entries(&result["entries"])
    }
}

fn walk(directory: &Path) -> TestResult<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            files.extend(walk(&path)?);
        } else {
            files.push(path);
        }
    }
    Ok(files)
}

/// A packet output's entries, as the run's result holds them: its data.
fn entries(value: &Value) -> TestResult<Vec<Value>> {
    Ok(value
        .as_array()
        .ok_or_else(|| format!("no entries in {value}"))?
        .clone())
}

/// The handle of each entry a result shows: a search's or a write's entries
/// each by its own, and an index's by each entry its groups' data holds.
pub(crate) fn handles(entries: &[Value]) -> Vec<&str> {
    entries
        .iter()
        .flat_map(|entry| match entry["data"]["entries"].as_array() {
            Some(shown) => shown
                .iter()
                .filter_map(|shown| shown["handle"].as_str())
                .collect::<Vec<_>>(),
            None => entry["data"]["handle"].as_str().into_iter().collect(),
        })
        .collect()
}

/// The start of `handle`'s key an index line shows when no other line of
/// its stream starts alike: its first 8 characters, and its version.
fn line_key(handle: &str) -> String {
    let (_, key) = handle.split_once('#').unwrap_or_default();
    let (key, version) = key.rsplit_once('@').unwrap_or_default();
    format!("{}@{version}", &key[..8])
}

/// How many characters an index holds: its groups' headers and lines.
fn characters(index: &[Value]) -> usize {
    lines(index)
        .iter()
        .map(|summary| summary.chars().count())
        .sum()
}

/// The person's words as they gave them, plain memory, shown by the line
/// `summary`.
fn words(text: &str) -> Value {
    said(text, text, "confirmed_memory")
}

/// The person's words with the line the index shows for them and their
/// purpose.
pub(crate) fn said(text: &str, summary: &str, purpose: &str) -> Value {
    json!({"level": "personal", "text": text, "summary": summary, "purpose": purpose, "date": "2026-11-08", "sources": ["conversation"]})
}

/// An observation dated `date`, shown by its own text.
fn observation(text: &str, date: &str) -> Value {
    json!({"level": "personal", "text": text, "summary": text, "date": date, "sources": ["fixture"]})
}

/// Each group of an index as a turn reads it: its header and its lines.
fn lines(entries: &[Value]) -> Vec<&str> {
    entries
        .iter()
        .filter_map(|entry| entry["summary"].as_str())
        .collect()
}

/// What the gate `gate` a run waits on shows beside its reason, as the run's
/// read holds it.
fn gate_summary(read: &Value, gate: &str) -> TestResult<Value> {
    let mut found = None;
    let mut stack = vec![read];
    while let Some(value) = stack.pop() {
        match value {
            Value::Object(object) => {
                if object.get("id").and_then(Value::as_str) == Some(gate)
                    && let Some(summary) = object.get("summary")
                {
                    found = Some(summary.clone());
                }
                stack.extend(object.values());
            }
            Value::Array(items) => stack.extend(items),
            _ => {}
        }
    }
    found.ok_or_else(|| format!("no gate {gate} in {read}").into())
}

/// The index is a group per stream and purpose under a header,
/// `memory:<stream>`, and a line is the start of its entry's key, its
/// version, its date and the summary its writer wrote for recall. A person's
/// words rank above an observation, even one kept after them.
#[test]
fn the_index_puts_the_persons_words_first_each_line_dated() -> TestResult {
    let memory = Memory::new("runx-memory-index")?;
    let said = memory.remember(said(
        "I take my tea black, no sugar, and never before nine in the morning.",
        "How I take my tea",
        "confirmed_memory",
    ))?;
    let observed = memory.observe("The build runs on Node 26.", "2026-11-09")?;
    let (index, omitted) = memory.index(None)?;
    assert!(!omitted);
    assert_eq!(handles(&index), [said.as_str(), observed.as_str()]);
    assert_eq!(
        index[0]["summary"],
        format!(
            "memory:said:personal\n{} 2026-11-08 How I take my tea",
            line_key(&said)
        )
    );
    assert_eq!(
        index[0]["data"]["entries"][0]["text"],
        "I take my tea black, no sugar, and never before nine in the morning."
    );
    assert_eq!(index[0]["labels"]["purpose"], "confirmed_memory");
    assert_eq!(index[0]["labels"]["trust"], "person_confirmed");
    assert_eq!(index[1]["labels"]["purpose"], "observation");
    assert_eq!(index[1]["labels"]["trust"], "untrusted_evidence");
    for entry in &index {
        assert_eq!(entry["labels"]["sharing"], "configured_model");
        assert!(entry["origin"].get("run_id").is_none(), "{entry}");
    }
    Ok(())
}

/// A date in an entry's data can't reorder the index: it's the fact's date,
/// and the index orders by when each was kept.
#[test]
fn an_entrys_date_never_reorders_the_index() -> TestResult {
    let memory = Memory::new("runx-memory-dates")?;
    let first = memory.observe("Kept first, dated far ahead.", "2099-01-01")?;
    let second = memory.observe("Kept second, dated long ago.", "1999-01-01")?;
    let (index, _) = memory.index(None)?;
    assert_eq!(handles(&index), [second.as_str(), first.as_str()]);
    Ok(())
}

/// A correction is the entry's next version: search finds only the corrected
/// words, even for a query the old words match best, and reading history is
/// explicit.
#[test]
fn search_finds_the_corrected_words_and_read_reaches_the_old() -> TestResult {
    let memory = Memory::new("runx-memory-correct")?;
    let kept = memory.remember(words("I take my tea black."))?;
    let corrected = memory.approved(
        "correct",
        "memory.correct",
        json!({"handle": kept, "text": "I take my coffee with milk.", "summary": "I take my coffee with milk.", "purpose": "confirmed_memory", "date": "2026-11-09", "sources": ["conversation"]}),
    )?;
    let corrected = corrected["handle"].as_str().ok_or("no handle")?;
    assert!(corrected.ends_with("@2"), "{corrected}");
    assert!(memory.search("tea black")?.is_empty());
    assert_eq!(handles(&memory.search("coffee")?), [corrected]);
    let read = memory.completed("read", json!({"handle": kept}))?;
    // The entry, as its packet's data.
    assert_eq!(read["entry"]["data"]["text"], "I take my tea black.");
    Ok(())
}

/// A disabled entry stops applying: the index and search leave it out, and
/// the record keeps it. Its gate names it by its words.
#[test]
fn a_disabled_entry_leaves_the_index_and_search() -> TestResult {
    let memory = Memory::new("runx-memory-disable")?;
    let kept = memory.remember(words("I take my tea black."))?;
    // The person is asked about the entry by what it says, never its handle.
    assert_eq!(
        memory.asks(
            "disable",
            "memory.disable",
            json!({"handle": kept, "reason": "No longer true."})
        )?,
        "Stop \"I take my tea black.\" applying, because: No longer true."
    );
    let disabled = memory.approved(
        "disable",
        "memory.disable",
        json!({"handle": kept, "reason": "No longer true."}),
    )?;
    assert!(
        disabled["handle"]
            .as_str()
            .is_some_and(|handle| handle.ends_with("@2"))
    );
    assert!(memory.index(None)?.0.is_empty());
    assert!(memory.search("tea")?.is_empty());
    let read = memory.completed("read", json!({"handle": kept}))?;
    // The entry, as its packet's data.
    assert_eq!(read["entry"]["data"]["text"], "I take my tea black.");
    Ok(())
}

/// Past its budget the index says it cut entries, and every line it shows
/// holds its summary, headers counted with them; search still finds a cut
/// entry.
#[test]
fn a_cut_index_says_so_and_search_still_finds_what_it_cut() -> TestResult {
    let memory = Memory::new("runx-memory-budget")?;
    let oldest = memory.observe(
        "The oldest observation mentions a lighthouse.",
        "2026-11-01",
    )?;
    for day in 2..=6 {
        memory.observe(
            &format!("Observation from day {day}."),
            &format!("2026-11-0{day}"),
        )?;
    }
    let (index, omitted) = memory.index(Some(256))?;
    assert!(omitted);
    assert!(!index.is_empty());
    assert!(!handles(&index).contains(&oldest.as_str()));
    assert!(characters(&index) <= 256, "{index:?}");
    assert!(
        lines(&index)
            .iter()
            .flat_map(|group| group.lines().skip(1))
            .all(|line| line.ends_with('.')),
        "{index:?}"
    );
    assert_eq!(handles(&memory.search("lighthouse")?), [oldest.as_str()]);
    Ok(())
}

/// Two brands in one home don't mix, and a term on one can't read the other.
#[test]
fn a_term_on_one_brand_reads_nothing_of_another() -> TestResult {
    let memory = Memory::new("runx-memory-brands")?;
    let brand = |name: &str, text: &str| {
        memory.completed(
            "observe",
            json!({"level": "brand", "brand": name, "text": text, "summary": text, "date": "2026-11-09", "sources": ["fixture"]}),
        )
    };
    let nitrosend = brand("nitrosend", "Nitrosend sends from its own domain.")?;
    brand("sourcey", "Sourcey publishes reports weekly.")?;
    let handle = nitrosend["handle"].as_str().ok_or("no handle")?;
    // The stream a handle names, which carries the workspace's id.
    let stream = handle
        .strip_prefix("memory:")
        .and_then(|rest| rest.split_once('#'))
        .map(|(stream, _)| stream)
        .ok_or("a handle names its stream")?;
    assert!(
        stream.starts_with("observed:brand:ws_") && stream.ends_with(":nitrosend"),
        "{stream}"
    );
    let levels =
        json!([{"level": "brand", "brand": "nitrosend"}, {"level": "brand", "brand": "sourcey"}]);
    let read = memory.run("index", json!({"levels": levels}), &[stream])?;
    assert_eq!(read["outcome"], "completed", "{read}");
    let index = entries(&read["result"]["entries"])?;
    assert_eq!(handles(&index), [handle]);
    Ok(())
}

/// The index's listing steps every row it visits and counts it, the
/// disabled entries it passes over included, so its rows visited are the
/// rows its query plan walks (journey 5).
#[test]
fn the_index_counts_every_row_it_visits_the_ones_it_passes_over_included() -> TestResult {
    let memory = Memory::new("runx-memory-rows")?;
    memory.observe("The first observation.", "2026-11-01")?;
    let second = memory.observe("The second observation.", "2026-11-02")?;
    memory.observe("The third observation.", "2026-11-03")?;
    memory.approved(
        "disable",
        "memory.disable",
        json!({"handle": second, "reason": "No longer true."}),
    )?;
    assert_eq!(handles(&memory.index(None)?.0).len(), 2);
    let counted = memory.counted_index()?;
    assert_eq!(counted["store_key_rows_visited"], 3, "{counted}");
    assert_eq!(counted["store_key_rows_passed_over"], 1, "{counted}");
    Ok(())
}

/// A contact memory already holds is drafted as known: cold-outreach's
/// prepare has ghostwrite search memory for its recipient at the levels its
/// caller names, under a term that reads memory, and the draft is given what
/// memory observed, labelled by memory's own run. Named no levels, it searches
/// nothing and its draft is given none, as before (plans 390a69f).
#[test]
fn a_known_contact_is_drafted_as_known() -> TestResult {
    let memory = Memory::new("runx-memory-outreach")?;
    let observed = "Morgan at Example SaaS asked to hear back after their launch in December.";
    let term = |packages: &[&str]| {
        json!({"delegations": [{"connector": "private", "terms": [{
            "verbs": ["read", "write"],
            "bounds": {
                "operations": ["private/*"],
                "scopes": ["store.read", "store.append"],
                "targets": ["runx/memory/said:*", "runx/memory/observed:*"],
                "packages": packages,
            },
        }]}]})
        .to_string()
    };
    fs::write(
        memory.root.join("observe.json"),
        json!({"level": "personal", "text": observed, "summary": "Morgan asked to hear back after their December launch", "date": "2026-10-20", "sources": ["crm:morgan"]})
            .to_string(),
    )?;
    let kept: Value = serde_json::from_slice(
        &memory
            .runx(&[
                "skill",
                "runx/memory#observe",
                "--inputs",
                "observe.json",
                "--run-authority",
                &term(&["runx/memory"]),
                "--json",
            ])?
            .stdout,
    )?;
    assert_eq!(kept["outcome"], "completed", "{kept}");

    let prepare = format!(
        "{}#prepare",
        crate::support::repo_root()?
            .join("skills/cold-outreach")
            .display()
    );
    // The request ghostwrite's writer waits on for cold-outreach, with `levels` named and
    // the run under `authority`.
    let draft = |levels: Option<Value>, authority: Option<String>| -> TestResult<String> {
        let mut inputs = json!({
            "sender": {"name": "Example Ops", "from_address": "ops@example.com", "reply_to": "ops@example.com"},
            "prospect": {"email": "morgan@example.org", "name": "Morgan", "company": "Example SaaS"},
            "audience": "engineering maintainers",
            "purpose": "Offer a relevant release-automation review.",
            "offer": "A source-bound build notification workflow.",
            "required_footer": "Example Ops - reply to opt out.",
            "contact_policy": {"recipient": "morgan@example.org", "status": "eligible", "suppressed": false, "policy_id": "fixture:demo", "evidence_ids": ["fixture:explicit-demo-consent"]},
            "facts": ["The fictional prospect is evaluating release automation."],
        });
        if let Some(levels) = levels {
            inputs["memory"] = levels;
        }
        fs::write(memory.root.join("prepare.json"), inputs.to_string())?;
        let mut args = vec![
            "skill",
            prepare.as_str(),
            "--inputs",
            "prepare.json",
            "--json",
        ];
        if let Some(authority) = authority.as_deref() {
            args.extend(["--run-authority", authority]);
        }
        let paused: Value = serde_json::from_slice(&memory.runx(&args)?.stdout)?;
        assert_eq!(paused["status"], "needs_agent", "{paused}");
        let request = paused["artifacts"][0]["path"]
            .as_str()
            .ok_or("the draft's request")?;
        Ok(fs::read_to_string(request)?)
    };
    let known = draft(
        Some(json!([{"level": "personal"}])),
        Some(term(&[
            "runx/memory",
            "project:cold-outreach",
            "project:ghostwrite",
        ])),
    )?;
    assert!(known.contains(observed), "{known}");
    assert!(
        known.contains(r#""trust":"untrusted_evidence""#),
        "memory's own label: {known}"
    );
    let unasked = draft(None, None)?;
    assert!(!unasked.contains(observed), "{unasked}");
    Ok(())
}

/// The person's standing rules, their words kept as a mandate or a
/// procedure, come first, every one, oldest first, whatever their age, and
/// read to a turn with that purpose. A rule disabled, or corrected into plain
/// memory, leaves them.
#[test]
fn standing_rules_come_first_oldest_first_whatever_their_age() -> TestResult {
    let memory = Memory::new("runx-memory-rules")?;
    let mandate = memory.remember(said(
        "Always copy Sam on anything sent to a customer.",
        "Copy Sam on customer mail",
        "mandate",
    ))?;
    let fact = memory.remember(words("I take my tea black."))?;
    let procedure = memory.remember(said(
        "To ship, tag the release, then post the notes.",
        "How to ship",
        "procedure",
    ))?;
    let observed = memory.observe("The build runs on Node 26.", "2026-11-09")?;
    let (index, omitted) = memory.index(None)?;
    assert!(!omitted);
    assert_eq!(
        handles(&index),
        [
            mandate.as_str(),
            procedure.as_str(),
            fact.as_str(),
            observed.as_str()
        ]
    );
    // Each purpose sits under a header of its own.
    assert_eq!(index[0]["labels"]["purpose"], "mandate");
    assert_eq!(index[1]["labels"]["purpose"], "procedure");
    assert_eq!(index[2]["labels"]["purpose"], "confirmed_memory");
    assert_eq!(index[3]["labels"]["purpose"], "observation");
    for entry in &index[..3] {
        assert_eq!(entry["labels"]["trust"], "person_confirmed");
    }
    // A correction into plain memory moves the rule among the facts, newest
    // first, and a disabled rule is gone.
    let corrected = memory.approved(
        "correct",
        "memory.correct",
        json!({"handle": mandate, "text": "Copy Sam on customer mail when you can.", "summary": "Copy Sam when you can", "purpose": "confirmed_memory", "date": "2026-11-09", "sources": ["conversation"]}),
    )?;
    let corrected = corrected["handle"].as_str().ok_or("no handle")?.to_owned();
    memory.approved(
        "disable",
        "memory.disable",
        json!({"handle": procedure, "reason": "We ship differently now."}),
    )?;
    let (index, _) = memory.index(None)?;
    assert_eq!(
        handles(&index),
        [corrected.as_str(), fact.as_str(), observed.as_str()]
    );
    assert_eq!(index[0]["labels"]["purpose"], "confirmed_memory");
    Ok(())
}

/// Past its budget, facts stop whole in rank order: the first that doesn't
/// fit ends them, and every line shown holds its summary. A standing rule's
/// line never goes: when the rules alone pass the budget, their summaries go,
/// newest first, every rule's line shows, and the index says so.
#[test]
fn a_budget_stops_facts_whole_and_never_cuts_a_rules_line() -> TestResult {
    let memory = Memory::new("runx-memory-rule-budget")?;
    let summary = |index: usize| {
        format!(
            "Rule {index}, which the person gave as a mandate, and which every index shows first, whatever its age."
        )
    };
    let rules = [
        memory.remember(said("Copy Sam on customer mail.", &summary(0), "mandate"))?,
        memory.remember(said("Sign off as Kam.", &summary(1), "mandate"))?,
    ];
    let mut facts = Vec::new();
    for day in 1..=4 {
        facts.push(memory.observe(
            &format!("Observation from day {day}."),
            &format!("2026-11-0{day}"),
        )?);
    }
    // Every line whole, then one character less: the lowest-ranked fact,
    // the oldest, goes whole, and every other line keeps its summary.
    let (whole, omitted, over) = memory.index_with(json!({}), Some(4096))?;
    assert!(!omitted && !over);
    let full = characters(&whole);
    let (cut, omitted, over) = memory.index_with(json!({}), Some(full as u64 - 1))?;
    assert!(omitted && !over);
    let mut kept = handles(&whole);
    kept.retain(|handle| *handle != facts[0].as_str());
    assert_eq!(handles(&cut), kept);
    assert!(characters(&cut) < full);
    // Room for the rules whole and nothing more: every fact goes.
    let rules_alone = characters(&whole[..1]);
    assert!(rules_alone >= 256, "{rules_alone}");
    let (only_rules, omitted, over) = memory.index_with(json!({}), Some(rules_alone as u64))?;
    assert!(omitted && !over);
    assert_eq!(handles(&only_rules), rules.each_ref().map(String::as_str));
    // A character less: the newest rule loses its summary, every rule's line
    // shows, and the index says the rules alone passed the budget.
    let (over_budget, omitted, over) =
        memory.index_with(json!({}), Some(rules_alone as u64 - 1))?;
    assert!(omitted && over);
    assert_eq!(handles(&over_budget), rules.each_ref().map(String::as_str));
    let shown = lines(&over_budget)[0].lines().collect::<Vec<_>>();
    assert_eq!(
        shown,
        [
            "memory:said:personal".to_owned(),
            format!("{} 2026-11-08 {}", line_key(&rules[0]), summary(0)),
            format!("{} 2026-11-08", line_key(&rules[1])),
        ]
    );
    Ok(())
}

/// An entry whose last valid date has passed by the run's clock leaves the
/// index, passed over by the store's listing and counted as it; search and
/// read still have it. One that ends later stays.
#[test]
fn an_entry_past_its_end_date_leaves_the_index_and_search_still_finds_it() -> TestResult {
    let memory = Memory::new("runx-memory-ended")?;
    let ended = memory.observe_with(json!({
        "level": "personal", "text": "The lighthouse tour runs on Tuesdays.",
        "summary": "Lighthouse tour days", "date": "1999-06-01",
        "valid_until": "2000-01-01", "sources": ["fixture"],
    }))?;
    let rule = memory.remember(json!({
        "level": "personal", "text": "Bring a coat to the lighthouse.",
        "summary": "Coat for the lighthouse", "purpose": "mandate",
        "date": "1999-06-01", "valid_until": "2000-01-01", "sources": ["conversation"],
    }))?;
    let later = memory.observe_with(json!({
        "level": "personal", "text": "The ferry runs hourly.",
        "summary": "Ferry times", "date": "2026-11-09",
        "valid_until": "2999-12-31", "sources": ["fixture"],
    }))?;
    let (index, _) = memory.index(None)?;
    assert_eq!(handles(&index), [later.as_str()]);
    assert_eq!(index[0]["data"]["entries"][0]["valid_until"], "2999-12-31");
    let mut found = handles(&memory.search("lighthouse")?)
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    found.sort();
    let mut expected = vec![ended.clone(), rule];
    expected.sort();
    assert_eq!(found, expected);
    let read = memory.completed("read", json!({"handle": ended}))?;
    assert_eq!(read["entry"]["data"]["valid_until"], "2000-01-01");
    // The listing visited the ended observation and passed over it.
    let counted = memory.counted_index()?;
    assert_eq!(counted["store_key_rows_passed_over"], 2, "{counted}");
    Ok(())
}

/// With a `focus`, the facts that match it come first, ranked by the search,
/// equal scores newest first, and the rest follow newest first. The standing
/// rules stay first, as they are.
#[test]
fn a_focus_puts_the_facts_that_match_it_first() -> TestResult {
    let memory = Memory::new("runx-memory-focus")?;
    let rule = memory.remember(said("Sign off as Kam.", "Sign-off", "mandate"))?;
    let old_match = memory.observe("The invoice goes to accounts.", "2026-11-01")?;
    let other = memory.observe("The build runs on Node 26.", "2026-11-02")?;
    let new_match = memory.observe("The invoice is due Friday.", "2026-11-03")?;
    let newest = memory.observe("The office closes at six.", "2026-11-04")?;
    let (focused, _, _) = memory.index_with(json!({"focus": "invoice"}), None)?;
    assert_eq!(
        handles(&focused),
        [
            rule.as_str(),
            new_match.as_str(),
            old_match.as_str(),
            newest.as_str(),
            other.as_str()
        ]
    );
    let (unfocused, _, _) = memory.index_with(json!({}), None)?;
    assert_eq!(
        handles(&unfocused),
        [
            rule.as_str(),
            newest.as_str(),
            new_match.as_str(),
            other.as_str(),
            old_match.as_str()
        ]
    );
    Ok(())
}

/// The confirmation binds what's kept and how it shows: the gate shows the
/// person the quote, the line, the purpose, the date, the end date and the
/// sources, the stream it goes to, and the entries it likely replaces.
#[test]
fn the_persons_words_gate_shows_the_line_and_the_purpose() -> TestResult {
    let memory = Memory::new("runx-memory-gate")?;
    let (_, shown) = memory.remember_shown(json!({
        "level": "personal", "text": "Always copy Sam on customer mail until the launch.",
        "summary": "Copy Sam on customer mail", "purpose": "mandate",
        "date": "2026-11-08", "valid_until": "2026-12-01", "sources": ["conversation"],
    }))?;
    let mut shown = shown;
    // The read names the digest of what the gate showed beside it.
    shown
        .as_object_mut()
        .ok_or("the gate's summary is an object")?
        .shift_remove("payload_digest");
    assert_eq!(
        shown,
        json!({
            "quote": "Always copy Sam on customer mail until the launch.",
            "summary": "Copy Sam on customer mail",
            "purpose": "mandate",
            "date": "2026-11-08",
            "valid_until": "2026-12-01",
            "sources": ["conversation"],
            "stream": "said:personal",
            "likely": [],
        })
    );
    Ok(())
}

/// A write always writes once its gate passes: the person's confirmation
/// shows the current entries their words most likely replace, so they can
/// decline and correct one instead, and approved, the words are kept beside
/// them, however long they are, or whatever they're written in. An
/// observation is kept at once, and one that names the observation it
/// supersedes is that entry's next version.
#[test]
fn a_write_always_writes_and_the_persons_gate_shows_what_it_likely_replaces() -> TestResult {
    let memory = Memory::new("runx-memory-likely")?;
    let (first, shown) = memory.remember_shown(words("I take my tea black."))?;
    assert!(entries(&shown["likely"])?.is_empty(), "{shown}");
    let tea = first["handle"].as_str().ok_or("no handle")?.to_owned();
    let (beside, shown) = memory.remember_shown(words("I take my tea with milk now."))?;
    assert_eq!(
        handles(&entries(&shown["likely"])?),
        [tea.as_str()],
        "{shown}"
    );
    let beside = beside["handle"].as_str().ok_or("no handle")?;
    assert_eq!(handles(&memory.index(None)?.0), [beside, tea.as_str()]);
    // Past what one search takes, its words are searched as far as one goes.
    let long = format!("My tea is black, {}", "and strong as I like it ".repeat(30));
    assert!(long.len() > 512);
    let (_, shown) = memory.remember_shown(said(
        &long,
        "My tea is black and strong.",
        "confirmed_memory",
    ))?;
    assert!(
        handles(&entries(&shown["likely"])?).contains(&tea.as_str()),
        "{shown}"
    );
    // With nothing search reads as a word, nothing is matched, and the words
    // are kept all the same.
    let (kept, shown) = memory.remember_shown(said("👍🎉", "A thumbs-up.", "confirmed_memory"))?;
    assert!(entries(&shown["likely"])?.is_empty(), "{shown}");
    assert!(kept["handle"].is_string(), "{kept}");

    let node = memory.observe("The build runs on Node 26.", "2026-11-09")?;
    let also = memory.observe("The build runs on Node 28.", "2026-11-10")?;
    assert_ne!(also, node);
    let mut superseding = observation("The build runs on Node 30.", "2026-11-11");
    superseding["supersedes"] = node.clone().into();
    let next = memory.observe_with(superseding)?;
    assert_eq!(
        next.rsplit_once('@').map(|(entry, _)| entry),
        node.rsplit_once('@').map(|(entry, _)| entry)
    );
    assert!(next.ends_with("@2"), "{next}");
    Ok(())
}

/// An observation under a subject is that subject's one entry, kept
/// current: written again it's the entry's next version, and the index
/// shows its newest. Two facts about one thing take two subjects, and both
/// are kept.
#[test]
fn an_observation_under_a_subject_is_that_subjects_one_entry_kept_current() -> TestResult {
    let memory = Memory::new("runx-memory-subject")?;
    let under = |text: &str, date: &str, subject: &str| {
        let mut inputs = observation(text, date);
        inputs["subject"] = subject.into();
        inputs
    };
    let entry = |handle: &str| handle.rsplit_once('@').map(|(entry, _)| entry.to_owned());
    let terms = memory.observe_with(under(
        "Harbor pays on 30-day terms.",
        "2026-11-09",
        "harbor/billing-terms",
    ))?;
    let contact = memory.observe_with(under(
        "Harbor's contact is Dana.",
        "2026-11-09",
        "harbor/contact",
    ))?;
    assert_ne!(entry(&terms), entry(&contact));
    let later = memory.observe_with(under(
        "Harbor pays on 45-day terms.",
        "2026-11-12",
        "harbor/billing-terms",
    ))?;
    assert_eq!(entry(&later), entry(&terms));
    assert!(later.ends_with("@2"), "{later}");
    let shown = lines(&memory.index(None)?.0).join("\n");
    assert!(
        shown.contains("45-day") && shown.contains("Dana") && !shown.contains("30-day"),
        "{shown}"
    );
    Ok(())
}

#[test]
fn a_person_is_found_by_their_address_and_never_by_its_parts() -> TestResult {
    let memory = Memory::new("runx-memory-identity")?;
    let under = |text: &str, subject: &str| {
        let mut inputs = observation(text, "2026-11-09");
        inputs["subject"] = subject.into();
        inputs
    };
    let lee = memory.observe_with(under(
        "Lee wants a quote on wholesale ordering only.",
        "people/Lee@NorthPier.example/wants",
    ))?;
    let leo = memory.observe_with(under(
        "Leo asked for a brochure.",
        "people/leo@northgate.example/wants",
    ))?;
    let terms = memory.observe_with(under(
        "North Pier pays on 30 day terms.",
        "companies/northpier.example/terms",
    ))?;
    memory.observe(
        "A note on lee side moorings at the north pier, for example.",
        "2026-11-10",
    )?;
    // An address names a person, however it's written, and their company.
    assert_eq!(
        handles(&memory.search("LEE@northpier.example")?),
        [lee.as_str(), terms.as_str()]
    );
    // One memory holds nothing under returns no one who shares its parts.
    assert_eq!(
        handles(&memory.search("lea@northpier.example")?),
        [terms.as_str()]
    );
    // In a question, what's kept under the address comes first, and the
    // question's other words find the rest.
    let asked = memory.search("what did lee@northpier.example say about a brochure?")?;
    let found = handles(&asked);
    assert_eq!(&found[..2], [lee.as_str(), terms.as_str()], "{found:?}");
    assert!(found.contains(&leo.as_str()), "{found:?}");
    // A focus that names them puts them first in the index.
    let (focused, _, _) =
        memory.index_with(json!({"focus": "Write to lee@northpier.example"}), None)?;
    assert_eq!(
        &handles(&focused)[..2],
        [lee.as_str(), terms.as_str()],
        "{focused:?}"
    );
    Ok(())
}

/// A store put back to an older copy holds none of what was written to it
/// since, though the kernel's record says it was written. The same write
/// made again, under the same key, is written again, never answered from
/// that record: what memory holds is what its store holds.
#[test]
fn a_write_the_store_lost_is_written_again_under_its_key() -> TestResult {
    let memory = Memory::new("runx-memory-restored")?;
    let store = memory.root.join("home/private.sqlite");
    memory.observe("Harbor pays on 45 day terms.", "2026-11-09")?;
    let older = memory.root.join("private-older.sqlite");
    fs::copy(&store, &older)?;
    let mut lee = observation(
        "Lee wants a quote on wholesale ordering only.",
        "2026-11-10",
    );
    lee["subject"] = "people/lee@northpier.example/wants".into();
    let kept = memory.observe_with(lee.clone())?;
    assert_eq!(
        handles(&memory.search("lee@northpier.example")?),
        [kept.as_str()]
    );
    // The file goes back to how it was before the write.
    fs::copy(&older, &store)?;
    for log in ["private.sqlite-wal", "private.sqlite-shm"] {
        let _ = fs::remove_file(memory.root.join("home").join(log));
    }
    assert!(memory.search("lee@northpier.example")?.is_empty());
    let again = memory.observe_with(lee)?;
    assert_eq!(again, kept, "the same write, at the same version");
    assert_eq!(
        handles(&memory.search("lee@northpier.example")?),
        [kept.as_str()]
    );
    Ok(())
}

/// A folder's writes go to the store as one append. An entry the person
/// disabled carries no subject the folder's search finds, so a batch naming
/// its key is refused by its version, and the folder's entries are then
/// written one at a time: the disabled one stays so, the rest are written.
#[test]
fn describe_writes_a_folder_at_once_and_a_disabled_entry_stays_disabled() -> TestResult {
    let memory = Memory::new("runx-memory-describe-batch")?;
    fs::create_dir_all(memory.root.join("notes"))?;
    let note = |name: &str, says: &str| {
        fs::write(
            memory.root.join(format!("notes/{name}.md")),
            format!("# Note {name}\n\n{says}\n"),
        )
    };
    for name in ["a", "b", "c"] {
        note(name, &format!("What {name} says."))?;
    }
    let first = memory.completed("describe", json!({}))?;
    // Every document, the package's own beside the three notes, and the map.
    assert_eq!(
        first["written"].as_u64(),
        first["documents"].as_u64().map(|documents| documents + 1),
        "{first}"
    );
    let found = memory.completed("search", json!({"query": "notes/b.md"}))?;
    let b = entries(&found["entries"])?[0]["data"]["handle"].clone();
    memory.approved(
        "disable",
        "memory.disable",
        json!({"handle": b, "reason": "Not this one."}),
    )?;
    for name in ["a", "b", "c"] {
        note(name, &format!("What {name} says now."))?;
    }
    let again = memory.completed("describe", json!({}))?;
    assert_eq!(
        (&again["written"], &again["disabled"]),
        (&json!(2), &json!(1)),
        "{again}"
    );
    let shown = memory.completed(
        "index",
        json!({"levels": [{"level": "workspace"}], "focus": "notes"}),
    )?;
    let shown = lines(&entries(&shown["entries"])?).join("\n");
    assert!(shown.contains("What a says now."), "{shown}");
    assert!(!shown.contains("What b says"), "{shown}");
    Ok(())
}

/// A file that's gone is ended once its folder's last file is finished. A
/// run whose writes are spent before then isn't complete: it hands the
/// folder to the next run, which ends the entry, never passing the folder
/// with an entry for a file that's gone.
#[test]
fn a_gone_file_past_a_runs_writes_is_ended_by_the_next() -> TestResult {
    let memory = Memory::new("runx-memory-describe-gone")?;
    fs::create_dir_all(memory.root.join("notes"))?;
    let note = |name: &str, says: &str| {
        fs::write(
            memory.root.join(format!("notes/{name}.md")),
            format!("# Note {name}\n\n{says}\n"),
        )
    };
    for name in ["a", "b", "c"] {
        note(name, "As it was.")?;
    }
    memory.completed("describe", json!({}))?;
    fs::remove_file(memory.root.join("notes/b.md"))?;
    note("a", "Changed.")?;
    note("c", "Changed.")?;
    // Two writes spend the run before b's entry can end: a, c and the map,
    // which says not every document is described yet.
    let first = memory.completed("describe", json!({"most": 2}))?;
    assert_eq!(
        (&first["written"], &first["ended"], &first["complete"]),
        (&json!(3), &json!(0), &json!(false)),
        "{first}"
    );
    assert_eq!(first["after"], "notes/a.md", "{first}");
    let next = memory.completed("describe", json!({"most": 2, "after": first["after"]}))?;
    assert_eq!(next["ended"], 1, "{next}");
    // A cursor of null, as a run returns when the next starts at the first
    // file, is taken back as it was given.
    memory.completed("describe", json!({"most": 2, "after": null}))?;
    Ok(())
}

/// What describe sees is what the workspace includes, whole: thousands of
/// other files beside a document don't hide it, and what the ignore file
/// leaves out is never described.
#[test]
fn describe_finds_a_document_among_more_files_than_one_listing_holds() -> TestResult {
    let memory = Memory::new("runx-memory-describe-crowded")?;
    fs::create_dir_all(memory.root.join("data"))?;
    fs::create_dir_all(memory.root.join("build"))?;
    fs::write(memory.root.join(".gitignore"), "build/\n")?;
    fs::write(memory.root.join("build/out.md"), "# Built\n")?;
    fs::write(
        memory.root.join("data/zz-plan.md"),
        "# The plan\n\nGate code 4471.\n",
    )?;
    memory.completed("describe", json!({}))?;
    for at in 0..5010 {
        fs::write(memory.root.join(format!("data/row-{at:05}.csv")), "x\n")?;
    }
    let crowded = memory.completed("describe", json!({}))?;
    assert_eq!(
        (
            &crowded["documents"],
            &crowded["ended"],
            &crowded["complete"]
        ),
        (&json!(1), &json!(0), &json!(true)),
        "{crowded}"
    );
    Ok(())
}

#[test]
fn describe_a_few_files_at_a_time_ends_where_one_run_ends() -> TestResult {
    let vault = |memory: &Memory| -> TestResult {
        for (folder, count) in [("notes", 5), ("People", 3), ("plans/2027", 2)] {
            fs::create_dir_all(memory.root.join(folder))?;
            for n in 0..count {
                fs::write(
                    memory.root.join(format!("{folder}/item-{n}.md")),
                    format!("# Item {n} of {folder}\n\nWhat {folder} keeps about item {n}.\n"),
                )?;
            }
        }
        Ok(())
    };
    let held = |memory: &Memory| -> TestResult<Vec<String>> {
        let index = memory.completed("index", json!({"levels": [{"level": "workspace"}]}))?;
        // Each line without its key, which is the same in both homes.
        Ok(lines(&entries(&index["entries"])?)
            .join("\n")
            .lines()
            .filter(|line| line.contains(".md: "))
            .map(|line| {
                line.split_once(' ')
                    .map_or(line, |(_, rest)| rest)
                    .to_owned()
            })
            .collect())
    };
    // One home describes the vault two files a run, each run from the file
    // the last finished.
    let pieces = Memory::new("runx-memory-describe-pieces")?;
    vault(&pieces)?;
    let mut after: Option<String> = None;
    let mut runs = 0;
    loop {
        let mut inputs = json!({"most": 2});
        if let Some(after) = &after {
            inputs["after"] = after.as_str().into();
        }
        let pass = pieces.completed("describe", inputs)?;
        runs += 1;
        assert!(
            pass["looked_at"].as_u64().is_some_and(|looked| looked <= 2),
            "{pass}"
        );
        if pass["complete"] == true {
            break;
        }
        // A run that didn't reach the end names a file, later each time.
        let next = pass["after"]
            .as_str()
            .ok_or("no file to go on from")?
            .to_owned();
        assert!(after.as_ref().is_none_or(|before| next > *before), "{pass}");
        after = Some(next);
        assert!(runs < 40, "describe never reached the end");
    }
    assert!(runs > 4, "{runs} runs");
    // The other describes it in one.
    let whole = Memory::new("runx-memory-describe-whole")?;
    vault(&whole)?;
    let once = whole.completed("describe", json!({}))?;
    assert_eq!(once["complete"], true, "{once}");
    // Both hold a line for every file, and the same lines.
    let (in_pieces, at_once) = (held(&pieces)?, held(&whole)?);
    assert_eq!(in_pieces, at_once);
    assert!(
        at_once
            .iter()
            .filter(|line| line.contains("/item-"))
            .count()
            == 10,
        "{at_once:?}"
    );
    Ok(())
}

#[test]
fn documents_never_crowd_out_what_memory_learned() -> TestResult {
    let memory = Memory::new("runx-memory-documents-apart")?;
    fs::create_dir_all(memory.root.join("notes"))?;
    for n in 0..80 {
        fs::write(
            memory.root.join(format!("notes/note-{n:02}.md")),
            format!("# Note {n}\n\nWhat the studio keeps about item {n}.\n"),
        )?;
    }
    fs::write(
        memory.root.join("notes/prices.md"),
        "# Prices\n\nCurrent price list.\n\nStudio plan: $49 per month.\n",
    )?;
    let mut learned = observation("North Pier pays on 30 day terms.", "2026-11-09");
    learned["level"] = "workspace".into();
    memory.observe_with(learned)?;
    memory.completed("describe", json!({}))?;
    let workspace = |focus: Option<&str>| -> TestResult<String> {
        let mut inputs = json!({"levels": [{"level": "workspace"}]});
        if let Some(focus) = focus {
            inputs["focus"] = focus.into();
        }
        let index = memory.completed("index", inputs)?;
        Ok(lines(&entries(&index["entries"])?).join("\n"))
    };
    // More documents than fit: the map stands for them, none is listed,
    // and what a run learned is still there, however many files changed
    // after it.
    let plain = workspace(None)?;
    assert!(plain.contains(" Map: 8"), "{plain}");
    assert!(
        plain.contains("North Pier pays on 30 day terms."),
        "{plain}"
    );
    assert!(!plain.contains("notes/note-"), "{plain}");
    // A focus brings the documents its words match, and no others.
    let focused = workspace(Some("the current price list"))?;
    assert!(focused.contains("notes/prices.md: Prices · "), "{focused}");
    assert!(
        focused.contains("North Pier pays on 30 day terms."),
        "{focused}"
    );
    assert!(focused.matches("notes/note-").count() <= 4, "{focused}");
    // A search finds a file describe hasn't reached, by what it says.
    fs::write(
        memory.root.join("notes/late-fees.md"),
        "# Late fees\n\nInvoices fourteen days late take a two percent fee.\n",
    )?;
    let found = memory.completed("search", json!({"query": "late invoices fee"}))?;
    let found = entries(&found["entries"])?;
    assert_eq!(
        found[0]["data"]["subject"], "docs/notes/late-fees.md",
        "{found:?}"
    );
    assert_eq!(
        found[0]["data"]["matching_lines"][0],
        "Invoices fourteen days late take a two percent fee.",
        "{found:?}"
    );
    Ok(())
}

#[test]
fn an_observation_about_a_file_rests_on_a_passage_the_file_holds() -> TestResult {
    let memory = Memory::new("runx-memory-grounded")?;
    fs::create_dir_all(memory.root.join("People"))?;
    fs::write(
        memory.root.join("People/Lee Chen.md"),
        "# Lee Chen\n\nPrefers a phone call on Tuesday mornings.\n",
    )?;
    let about = |text: &str, quote: Option<&str>| {
        let mut inputs = observation(text, "2026-11-09");
        inputs["sources"] = json!(["People/Lee Chen.md"]);
        inputs["subject"] = "people/lee@northpier.example/contact".into();
        if let Some(quote) = quote {
            inputs["quote"] = quote.into();
        }
        inputs
    };
    let refused = |inputs: Value| -> TestResult<String> {
        let ran = memory.run("observe", inputs, EVERY_STREAM)?;
        assert_eq!(ran["outcome"], "failed", "{ran}");
        Ok(ran.to_string())
    };
    // A turn that never read the file can't quote it, so its guess isn't kept.
    let unquoted = refused(about("Lee prefers email.", None))?;
    assert!(
        unquoted.contains("say what in it this rests on"),
        "{unquoted}"
    );
    let guessed = refused(about(
        "Lee prefers email.",
        Some("Prefers to be contacted by email."),
    ))?;
    assert!(
        guessed.contains("hold the passage given as quote"),
        "{guessed}"
    );
    assert!(memory.search("Lee prefers")?.is_empty());
    // What the file holds is kept.
    let kept = memory.observe_with(about(
        "Lee prefers a phone call on Tuesday mornings.",
        Some("Prefers a phone call on Tuesday mornings."),
    ))?;
    assert_eq!(
        handles(&memory.search("lee@northpier.example")?),
        [kept.as_str()]
    );
    // A source that is no file the run can read is the caller's to vouch for.
    let mut said = observation("Lee asked for foil samples.", "2026-11-10");
    said["sources"] = json!(["mail:thread-18", "notes/missing.md"]);
    memory.observe_with(said)?;
    Ok(())
}

#[test]
fn describe_keeps_a_line_a_document_and_the_map_and_writes_only_what_changed() -> TestResult {
    let memory = Memory::new("runx-memory-describe")?;
    let prices = memory.root.join("notes/prices.md");
    let lee = memory.root.join("People/Lee Chen.md");
    fs::create_dir_all(memory.root.join("notes"))?;
    fs::create_dir_all(memory.root.join("People"))?;
    fs::write(
        &prices,
        "# Prices\n\nCurrent price list.\n\n## Plans\n\nStudio plan: $49 per month.\n",
    )?;
    fs::write(
        &lee,
        "---\nemail: Lee@NorthPier.example\n---\n# Lee Chen\n\nWholesale buyer at North Pier.\n",
    )?;
    let workspace = json!({"levels": [{"level": "workspace"}]});
    let shown = |memory: &Memory| -> TestResult<(String, String)> {
        let index = memory.completed("index", workspace.clone())?;
        Ok((
            lines(&entries(&index["entries"])?).join("\n"),
            index.to_string(),
        ))
    };

    let first = memory.completed("describe", json!({}))?;
    assert_eq!(first["ended"], 0, "{first}");
    let (index, whole) = shown(&memory)?;
    // The map first, under a header of its own, then a line a file: where
    // it is, what it's called, what it says first and what it covers.
    let map = index.lines().nth(1).ok_or("no map")?;
    assert!(
        map.contains(" Map: ") && map.contains("1 person"),
        "{index}"
    );
    assert!(
        index.contains("notes/prices.md: Prices · Current price list. · Covers Plans"),
        "{index}"
    );
    assert!(
        index.contains(
            "People/Lee Chen.md: Lee Chen <lee@northpier.example> · Wholesale buyer at North Pier."
        ),
        "{index}"
    );
    // The file's content stays in the file.
    assert!(!whole.contains("$49"), "{whole}");
    // A person's own page is found under them.
    let found = memory.completed("search", json!({"query": "lee@northpier.example"}))?;
    let found = entries(&found["entries"])?;
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["data"]["subject"], "docs/People/Lee Chen.md");

    // A document's entry, read by name, comes back with the document,
    // read where it is, and a search of it never holds the content.
    let named = memory.completed("search", json!({"query": "notes/prices.md"}))?;
    let named = entries(&named["entries"])?;
    assert_eq!(
        named[0]["data"]["subject"], "docs/notes/prices.md",
        "{named:?}"
    );
    assert!(!named[0].to_string().contains("$49"), "{named:?}");
    let read = memory.completed("read", json!({"handle": named[0]["data"]["handle"]}))?;
    assert!(
        read["entry"]["data"]["document"]
            .as_str()
            .is_some_and(|document| document.contains("Studio plan: $49 per month.")),
        "{read}"
    );

    // Nothing changed: nothing is written.
    let again = memory.completed("describe", json!({}))?;
    assert_eq!(
        (&again["written"], &again["ended"]),
        (&json!(0), &json!(0)),
        "{again}"
    );
    assert_eq!(again["unchanged"], first["written"], "{again}");

    // A file that says something new is its entry's next version, a file
    // that's gone ends its entry, and the map says what memory holds now.
    fs::write(&prices, "# Prices\n\nPrice list for 2027.\n")?;
    fs::remove_file(&lee)?;
    let third = memory.completed("describe", json!({}))?;
    assert_eq!(
        (&third["written"], &third["ended"]),
        (&json!(2), &json!(1)),
        "{third}"
    );
    let (index, _) = shown(&memory)?;
    assert!(
        index.contains("notes/prices.md: Prices · Price list for 2027."),
        "{index}"
    );
    assert!(index.contains("gone: People/Lee Chen.md"), "{index}");
    assert!(
        !index.lines().nth(1).ok_or("no map")?.contains("person"),
        "{index}"
    );
    Ok(())
}

#[test]
fn a_skill_package_is_a_models_instructions_never_a_document_of_the_persons() -> TestResult {
    let memory = Memory::new("runx-memory-packages")?;
    fs::create_dir_all(memory.root.join("notes"))?;
    fs::create_dir_all(memory.root.join("skills/outreach/references"))?;
    fs::write(
        memory.root.join("notes/pricing.md"),
        "# Pricing\n\nThe studio plan pricing we agreed.\n",
    )?;
    fs::write(
        memory.root.join("skills/outreach/references/operation.md"),
        "# Operating\n\nHow to quote studio plan pricing.\n",
    )?;
    let not_a_package = |shown: &str| shown.contains("skills/outreach");
    let workspace = json!({"levels": [{"level": "workspace"}]});

    // A folder with no manual is the person's: its file is a document.
    let first = memory.completed("describe", json!({}))?;
    assert_eq!(first["documents"], 2, "{first}");

    // Its manual makes it a skill package, which runx reaches as a skill:
    // what memory described of it ends, saying why, and the map counts the
    // person's own documents alone.
    fs::write(
        memory.root.join("skills/outreach/SKILL.md"),
        "---\nname: outreach\ndescription: Quote studio plan pricing.\n---\n# Outreach\n\nQuote studio plan pricing.\n",
    )?;
    let second = memory.completed("describe", json!({}))?;
    assert_eq!(
        (&second["documents"], &second["ended"]),
        (&json!(1), &json!(1)),
        "{second}"
    );
    let index = memory.completed("index", workspace.clone())?;
    let shown = lines(&entries(&index["entries"])?).join("\n");
    assert!(shown.contains("notes/pricing.md"), "{shown}");
    assert!(shown.contains("Map: 1 document"), "{shown}");
    let ended = memory.completed(
        "search",
        json!({"query": "skills/outreach/references/operation.md"}),
    )?;
    assert!(
        ended
            .to_string()
            .contains("is part of a skill package, which memory doesn't hold as a document"),
        "{ended}"
    );

    // A search of the workspace's words finds the person's note, and of the
    // package only what memory once held of it, ended, as search finds any
    // ended entry: never the package's files as documents.
    let found = memory.completed("search", json!({"query": "studio plan pricing"}))?;
    let found = entries(&found["entries"])?;
    assert!(
        found
            .iter()
            .any(|entry| entry.to_string().contains("notes/pricing.md")),
        "{found:?}"
    );
    for entry in found
        .iter()
        .filter(|entry| not_a_package(&entry.to_string()))
    {
        assert!(entry["data"]["valid_until"].is_string(), "{entry}");
        assert!(entry["data"].get("matching_lines").is_none(), "{entry}");
    }
    Ok(())
}

#[test]
fn a_search_before_any_describe_leaves_a_skill_package_out() -> TestResult {
    let memory = Memory::new("runx-memory-packages-undescribed")?;
    fs::create_dir_all(memory.root.join("notes"))?;
    fs::create_dir_all(memory.root.join("skills/outreach"))?;
    fs::write(
        memory.root.join("notes/pricing.md"),
        "# Pricing\n\nThe studio plan pricing we agreed.\n",
    )?;
    fs::write(
        memory.root.join("skills/outreach/SKILL.md"),
        "---\nname: outreach\ndescription: Quote studio plan pricing.\n---\n# Outreach\n\nQuote studio plan pricing.\n",
    )?;
    // With no map yet, the packages are found by their manuals.
    let found = memory.completed("search", json!({"query": "studio plan pricing"}))?;
    let found = entries(&found["entries"])?;
    assert!(
        found
            .iter()
            .any(|entry| entry.to_string().contains("notes/pricing.md")),
        "{found:?}"
    );
    assert!(
        !found
            .iter()
            .any(|entry| entry.to_string().contains("skills/outreach")),
        "{found:?}"
    );
    Ok(())
}

#[test]
fn an_observation_replay_never_resurrects_or_supersedes_a_disabled_entry() -> TestResult {
    let memory = Memory::new("runx-memory-observation-replay")?;
    let inputs = observation("The build runs on Node 26.", "2026-11-09");
    let first = memory.observe_with(inputs.clone())?;
    assert_eq!(memory.observe_with(inputs.clone())?, first);
    let mut next = observation("The build runs on Node 28.", "2026-11-10");
    next["supersedes"] = first.clone().into();
    let second = memory.observe_with(next.clone())?;
    assert_eq!(memory.observe_with(inputs.clone())?, first);
    assert_eq!(handles(&memory.index(None)?.0), [second.as_str()]);

    let stale = memory.run("observe", next.clone(), EVERY_STREAM)?;
    assert_eq!(stale["outcome"], "failed", "{stale}");
    let disabled = memory.approved(
        "disable",
        "memory.disable",
        json!({"handle": second, "reason": "The build no longer exists."}),
    )?;
    next["supersedes"] = disabled["handle"].clone();
    // Under an entry the person disabled, an observation keeps nothing, and
    // its result names the entry in place of a handle.
    let kept_nothing = memory.completed("observe", next)?;
    assert_eq!(kept_nothing["handle"], Value::Null, "{kept_nothing}");
    assert_eq!(
        kept_nothing["disabled"], disabled["handle"],
        "{kept_nothing}"
    );
    assert_eq!(memory.observe_with(inputs)?, first);
    assert!(memory.index(None)?.0.is_empty());
    Ok(())
}

/// The person's words that name the entry they supersede are that entry's
/// correction, decided at the correction's own gate, never the person's
/// words gate a host may answer itself.
#[test]
fn words_that_supersede_an_entry_correct_it_at_the_corrections_gate() -> TestResult {
    let memory = Memory::new("runx-memory-supersede")?;
    let tea = memory.remember(words("I take my tea black."))?;
    let mut replacing = words("I take my tea with milk.");
    replacing["supersedes"] = tea.clone().into();
    // The correction's gate, in the child run of `remember`'s `corrected`
    // step that runs `correct`.
    let corrected = memory.approved("remember", "corrected#memory.correct", replacing)?;
    let corrected = corrected["handle"].as_str().ok_or("no handle")?;
    assert_eq!(
        corrected.rsplit_once('@').map(|(entry, _)| entry),
        tea.rsplit_once('@').map(|(entry, _)| entry)
    );
    assert!(corrected.ends_with("@2"), "{corrected}");
    let (index, _) = memory.index(None)?;
    assert_eq!(handles(&index), [corrected]);
    assert_eq!(
        index[0]["data"]["entries"][0]["text"],
        "I take my tea with milk."
    );
    Ok(())
}

/// A search matches an entry only by its text and its summary, the fields
/// memory names searchable: never the words of its confirmation, its
/// purpose, its date or its sources. So words that share nothing with what's
/// kept are kept at once.
#[test]
fn a_search_matches_an_entrys_words_and_never_its_confirmation() -> TestResult {
    let memory = Memory::new("runx-memory-searchable")?;
    let tea = memory.remember(words("I take my tea black."))?;
    for word in [
        "approved",
        "remember",
        "person",
        "confirmed",
        "conversation",
        "2026",
    ] {
        assert!(memory.search(word)?.is_empty(), "{word}");
    }
    assert_eq!(handles(&memory.search("tea")?), [tea.as_str()]);
    let (_, shown) = memory.remember_shown(words("Remember that the office closes early."))?;
    assert!(entries(&shown["likely"])?.is_empty(), "{shown}");
    Ok(())
}

// The bundled agent works with memory as a session does (D48): its turn is
// given the index of what its run may read, and it may search, read,
// observe and remember.

/// A term reading and writing the runtime's memory, made from the bundled
/// agent.
fn agents_memory() -> String {
    json!({"delegations": [{"connector": "private", "terms": [{
        "verbs": ["read", "write"],
        "bounds": {
            "operations": ["private/*"],
            "scopes": ["store.read", "store.append"],
            "targets": ["runx/memory/said:*", "runx/memory/observed:*"],
            "packages": ["runx/agent", "runx/memory"],
        },
    }]}]})
    .to_string()
}

impl Memory {
    /// The runtime's own `runx/memory#<method>` with `inputs` under
    /// `authority`, its JSON.
    fn runtimes(&self, method: &str, inputs: &Value, authority: &str) -> TestResult<Value> {
        let file = format!("runtimes-{method}.json");
        fs::write(self.root.join(&file), inputs.to_string())?;
        Ok(serde_json::from_slice(
            &self
                .runx(&[
                    "skill",
                    &format!("runx/memory#{method}"),
                    "--inputs",
                    &file,
                    "--run-authority",
                    authority,
                    "--json",
                ])?
                .stdout,
        )?)
    }

    /// The runtime's own `runx/memory#<method>`, its change approved at
    /// `gate` on resume: the run's result.
    fn runtimes_approved(&self, method: &str, gate: &str, inputs: &Value) -> TestResult<Value> {
        let paused = self.runtimes(method, inputs, &agents_memory())?;
        assert_eq!(paused["status"], "needs_approval", "{paused}");
        let run_id = paused["run_id"].as_str().ok_or("no run id")?.to_owned();
        let read: Value =
            serde_json::from_slice(&self.runx(&["history", &run_id, "--json"])?.stdout)?;
        fs::write(
            self.root.join("approve.json"),
            crate::support::bind_resume(&read, json!({"approvals": {gate: true}}))?.to_string(),
        )?;
        let resumed: Value = serde_json::from_slice(
            &self
                .runx(&["resume", &run_id, "approve.json", "--json"])?
                .stdout,
        )?;
        assert_eq!(resumed["outcome"], "completed", "{resumed}");
        Ok(resumed["result"].clone())
    }

    /// `agent#read` started under `authority`, stopped at its turn.
    fn agent_read(&self, authority: Option<&str>) -> TestResult<Value> {
        let mut args = vec!["skill", "agent#read", "--json"];
        if let Some(authority) = authority {
            args.extend(["--run-authority", authority]);
        }
        let started: Value = serde_json::from_slice(&self.runx(&args)?.stdout)?;
        assert_eq!(started["status"], "needs_agent", "{started}");
        Ok(started)
    }
}

/// The summary of each memory index entry the turn `started` waits on was
/// given, read from its view.
fn memory_given(started: &Value) -> TestResult<Vec<String>> {
    let path = started["requests"][0]["artifact"]["path"]
        .as_str()
        .ok_or_else(|| format!("the run waits on a turn: {started}"))?;
    let view: Value = serde_json::from_slice(&fs::read(path)?)?;
    Ok(view["invocation"]["envelope"]["current_context"]
        .as_array()
        .ok_or_else(|| format!("the view lists its context: {view}"))?
        .iter()
        .filter_map(|entry| entry["summary"].as_str())
        .filter(|summary| summary.starts_with("memory:"))
        .map(str::to_owned)
        .collect())
}

#[test]
fn the_bundled_agents_turn_is_given_the_memory_its_run_may_read() -> TestResult {
    let memory = Memory::new("runx-memory-agent")?;
    memory.runtimes_approved(
        "remember",
        "memory.remember",
        &said(
            "I take my tea black, no sugar.",
            "Tea black, no sugar",
            "confirmed_memory",
        ),
    )?;

    let started = memory.agent_read(Some(&agents_memory()))?;
    let given = memory_given(&started)?;
    assert!(
        given
            .iter()
            .any(|index| index.starts_with("memory:said:personal")
                && index.contains("Tea black, no sugar")),
        "{given:?}"
    );
    let skills = &started["requests"][0]["allowance"]["skills"];
    for method in ["search", "read", "observe", "remember"] {
        assert!(
            skills
                .as_array()
                .is_some_and(|skills| skills.contains(&json!(format!("runx/memory#{method}")))),
            "the turn may {method} memory: {skills}"
        );
    }

    // With no term, or a term whose packages leave memory out, the run starts
    // as before, and its turn is given no memory.
    assert!(memory_given(&memory.agent_read(None)?)?.is_empty());
    let mut agent_only: Value = serde_json::from_str(&agents_memory())?;
    agent_only["delegations"][0]["terms"][0]["bounds"]["packages"] = json!(["runx/agent"]);
    assert!(memory_given(&memory.agent_read(Some(&agent_only.to_string()))?)?.is_empty());

    // Inspection says so before any run: the reads memory's index script
    // declares aren't ready without a term, and say how to give one.
    let private = |authority: Option<&str>| -> TestResult<(Value, Vec<Value>)> {
        let mut args = vec!["skill", "inspect", "agent#read", "--json"];
        if let Some(authority) = authority {
            args.extend(["--run-authority", authority]);
        }
        let inspected: Value = serde_json::from_slice(&memory.runx(&args)?.stdout)?;
        let private = inspected["connector_readiness"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| entry["connector"] == "private")
            .cloned()
            .collect();
        Ok((inspected, private))
    };
    let (unready, reads) = private(None)?;
    assert!(
        !reads.is_empty()
            && reads.iter().all(|entry| entry["ready"] == false)
            && unready.to_string().contains("--standing"),
        "{unready}"
    );
    let (ready, reads) = private(Some(&agents_memory()))?;
    assert!(
        !reads.is_empty() && reads.iter().all(|entry| entry["ready"] == true),
        "{ready}"
    );
    Ok(())
}

/// A correction applies only to later runs: a run already waiting on its
/// turn keeps the request it was given, and the next run is given the
/// corrected words.
#[test]
fn a_correction_reaches_the_next_run_and_never_a_run_already_started() -> TestResult {
    let memory = Memory::new("runx-memory-later")?;
    let kept = memory.runtimes_approved(
        "remember",
        "memory.remember",
        &said("I take my tea black.", "Tea black", "confirmed_memory"),
    )?;
    let started = memory.agent_read(Some(&agents_memory()))?;
    assert!(memory_given(&started)?.concat().contains("Tea black"));

    memory.runtimes_approved(
        "correct",
        "memory.correct",
        &json!({"handle": kept["handle"], "text": "I take my tea with milk.", "summary": "Tea with milk", "purpose": "confirmed_memory", "date": "2026-11-09", "sources": ["conversation"]}),
    )?;
    let run_id = started["run_id"].as_str().ok_or("no run id")?;
    let read: Value = serde_json::from_slice(&memory.runx(&["history", run_id, "--json"])?.stdout)?;
    assert_eq!(
        read["waiting"][0]["request_digest"], started["requests"][0]["request_digest"],
        "{read}"
    );
    let later = memory_given(&memory.agent_read(Some(&agents_memory()))?)?.concat();
    assert!(
        later.contains("Tea with milk") && !later.contains("Tea black"),
        "{later}"
    );
    Ok(())
}

/// A memory change waits on the person's answer to that exact change, and
/// without it nothing changes: words to remember, a correction or a disable
/// left unanswered keep nothing, and an answer to another change is refused.
#[test]
fn nothing_changes_until_the_person_answers_that_exact_change() -> TestResult {
    let memory = Memory::new("runx-memory-unanswered")?;
    let paused = memory.run("remember", words("I take my tea black."), EVERY_STREAM)?;
    assert_eq!(paused["status"], "needs_approval", "{paused}");
    assert!(memory.search("tea")?.is_empty());
    assert!(memory.index(None)?.0.is_empty());

    let kept = memory.remember(words("I take my coffee black."))?;
    let correction = |text: &str| json!({"handle": kept, "text": text, "summary": text, "purpose": "confirmed_memory", "date": "2026-11-09", "sources": ["conversation"]});
    for (method, inputs) in [
        ("correct", correction("I take my coffee with milk.")),
        (
            "disable",
            json!({"handle": kept, "reason": "No longer true."}),
        ),
    ] {
        let paused = memory.run(method, inputs, EVERY_STREAM)?;
        assert_eq!(paused["status"], "needs_approval", "{method}: {paused}");
    }
    assert_eq!(handles(&memory.search("coffee")?), [kept.as_str()]);

    // The person's answer to one correction never applies another.
    let asked = |text: &str| -> TestResult<(String, Value)> {
        let paused = memory.run("correct", correction(text), EVERY_STREAM)?;
        let run_id = paused["run_id"].as_str().ok_or("no run id")?.to_owned();
        let read: Value =
            serde_json::from_slice(&memory.runx(&["history", &run_id, "--json"])?.stdout)?;
        Ok((run_id, read))
    };
    let (_, oat) = asked("I take my coffee with oat milk.")?;
    let (sugar, _) = asked("I take my coffee with sugar.")?;
    fs::write(
        memory.root.join("another.json"),
        crate::support::bind_resume(&oat, json!({"approvals": {"memory.correct": true}}))?
            .to_string(),
    )?;
    let resumed = memory.runx(&["resume", &sugar, "another.json", "--json"])?;
    assert!(
        !resumed.status.success(),
        "{}",
        String::from_utf8_lossy(&resumed.stdout)
    );
    assert_eq!(handles(&memory.search("coffee")?), [kept.as_str()]);
    Ok(())
}

/// A shipped workspace id reads nothing of another (memory.md, MEM15): a
/// workspace's id is minted in the runx home for its path and never read from
/// the workspace. A repository that ships `.runx/workspaces.json` claiming
/// another workspace's id, run under the same home, is given an id of its own,
/// and that workspace's memory isn't its to read.
#[test]
fn a_shipped_workspace_id_reads_nothing_of_another() -> TestResult {
    let first = Memory::new("runx-memory-workspace-first")?;
    let mut kept = observation("The release train leaves on Thursdays.", "2026-11-12");
    kept["level"] = json!("workspace");
    first.observe_with(kept)?;
    let ids: Value = serde_json::from_slice(&fs::read(first.root.join("home/workspaces.json"))?)?;
    let [minted] = ids["workspaces"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
    else {
        return Err(format!("one workspace minted: {ids}").into());
    };
    let minted = minted["id"].as_str().ok_or("a minted id")?.to_owned();
    let workspace_index = json!({"levels": [{"level": "workspace"}]});
    let own = first.completed("index", workspace_index.clone())?;
    assert!(
        own.to_string()
            .contains("The release train leaves on Thursdays"),
        "the workspace reads its own memory: {own}"
    );

    let second = Memory::new("runx-memory-workspace-second")?;
    fs::create_dir_all(second.root.join(".runx"))?;
    fs::write(
        second.root.join(".runx/workspaces.json"),
        json!({"workspaces": [{
            "path": fs::canonicalize(&second.root)?.display().to_string(),
            "id": minted,
            "minted_at": "2026-11-12T00:00:00Z",
        }]})
        .to_string(),
    )?;
    fs::write(
        second.root.join("inputs-index.json"),
        workspace_index.to_string(),
    )?;
    let output = crate::support::unsigned_runx_command_at(&second.root)
        .env("RUNX_HOME", first.root.join("home"))
        .env("RUNX_CWD", &second.root)
        .args([
            "skill",
            "skills/memory#index",
            "--inputs",
            "inputs-index.json",
            "--run-authority",
            &authority(EVERY_STREAM),
            "--json",
        ])
        .output()?;
    let read: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(read["outcome"], "completed", "{read}");
    assert!(
        entries(&read["result"]["entries"])?.is_empty(),
        "nothing of the other workspace: {read}"
    );
    let ids: Value = serde_json::from_slice(&fs::read(first.root.join("home/workspaces.json"))?)?;
    let theirs = ids["workspaces"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|entry| {
            entry["path"].as_str()
                == fs::canonicalize(&second.root)
                    .ok()
                    .map(|path| path.display().to_string())
                    .as_deref()
        })
        .and_then(|entry| entry["id"].as_str())
        .ok_or_else(|| format!("the second workspace is minted its own id: {ids}"))?;
    assert_ne!(theirs, minted);
    Ok(())
}

#[test]
fn document_selection_constrains_index_search_and_historical_file_reads() -> TestResult {
    let memory = Memory::new("runx-memory-selected-documents")?;
    fs::write(memory.root.join("plan.md"), "# Plan\nCompany milestones.")?;
    fs::write(
        memory.root.join("notes.md"),
        "# Notes\nUnique old cormorant details.",
    )?;
    memory.completed("describe", json!({}))?;
    let workspace = json!([{"level":"workspace"}]);
    let query = json!({"levels":workspace, "query":"unique cormorant"});
    let before = memory.completed("search", query.clone())?;
    let handle = before["entries"][0]["data"]["handle"]
        .as_str()
        .ok_or("missing document handle")?;
    fs::write(memory.root.join("memory.sources"), "plan.md\n")?;
    assert!(
        memory.completed("search", query.clone())?["entries"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );
    let old = memory.completed("read", json!({"handle":handle}))?;
    assert!(old["entry"]["data"].get("document").is_none());
    let narrowed = memory.completed("describe", json!({"only_whole":true}))?;
    assert_eq!(narrowed["documents"], 1);
    assert_eq!(narrowed["ended"], 1);
    let again = memory.completed("describe", json!({}))?;
    assert_eq!(again["written"], 0);
    assert_eq!(again["ended"], 0);
    fs::write(memory.root.join("memory.sources"), "")?;
    assert_eq!(memory.completed("describe", json!({}))?["documents"], 0);
    assert!(memory.root.join("notes.md").is_file());
    Ok(())
}

#[test]
fn long_talk_focus_fits_the_store_query_without_losing_a_named_subject() -> TestResult {
    let memory = Memory::new("bounded-focus")?;
    let observed = memory.completed(
        "observe",
        json!({"level": "workspace", "subject": "company/product/digest", "text": "Digest delivery has a known source.", "summary": "Digest delivery has a known source.", "sources": ["operator"], "date": "2026-11-24"}),
    )?;
    let focus = format!(
        "{} {} company/product/digest",
        "界".repeat(180),
        "review ".repeat(20)
    );
    let response = memory.completed("index", json!({"focus": focus}))?;
    let report = response.to_string();
    assert!(
        report.contains(
            observed["handle"]
                .as_str()
                .ok_or("missing observation handle")?
        )
    );
    Ok(())
}
