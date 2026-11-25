//! A person's own changes to a loop's file, made through runx rather than in
//! an editor: a new loop, an edit of its brief, inputs or wakes, and its
//! removal. Each is the person's act, so only a person's channel gives it,
//! and each writes the file whole or not at all. A run never changes its
//! loop this way: it proposes.

use chrono::{DateTime, Utc};
use runx_contracts::{Actor, JsonObject, JsonValue};
use serde_json::Value;

use crate::file::digest;
use crate::proposals::{NewLoop, check_new_loop, new_loop_bytes};
use crate::records::RecordEvent;
use crate::state::Status;
use crate::{LoopError, LoopFile, LoopName, Loops};

/// A loop's file as written now: the revision an edit names, and the
/// document it reads as.
pub struct WrittenFile {
    pub revision: String,
    pub document: Value,
}

/// Fields a revision-bound edit changes when supplied.
#[derive(Default)]
pub struct Edit<'a> {
    pub brief: Option<&'a str>,
    pub inputs: Option<JsonObject>,
    pub on: Option<Vec<JsonValue>>,
    /// An empty name restores the workspace's standing authority.
    pub authority: Option<&'a str>,
    pub per_day_usd: Option<f64>,
    /// The goal, as its file writes it; `Some(None)` takes it away.
    pub goal: Option<Option<serde_json::Map<String, Value>>>,
    /// When its job is over, a date or a time with its offset (§20);
    /// `Some(None)` lets it run until the person stops it.
    pub ends: Option<Option<&'a str>>,
}

impl Loops {
    /// Loop `name`'s file as written now, when it has one.
    ///
    /// # Errors
    ///
    /// Returns why the file couldn't be read, or isn't a YAML document.
    pub fn written_file(&self, name: &LoopName) -> Result<Option<WrittenFile>, LoopError> {
        let path = name.path(self.cwd());
        let bytes = match std::fs::read_to_string(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(LoopError::io(format!("reading {}", path.display()), error));
            }
        };
        let document = runx_parser::parse_yaml_document(&bytes)
            .map_err(|error| LoopError::Invalid(format!("the loop file: {error}")))?;
        Ok(Some(WrittenFile {
            revision: digest(bytes.as_bytes()),
            document,
        }))
    }

    /// A person makes loop `name`, calling `calls` on `on` with `inputs`, its
    /// file written and the loop not started. The same checks hold as for a
    /// new loop a run proposes: the name is free, the file reads, and the
    /// inputs fit the method.
    ///
    /// # Errors
    ///
    /// Returns why it was refused, or the file couldn't be written.
    pub fn create(
        &self,
        name: &LoopName,
        calls: &str,
        brief: &str,
        inputs: JsonObject,
        on: Vec<JsonValue>,
    ) -> Result<(), LoopError> {
        let new = NewLoop {
            calls: calls.to_owned(),
            name: name.as_str().to_owned(),
            brief: brief.to_owned(),
            inputs,
            on,
            why: String::new(),
        };
        check_new_loop(self, &new)?;
        let bytes = new_loop_bytes(&new, None).map_err(LoopError::Invalid)?;
        self.write_whole(name, &bytes)
    }

    /// A person edits loop `name`'s file as they read it at `revision`: its
    /// brief, inputs, wakes, authority or daily spend, each when given. Whatever else the file says
    /// stands. A file changed since they read it is refused, so no edit
    /// undoes one they didn't see.
    ///
    /// # Errors
    ///
    /// Returns why it was refused, or the file couldn't be written.
    pub fn edit(
        &self,
        name: &LoopName,
        revision: &str,
        edit: Edit<'_>,
    ) -> Result<String, LoopError> {
        let Some(WrittenFile {
            revision: current,
            mut document,
        }) = self.written_file(name)?
        else {
            return Err(LoopError::Refused(format!("loop {name} has no file")));
        };
        if current != revision {
            return Err(LoopError::at(
                "/revision",
                format!(
                    "loop {name}'s file changed since it was read: read it again, and edit it as it is"
                ),
            ));
        }
        let Some(map) = document.as_object_mut() else {
            return Err(LoopError::Invalid("the loop file isn't a map".to_owned()));
        };
        let mut set = |field: &str, value: Value| {
            map.insert(field.to_owned(), value);
        };
        if let Some(brief) = edit.brief {
            set("brief", Value::String(brief.to_owned()));
        }
        if let Some(inputs) = edit.inputs {
            set("inputs", json(&inputs)?);
        }
        if let Some(on) = edit.on {
            set("on", json(&on)?);
        }
        if let Some(authority) = edit.authority {
            if authority.is_empty() {
                map.remove("authority");
            } else {
                map.insert("authority".to_owned(), Value::String(authority.to_owned()));
            }
        }
        if let Some(amount) = edit.per_day_usd {
            if !amount.is_finite() || amount < 0.0 || amount * 1_000_000.0 >= u64::MAX as f64 {
                return Err(LoopError::at(
                    "/per_day_usd",
                    "give a non-negative daily limit in USD within the supported range",
                ));
            }
            let policy = map
                .entry("policy")
                .or_insert_with(|| Value::Object(Default::default()));
            let policy = policy.as_object_mut().ok_or_else(|| {
                LoopError::at("/per_day_usd", "the file's policy is not an object")
            })?;
            let spend = policy
                .entry("spend")
                .or_insert_with(|| Value::Object(Default::default()));
            let spend = spend.as_object_mut().ok_or_else(|| {
                LoopError::at("/per_day_usd", "the file's spend policy is not an object")
            })?;
            spend.insert("per_day_usd".to_owned(), json(&amount)?);
        }
        match edit.goal {
            Some(Some(goal)) => {
                map.insert("goal".to_owned(), Value::Object(goal));
            }
            Some(None) => {
                map.remove("goal");
            }
            None => {}
        }
        match edit.ends {
            Some(Some(ends)) => {
                crate::file::Ends::parse(ends)?;
                map.insert("ends".to_owned(), Value::String(ends.to_owned()));
            }
            Some(None) => {
                map.remove("ends");
            }
            None => {}
        }
        let next = runx_parser::write_yaml_document(&document)
            .map_err(|error| LoopError::Invalid(error.to_string()))?;
        let file = LoopFile::parse(next.as_bytes())?;
        // A goal its loop couldn't check is refused where it's written.
        if let Some(goal) = &file.goal {
            self.evaluator(&file, goal)
                .map_err(|why| LoopError::at("/goal", why))?;
        }
        let skill = self
            .skill_path(&file.calls)
            .map_err(|why| LoopError::at("/calls", why))?;
        let inputs = serde_json::from_value::<JsonObject>(Value::Object(file.inputs.clone()))
            .map_err(|_| LoopError::at("/inputs", "inputs aren't a map"))?;
        runx_runtime::check_method_inputs(&skill, &file.calls.method, &inputs)
            .map_err(|why| LoopError::at("/inputs", format!("its inputs don't validate: {why}")))?;
        self.write_whole(name, next.as_bytes())?;
        Ok(digest(next.as_bytes()))
    }

    /// A person removes loop `name`: stopped first when it runs, then its
    /// file deleted. Its record stays, so its runs and what they did can
    /// still be read.
    ///
    /// # Errors
    ///
    /// Returns why it couldn't be stopped, or its file couldn't be deleted.
    pub fn remove(&self, name: &LoopName, by: &Actor, now: DateTime<Utc>) -> Result<(), LoopError> {
        let mut state = self.state(name)?;
        if matches!(state.status, Status::Running | Status::Paused { .. }) {
            state = self.stop(name, by, "the person removed it", now)?;
        }
        // A check of its goal under way changed nothing and judges a loop
        // that's going: it's closed, and its record says so, since no pass
        // takes a removed loop's runs further.
        if let Some(checking) = state.goal.checking.clone() {
            self.close_check(&checking.run)?;
            self.settle_check(name, &mut state, now, &mut crate::pass::Passed::default())?;
        }
        let path = name.path(self.cwd());
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(LoopError::io(format!("deleting {}", path.display()), error));
            }
        }
        // The file is gone, so the loop is: the record notes it as it stands
        // when it's written, whatever it noted meanwhile.
        let removed = [RecordEvent::Removed {
            by: by.clone(),
            at: crate::pass::stamp(now),
        }];
        // A try that loses saw the record move: read it again and try until
        // this lands.
        loop {
            match self.commit(name, &state, &removed, None) {
                Err(LoopError::Moved(_)) => state = self.read(name)?,
                committed => return committed.map(|_| ()),
            }
        }
    }

    /// Write loop `name`'s file, whole or not at all.
    pub(crate) fn write_whole(&self, name: &LoopName, bytes: &[u8]) -> Result<(), LoopError> {
        let path = name.path(self.cwd());
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| LoopError::io("making loops/", error))?;
        }
        runx_runtime::durable::replace_file(&path, bytes)
            .map_err(|error| LoopError::io(format!("writing {}", path.display()), error))
    }
}

fn json<T: serde::Serialize>(written: &T) -> Result<Value, LoopError> {
    serde_json::to_value(written).map_err(|error| LoopError::Invalid(error.to_string()))
}
