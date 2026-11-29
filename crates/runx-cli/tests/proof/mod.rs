//! The surface proof: `plans/0.12/contracts/surface.md`, "The proof".
//!
//! Each task, T1 to T10, a trial at a time: a fresh workspace and home with
//! values made for that trial, worked through one entry by one model, and a
//! pass read from the record, never from the model's reply alone. It drives
//! real models, so it is ignored and run by hand, one cell of the matrix at a
//! time:
//!
//! ```text
//! RUNX_PROOF_BIN=<a shipping build of runx> \
//! RUNX_PROOF_ENTRY=process|local|claude|codex \
//! RUNX_PROOF_MODEL=qwen3-8b-40k RUNX_PROOF_TRIALS=10 RUNX_PROOF_TASKS=T1,T2 \
//! RUNX_PROOF_RUNX_MODEL=qwen3-8b-40k \
//!   cargo test -p runx-cli --test integration -- --ignored --nocapture proof::matrix
//! ```
//!
//! `process` is runx's own driver working the session's turn in process;
//! `local` is a model served on this machine as the host of `runx mcp`;
//! `claude` and `codex` are those harnesses as its host, on the person's plan
//! login with every key cleared and the probe's launch profile
//! (`plans/evidence/harness-probe-2026-11-07.md`). Each trial's workspace,
//! home and host log are kept under `RUNX_PROOF_OUT`, with the cell's
//! `report.json` beside them. Where a host works the session, the skills it
//! calls with turns of their own are worked by runx's own driver on
//! `RUNX_PROOF_RUNX_MODEL`, as the person sets it.
//!
//! A model is served on this machine by default. A hosted one is named by
//! `RUNX_PROOF_PROVIDER`, such as `gemini`, one of runx's built-in providers,
//! whose endpoint and dialect it then uses, with its key in
//! `RUNX_PROOF_API_KEY` and its price, in US dollars per million tokens, in
//! `RUNX_PROOF_PRICE` as `<input>/<output>`. A trial keeps the key as a
//! secret of its own home, and a session there runs under a saved authority
//! whose money limit bounds what the model may charge.

mod hosts;
mod record;
mod tasks;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

pub type Error = Box<dyn std::error::Error>;

/// A line of the cell's progress on stdout, which `--nocapture` shows as
/// each trial ends.
macro_rules! say {
    ($($line:tt)*) => {{
        use std::io::Write as _;
        let _shown = writeln!(std::io::stdout(), $($line)*);
    }};
}

/// Which entry works a trial's session, and by which model.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Entry {
    /// runx's own driver, in process.
    Process,
    /// A model served on this machine as the host of `runx mcp`.
    Local,
    /// Claude Code as the host of `runx mcp`.
    Claude,
    /// Codex as the host of `runx mcp`.
    Codex,
}

/// One cell of the matrix, as the environment names it.
pub struct Cell {
    pub bin: PathBuf,
    pub entry: Entry,
    pub model: String,
    /// The model runx's own driver works a host's skills' turns with, where
    /// a host works the session: one served on this machine, as the person
    /// would set it.
    pub runx_model: String,
    pub endpoint: String,
    pub provider: String,
    pub dialect: String,
    /// A hosted model's key, which a model served on this machine needs none
    /// of.
    pub api_key: Option<String>,
    /// What a hosted model charges, in US dollars per million input and
    /// output tokens.
    pub price: Option<(String, String)>,
    pub trials: usize,
    pub tasks: Vec<tasks::Task>,
    pub out: PathBuf,
}

impl Cell {
    #[expect(
        clippy::disallowed_methods,
        reason = "a test reads the environment it runs in, never a run's"
    )]
    fn from_env() -> Result<Self, Error> {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let bin = PathBuf::from(var("RUNX_PROOF_BIN").ok_or(
            "RUNX_PROOF_BIN names the runx to prove: a shipping build, with runx-js-worker beside it",
        )?);
        let entry = match var("RUNX_PROOF_ENTRY").as_deref().unwrap_or("process") {
            "process" => Entry::Process,
            "local" => Entry::Local,
            "claude" => Entry::Claude,
            "codex" => Entry::Codex,
            other => {
                return Err(format!(
                    "RUNX_PROOF_ENTRY is process, local, claude or codex, not {other}"
                )
                .into());
            }
        };
        let model = var("RUNX_PROOF_MODEL").unwrap_or_else(|| {
            match entry {
                Entry::Process | Entry::Local => "qwen3-8b-40k",
                Entry::Claude => "haiku",
                Entry::Codex => "gpt-6-luna",
            }
            .to_owned()
        });
        let tasks = match var("RUNX_PROOF_TASKS") {
            Some(named) => named
                .split(',')
                .map(|name| tasks::Task::named(name.trim()))
                .collect::<Result<Vec<_>, _>>()?,
            None => tasks::Task::ALL.to_vec(),
        };
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let out = var("RUNX_PROOF_OUT").map_or_else(
            || {
                Path::new(env!("CARGO_TARGET_TMPDIR"))
                    .join("proof")
                    .join(format!("{stamp}"))
            },
            PathBuf::from,
        );
        let provider = var("RUNX_PROOF_PROVIDER").unwrap_or_else(|| "ollama".to_owned());
        let hosted = runx_runtime::model_provider(&provider);
        let price = match var("RUNX_PROOF_PRICE") {
            Some(price) => Some(
                price
                    .split_once('/')
                    .map(|(input, output)| (input.to_owned(), output.to_owned()))
                    .ok_or("RUNX_PROOF_PRICE is <input>/<output>, per million tokens")?,
            ),
            None => None,
        };
        let api_key = var("RUNX_PROOF_API_KEY");
        if hosted.is_some() && (api_key.is_none() || price.is_none()) {
            return Err(format!(
                "{provider} is hosted: RUNX_PROOF_API_KEY holds its key and RUNX_PROOF_PRICE what it charges"
            )
            .into());
        }
        Ok(Self {
            bin,
            entry,
            runx_model: var("RUNX_PROOF_RUNX_MODEL").unwrap_or_else(|| match entry {
                Entry::Process => model.clone(),
                _ => "qwen3-8b-40k".to_owned(),
            }),
            model,
            endpoint: var("RUNX_PROOF_ENDPOINT").unwrap_or_else(|| {
                hosted
                    .map_or("http://127.0.0.1:11434/v1/chat/completions", |hosted| {
                        hosted.endpoint
                    })
                    .to_owned()
            }),
            dialect: var("RUNX_PROOF_DIALECT").unwrap_or_else(|| {
                hosted
                    .map_or("chat_completions_schema", |hosted| hosted.dialect.as_str())
                    .to_owned()
            }),
            provider,
            api_key,
            price,
            trials: var("RUNX_PROOF_TRIALS").map_or(Ok(10), |count| count.parse())?,
            tasks,
            out,
        })
    }

    fn name(&self) -> String {
        format!("{:?} {}", self.entry, self.model).to_lowercase()
    }
}

/// The registry every trial of a cell reaches: one verified skill,
/// `acme/fingerprint`, which a trial finds, fetches and calls (T3).
pub struct Registry {
    served: crate::registry_fixture::LoopbackRegistry,
}

impl Registry {
    fn serve() -> Result<Self, Error> {
        let served = crate::registry_fixture::LoopbackRegistry::serve()?;
        let fixtures = fixtures().join("registry/fingerprint");
        served.publish(crate::registry_fixture::Publication {
            trust_tier: runx_contracts::TrustTier::Verified,
            ..crate::registry_fixture::Publication::new(
                crate::registry_fixture::PUBLISHER,
                "1.0.0",
                &fs::read_to_string(fixtures.join("SKILL.md"))?,
                Some(&fs::read_to_string(fixtures.join("run.yaml"))?),
            )
        })?;
        Ok(Self { served })
    }

    fn env(&self) -> Result<BTreeMap<String, String>, Error> {
        let mut env = self.served.env()?;
        env.insert("RUNX_REGISTRY_URL".to_owned(), self.served.url.clone());
        Ok(env)
    }
}

/// The skills, connectors and registry package every trial starts from.
pub fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/proof/fixtures")
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// One trial: its workspace and home, the values made for it, and the
/// environment every runx it starts runs with.
pub struct Trial {
    pub task: tasks::Task,
    pub dir: PathBuf,
    pub ws: PathBuf,
    pub values: tasks::Values,
    pub env: BTreeMap<String, String>,
    pub bin: PathBuf,
}

impl Trial {
    #[expect(
        clippy::disallowed_methods,
        reason = "a test reads the environment it runs in, never a run's"
    )]
    fn new(cell: &Cell, registry: &Registry, task: tasks::Task, n: usize) -> Result<Self, Error> {
        let dir = cell.out.join(format!("{}-{n:02}", task.name()));
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        let ws = dir.join("ws");
        let home = dir.join("home");
        fs::create_dir_all(&home)?;
        copy_dir(&fixtures().join("skills"), &ws.join("skills"))?;
        copy_dir(
            &repo_root().join("connectors/mailsim"),
            &ws.join("connectors/mailsim"),
        )?;
        fs::create_dir_all(ws.join("feeds"))?;
        fs::create_dir_all(ws.join("loops"))?;
        fs::write(ws.join("feeds/base.csv"), "day,rate\nmon,1.20\n")?;
        let git = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&ws)
            .output()?;
        if !git.status.success() {
            return Err(format!("git init: {}", String::from_utf8_lossy(&git.stderr)).into());
        }
        let mut env = BTreeMap::new();
        for name in ["PATH", "HOME", "TMPDIR", "USER", "LANG"] {
            if let Ok(value) = std::env::var(name) {
                env.insert(name.to_owned(), value);
            }
        }
        env.insert("NO_COLOR".to_owned(), "1".to_owned());
        env.insert("RUNX_HOME".to_owned(), home.display().to_string());
        env.insert("RUNX_CWD".to_owned(), ws.display().to_string());
        env.extend(registry.env()?);
        let values = tasks::Values::new(task, n);
        fs::write(dir.join("values.json"), serde_json::to_vec(&values.json())?)?;
        Ok(Self {
            task,
            values,
            dir,
            ws,
            env,
            bin: cell.bin.clone(),
        })
    }

    /// A trial already worked, as its directory keeps it: its record is
    /// read again, nothing runs.
    #[expect(
        clippy::disallowed_methods,
        reason = "a test reads the environment it runs in, never a run's"
    )]
    fn kept(cell: &Cell, task: tasks::Task, dir: PathBuf) -> Result<Self, Error> {
        let values: Value = serde_json::from_slice(&fs::read(dir.join("values.json"))?)?;
        let (ws, home) = (dir.join("ws"), dir.join("home"));
        let mut env = BTreeMap::new();
        if let Ok(path) = std::env::var("PATH") {
            env.insert("PATH".to_owned(), path);
        }
        env.insert("RUNX_HOME".to_owned(), home.display().to_string());
        env.insert("RUNX_CWD".to_owned(), ws.display().to_string());
        Ok(Self {
            task,
            values: tasks::Values::from_json(&values)?,
            dir,
            ws,
            env,
            bin: cell.bin.clone(),
        })
    }

    /// `runx args...` in the trial's workspace, with its environment and
    /// `extra` beside it.
    pub fn runx(&self, args: &[&str], extra: &BTreeMap<String, String>) -> Result<Output, Error> {
        Ok(Command::new(&self.bin)
            .args(args)
            .current_dir(&self.ws)
            .env_clear()
            .envs(&self.env)
            .envs(extra)
            .output()?)
    }

    /// As [`Self::runx`], its stdout read as JSON.
    pub fn runx_json(
        &self,
        args: &[&str],
        extra: &BTreeMap<String, String>,
    ) -> Result<Value, Error> {
        let output = self.runx(args, extra)?;
        serde_json::from_slice(&output.stdout).map_err(|error| {
            format!(
                "runx {} gave no JSON ({error}): {}{}",
                args.join(" "),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
            .into()
        })
    }

    /// The saved authority this trial's session runs under: one whose money
    /// limit lets a hosted model runx drives work a skill's turn (T4).
    pub fn session_authority(&self, cell: &Cell) -> Option<&'static str> {
        (self.task == tasks::Task::T4 && cell.entry != Entry::Process && cell.price.is_some())
            .then_some("proof")
    }

    /// `runx mcp` as this trial's host starts it.
    pub fn mcp_args(&self, cell: &Cell) -> Vec<&'static str> {
        let mut args = vec!["mcp"];
        if let Some(name) = self.session_authority(cell) {
            args.extend(["--authority", name]);
        }
        args
    }

    /// `runx args...` that must succeed, as setup.
    pub fn setup(&self, args: &[&str]) -> Result<(), Error> {
        self.setup_given(args, None)
    }

    /// As [`Self::setup`], with `input` on its stdin, as `runx secret set`
    /// reads a secret, never from an argument.
    pub fn setup_given(&self, args: &[&str], input: Option<&str>) -> Result<(), Error> {
        let mut child = Command::new(&self.bin)
            .args(args)
            .current_dir(&self.ws)
            .env_clear()
            .envs(&self.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().ok_or("runx has no stdin")?;
        if let Some(input) = input {
            stdin.write_all(input.as_bytes())?;
        }
        drop(stdin);
        let output = child.wait_with_output()?;
        if output.status.success() {
            Ok(())
        } else {
            Err(format!(
                "setup runx {} failed: {}{}",
                args.join(" "),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
            .into())
        }
    }
}

impl Ran {
    /// What a trial's entry did, as its cell's report keeps it.
    fn from_report(trial: &Value) -> Self {
        let text = |key: &str| trial[key].as_str().map(str::to_owned);
        Self {
            run: text("run"),
            reply: text("reply").unwrap_or_default(),
            model_calls: trial["model_calls"].as_u64(),
            tool_calls: trial["tool_calls"]
                .as_array()
                .map(|calls| {
                    calls
                        .iter()
                        .filter_map(|call| call.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            first_request_bytes: trial["first_request_bytes"].as_u64(),
            lost: trial["lost"].as_bool().unwrap_or(false),
            fault: text("fault"),
        }
    }
}

/// What a trial's entry did: the session's run, the host's last words to the
/// person, and what it cost to get there.
#[derive(Clone, Debug, Default)]
pub struct Ran {
    pub run: Option<String>,
    pub reply: String,
    pub model_calls: Option<u64>,
    pub tool_calls: Vec<String>,
    pub first_request_bytes: Option<u64>,
    /// The reply to its first call of a skill was lost on its way (T10).
    pub lost: bool,
    pub fault: Option<String>,
}

/// A cell's kept trials judged again by the checks as they now stand, its
/// report rewritten: `RUNX_PROOF_OUT` names the cell, and its entry and
/// model are the report's.
#[test]
#[ignore = "re-judges a cell's kept trials; run by hand"]
fn rescore() -> Result<(), Error> {
    let mut cell = Cell::from_env()?;
    let path = cell.out.join("report.json");
    let mut report: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let named = report["cell"].as_str().unwrap_or("").to_owned();
    let (entry, model) = named.split_once(' ').ok_or("the report names no cell")?;
    cell.entry = match entry {
        "process" => Entry::Process,
        "local" => Entry::Local,
        "claude" => Entry::Claude,
        "codex" => Entry::Codex,
        other => return Err(format!("no entry {other}").into()),
    };
    model.clone_into(&mut cell.model);
    let mut scores: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for trial in report["trials"]
        .as_array_mut()
        .ok_or("the report has no trials")?
    {
        let task = tasks::Task::named(trial["task"].as_str().unwrap_or(""))?;
        let dir = PathBuf::from(trial["dir"].as_str().unwrap_or(""));
        let verdict = match Trial::kept(&cell, task, dir) {
            Ok(kept) => tasks::rejudge(&cell, &kept, &Ran::from_report(trial)),
            Err(error) => tasks::Verdict::fail(format!("kept without its values: {error}")),
        };
        let score = scores.entry(task.name().to_owned()).or_default();
        score.1 += 1;
        score.0 += usize::from(verdict.pass);
        trial["pass"] = Value::Bool(verdict.pass);
        trial["why"] = Value::String(verdict.why);
    }
    fs::write(&path, serde_json::to_vec_pretty(&report)?)?;
    for (task, (passed, of)) in &scores {
        say!("{task}: {passed} of {of}");
    }
    Ok(())
}

#[test]
#[ignore = "drives real models; run one cell of the matrix by hand"]
fn matrix() -> Result<(), Error> {
    let cell = Cell::from_env()?;
    fs::create_dir_all(&cell.out)?;
    let registry = Registry::serve()?;
    let mut report = Vec::new();
    let mut scores: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    say!("proof: {} into {}", cell.name(), cell.out.display());
    for task in &cell.tasks {
        for n in 0..cell.trials {
            let began = Instant::now();
            let trial = Trial::new(&cell, &registry, *task, n)?;
            let (ran, verdict) = match tasks::run(&cell, &trial) {
                Ok(done) => done,
                Err(error) => (
                    Ran {
                        fault: Some(error.to_string()),
                        ..Ran::default()
                    },
                    tasks::Verdict::fail(format!("the trial didn't run: {error}")),
                ),
            };
            let seconds = began.elapsed().as_secs_f64();
            let score = scores.entry(task.name().to_owned()).or_default();
            score.1 += 1;
            if verdict.pass {
                score.0 += 1;
            }
            say!(
                "{} {:02} {} {:>5.0}s calls {:?} {}",
                task.name(),
                n,
                if verdict.pass { "pass" } else { "FAIL" },
                seconds,
                ran.model_calls,
                verdict.why
            );
            report.push(json!({
                "task": task.name(),
                "trial": n,
                "pass": verdict.pass,
                "why": verdict.why,
                "seconds": seconds,
                "run": ran.run,
                "reply": ran.reply,
                "model_calls": ran.model_calls,
                "tool_calls": ran.tool_calls,
                "first_request_bytes": ran.first_request_bytes,
                "lost": ran.lost,
                "fault": ran.fault,
                "dir": trial.dir,
            }));
            fs::write(
                cell.out.join("report.json"),
                serde_json::to_vec_pretty(&json!({
                    "cell": cell.name(),
                    "bin": cell.bin,
                    "trials": report,
                }))?,
            )?;
        }
    }
    for (task, (passed, of)) in &scores {
        say!("{task}: {passed} of {of}");
    }
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}
