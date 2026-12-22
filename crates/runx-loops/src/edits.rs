//! A person's own changes to a loop's file, made through runx rather than in
//! an editor: a new loop, an edit of its brief, inputs or wakes, and its
//! removal. Each is the person's act, so only a person's channel gives it,
//! and each writes the file whole or not at all. A run never changes its
//! loop this way: it proposes.

use chrono::{DateTime, Utc};
use runx_contracts::{Actor, JsonObject, JsonValue};
use serde_json::Value;

use crate::file::digest;
use crate::proposals::{NewLoop, check_new_loop, input_refusal, new_loop_bytes};
use crate::records::RecordEvent;
use crate::state::Status;
use crate::store::Decision;
use crate::{LoopError, LoopFile, LoopName, Loops};

/// Identify the exact file observed before a removal. Even a recreation
/// with identical contents must survive replay of a previous unlink.
pub(crate) fn removal_file(path: &std::path::Path) -> Result<Option<(String, Vec<u8>)>, LoopError> {
    observe_removal(path, true)
}

pub(crate) fn supported_token(token: &str) -> bool {
    #[cfg(unix)]
    {
        token.contains('/')
    }
    #[cfg(windows)]
    {
        token.starts_with("win:")
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = token;
        false
    }
}

/// Replay can encounter a replacement of another kind. It is not
/// eligible for the original file's deletion.
fn is_original(path: &std::path::Path, expected: &str) -> Result<bool, LoopError> {
    let Some((observed, _)) = observe_removal(path, false)? else {
        return Ok(false);
    };
    if !supported_token(expected) {
        return Err(LoopError::Refused(format!(
            "cannot verify the earlier removal of {}. Reconcile the file against the stopped snapshot before retrying",
            path.display()
        )));
    }
    Ok(observed == expected)
}

// Move an entry into a private directory beside the loop, on the
// same filesystem. Only a verified entry there can be unlinked. A crash
// after the rename is recovered from the committed removal token.
fn claim_directory(path: &std::path::Path, token: &str) -> std::path::PathBuf {
    let id = digest(
        format!(
            "{}:{token}",
            path.file_name().unwrap_or_default().to_string_lossy()
        )
        .as_bytes(),
    );
    path.with_file_name(format!(
        ".runx-removing-{}",
        id.trim_start_matches("sha256:")
    ))
}

pub(crate) fn removal_pending(path: &std::path::Path, expected: &str) -> Result<bool, LoopError> {
    let directory = claim_directory(path, expected);
    match std::fs::symlink_metadata(&directory) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => is_original(path, expected),
        Err(error) => Err(LoopError::io(
            format!("checking {}", directory.display()),
            error,
        )),
    }
}

pub(crate) fn unlink_original(path: &std::path::Path, expected: &str) -> Result<(), LoopError> {
    use std::fs;
    use std::io::ErrorKind;
    let directory = claim_directory(path, expected);
    let claimed = directory.join("entry");
    let failed = |error| {
        LoopError::io(
            format!(
                "recovering removal of {} in {}",
                path.display(),
                directory.display()
            ),
            error,
        )
    };
    let sync = |dir: &std::path::Path| runx_runtime::durable::sync_directory(dir).map_err(failed);
    let parent = path
        .parent()
        .ok_or_else(|| LoopError::Invalid("loop file has no parent directory".into()))?;
    let exists = |entry: &std::path::Path| match fs::symlink_metadata(entry) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(failed(error)),
    };
    if let Some(meta) = exists(&directory)? {
        if !meta.is_dir() {
            return Err(LoopError::Refused(format!(
                "expected a private removal directory at {}",
                directory.display()
            )));
        }
        if exists(&claimed)?.is_none() {
            fs::remove_dir(&directory).map_err(failed)?;
        }
    }
    if exists(&claimed)?.is_none() {
        if !is_original(path, expected)? {
            return Ok(());
        }
        let mut create = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            create.mode(0o700);
        }
        create.create(&directory).map_err(failed)?;
        sync(parent)?;
        if let Err(error) = fs::rename(path, &claimed) {
            fs::remove_dir(&directory).map_err(failed)?;
            if error.kind() == ErrorKind::NotFound {
                return Ok(());
            }
            return Err(failed(error));
        }
    }
    sync(&directory)?;
    sync(parent)?;
    // Renaming changes Unix ctime. The stable part still includes the
    // file and volume IDs, birth time, modification time and contents.
    let stable = |token: &str| {
        token
            .split_once('/')
            .map_or(token, |(stable, _)| stable)
            .to_owned()
    };
    if observe_removal(&claimed, false)?.is_none_or(|(token, _)| stable(&token) != stable(expected))
    {
        // Never replace a newer editor save. Leave both files available
        // for reconciliation if another save or a crash intervened.
        // A crash after linking can leave both names for the same
        // replacement. Compare fresh identities, including file and volume,
        // since creating the link itself changes the metadata.
        let restored = || -> Result<bool, LoopError> {
            let Some((token, _)) = observe_removal(&claimed, false)? else {
                return Ok(false);
            };
            is_original(path, &token)
        };
        if exists(&claimed)?.is_some_and(|m| m.is_file())
            && (fs::hard_link(&claimed, path).is_ok() || restored()?)
        {
            sync(parent)?;
        } else {
            return Err(LoopError::Refused(format!(
                "another entry was preserved at {}; reconcile it with {} before retrying",
                claimed.display(),
                path.display()
            )));
        }
    }
    fs::remove_file(&claimed).map_err(failed)?;
    sync(&directory)?;
    fs::remove_dir(&directory).map_err(failed)?;
    Ok(())
}

fn observe_removal(
    path: &std::path::Path,
    deciding: bool,
) -> Result<Option<(String, Vec<u8>)>, LoopError> {
    use std::io::Read;
    let failed = |error| LoopError::io(format!("reading {}", path.display()), error);
    match std::fs::symlink_metadata(path) {
        Ok(entry) if !entry.is_file() => {
            if !deciding {
                return Ok(None);
            }
            return Err(LoopError::Refused(format!(
                "cannot remove {}: expected a regular loop file",
                path.display()
            )));
        }
        Ok(_) => (),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(error)),
    }
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(error)),
    };
    let metadata = file.metadata().map_err(failed)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(failed)?;
    let mut identity = format!(
        "{}:{:?}:{:?}",
        digest(&bytes),
        metadata.modified().map_err(failed)?,
        metadata.created().ok()
    );
    #[cfg(unix)]
    let token = {
        use std::os::unix::fs::MetadataExt;
        identity.push_str(&format!(":{}:{}", metadata.dev(), metadata.ino()));
        format!(
            "{}/{}:{}",
            digest(identity.as_bytes()),
            metadata.ctime(),
            metadata.ctime_nsec()
        )
    };
    #[cfg(windows)]
    let token = {
        let info = winapi_util::file::information(&file).map_err(failed)?;
        if info.file_index() == 0 {
            return Err(LoopError::Refused(format!(
                "no stable file identity for {}",
                path.display()
            )));
        }
        identity.push_str(&format!(
            ":{}:{}",
            info.volume_serial_number(),
            info.file_index()
        ));
        format!("win:{}", digest(identity.as_bytes()))
    };
    #[cfg(not(any(windows, unix)))]
    let token = return Err(LoopError::Refused(
        "cannot verify the file identity for removal on this platform".into(),
    ));
    Ok(Some((token, bytes)))
}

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
    /// Serialize explicit file changes with activation, without locking scheduler reads.
    pub(crate) fn lock_file_change(&self, name: &LoopName) -> Result<std::fs::File, LoopError> {
        let paths = runx_runtime::paths::RunxPaths::resolve(&self.env, self.cwd());
        let directory = paths.project().join("loop-locks");
        let lock = directory.join(format!("{name}.lock"));
        let open = || -> std::io::Result<_> {
            std::fs::create_dir_all(directory)?;
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&lock)?;
            file.lock()?;
            Ok(file)
        };
        open().map_err(|error| LoopError::io(format!("locking loop {name}"), error))
    }

    /// Hold the source decision and its destination in a single order.
    pub(crate) fn lock_files(
        &self,
        one: &LoopName,
        other: &LoopName,
    ) -> Result<(std::fs::File, Option<std::fs::File>), LoopError> {
        let first = one.min(other);
        let last = one.max(other);
        let held = self.lock_file_change(first)?;
        let second = (first != last)
            .then(|| self.lock_file_change(last))
            .transpose()?;
        Ok((held, second))
    }

    /// Caller holds the file lock, so a routing or proposal decision
    /// cannot straddle removal of this file.
    pub(crate) fn file_state(&self, name: &LoopName) -> Result<crate::LoopState, LoopError> {
        let state = self.state_now(name)?;
        if state.removing() {
            return Err(LoopError::Unknown(name.to_string()));
        }
        Ok(state)
    }

    /// Loop `name`'s file as written now, when it has one.
    ///
    /// # Errors
    ///
    /// Returns why the file couldn't be read, or isn't a YAML document.
    pub fn written_file(&self, name: &LoopName) -> Result<Option<WrittenFile>, LoopError> {
        let state = self.state_now(name)?;
        self.written_file_for(name, &state)
    }

    pub(crate) fn written_file_for(
        &self,
        name: &LoopName,
        state: &crate::LoopState,
    ) -> Result<Option<WrittenFile>, LoopError> {
        if state.removing() {
            return Ok(None);
        }
        let Some(mut written) = self.read_written_file(name)? else {
            return Ok(None);
        };
        written.revision = state.revision_token(&written.revision);
        Ok(Some(written))
    }

    pub(crate) fn read_written_file(
        &self,
        name: &LoopName,
    ) -> Result<Option<WrittenFile>, LoopError> {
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

    /// A person makes loop `name` as `new` says ([`Loops::asked_loop`]), its
    /// file written and the loop not started. The same checks hold as for a
    /// new loop a run proposes: the name is free, the file reads, and the
    /// inputs fit the method. Returns the revision token for this file.
    ///
    /// # Errors
    ///
    /// Returns why it was refused, or the file couldn't be written.
    pub fn create(&self, name: &LoopName, mut new: NewLoop) -> Result<String, LoopError> {
        let _change = self.lock_file_change(name)?;
        self.ensure_unclaimed_file(name)?;
        name.as_str().clone_into(&mut new.name);
        let state = check_new_loop(self, &mut new, true)?;
        let bytes = new_loop_bytes(&new, None).map_err(LoopError::Invalid)?;
        if self.write_new(name, &bytes)? {
            Ok(state.revision_token(&digest(&bytes)))
        } else {
            Err(LoopError::at(
                "/loop",
                format!("a loop named {name} exists"),
            ))
        }
    }

    /// A person edits loop `name`'s file as they read it at `revision`: its
    /// brief, inputs, wakes, authority, daily spend, goal or end, each when
    /// given. Whatever else the file says stands. A file changed since they
    /// read it is refused, so no edit undoes one they didn't see.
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
        let _change = self.lock_file_change(name)?;
        self.ensure_unclaimed_file(name)?;
        let state = self.state_now(name)?;
        let Some(WrittenFile {
            revision: current,
            document,
        }) = self.written_file_for(name, &state)?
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
        let (next, _) = self.next_file(document, &edit)?;
        self.write_whole(name, next.as_bytes())?;
        Ok(state.revision_token(&digest(next.as_bytes())))
    }

    /// A loop file's `document` with `edit` written into it, as one edit of
    /// it writes it, whoever gives it: the person's own, or a run's they
    /// accept. Its bytes and the file they read as, refused where the file
    /// wouldn't validate, its goal couldn't be checked or its inputs don't
    /// fit its method.
    ///
    /// # Errors
    ///
    /// Returns why the edited file is refused.
    pub(crate) fn next_file(
        &self,
        mut document: Value,
        edit: &Edit<'_>,
    ) -> Result<(String, LoopFile), LoopError> {
        let Some(map) = document.as_object_mut() else {
            return Err(LoopError::Invalid("the loop file isn't a map".to_owned()));
        };
        if let Some(brief) = edit.brief {
            map.insert("brief".to_owned(), Value::String(brief.to_owned()));
        }
        if let Some(inputs) = &edit.inputs {
            let written = map.get("inputs").and_then(Value::as_object).cloned();
            map.insert(
                "inputs".to_owned(),
                Value::Object(merged_inputs(written.unwrap_or_default(), inputs)?),
            );
        }
        if let Some(on) = &edit.on {
            map.insert("on".to_owned(), json(on)?);
        }
        if let Some(authority) = edit.authority {
            if authority.is_empty() {
                map.shift_remove("authority");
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
        match &edit.goal {
            Some(Some(goal)) => {
                map.insert("goal".to_owned(), Value::Object(goal.clone()));
            }
            Some(None) => {
                map.shift_remove("goal");
            }
            None => {}
        }
        match edit.ends {
            Some(Some(ends)) => {
                crate::file::Ends::parse(ends)?;
                map.insert("ends".to_owned(), Value::String(ends.to_owned()));
            }
            Some(None) => {
                map.shift_remove("ends");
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
        runx_runtime::setup_method_inputs(&skill, &file.calls.method, &inputs, None)
            .map_err(input_refusal)?;
        Ok((next, file))
    }

    /// A person removes loop `name`: its file deleted, and one that runs
    /// stopped in the commit that removes it. Its record stays, so its runs
    /// and what they did can still be read.
    ///
    /// # Errors
    ///
    /// Returns why it couldn't be stopped, or its file couldn't be deleted.
    pub fn remove(&self, name: &LoopName, by: &Actor, now: DateTime<Utc>) -> Result<(), LoopError> {
        self.remove_revision(name, by, now, None, false)
    }

    /// Remove a loop only if its written revision is the one the caller saw.
    pub fn remove_revision(
        &self,
        name: &LoopName,
        by: &Actor,
        now: DateTime<Utc>,
        expected: Option<&str>,
        draft_only: bool,
    ) -> Result<(), LoopError> {
        let _change = self.lock_file_change(name)?;
        self.remove_locked(name, by, now, expected, draft_only, None)
    }

    pub(crate) fn remove_locked(
        &self,
        name: &LoopName,
        by: &Actor,
        now: DateTime<Utc>,
        expected: Option<&str>,
        draft_only: bool,
        acceptance: Option<(&LoopName, &RecordEvent)>,
    ) -> Result<(), LoopError> {
        if draft_only && expected.is_none() {
            return Err(LoopError::Refused(
                "discard needs the reviewed draft revision".to_owned(),
            ));
        }
        let path = name.path(self.cwd());
        let mut state = self.file_state(name)?;
        if draft_only && !state.removed && state.status != Status::New {
            return Err(LoopError::Refused(
                "this loop has already started; discard only removes a draft".to_owned(),
            ));
        }
        if let Some(expected) = expected
            && self
                .written_file_for(name, &state)?
                .is_none_or(|file| file.revision != expected)
        {
            return Err(LoopError::Moved(name.to_string()));
        }
        // The file as it goes, when it validates: its record keeps it, so
        // what was removed stays said, a file written moments ago or while
        // runx was off included.
        let observed = removal_file(&path)?;
        let unlink = observed.as_ref().map(|(token, _)| token.clone());
        if let Some(expected) = expected
            && observed
                .as_ref()
                .is_none_or(|(_, bytes)| state.revision_token(&digest(bytes)) != expected)
        {
            return Err(LoopError::Moved(name.to_string()));
        }
        let going = observed
            .map(|(_, bytes)| bytes)
            .filter(|bytes| LoopFile::parse(bytes).is_ok())
            .and_then(|bytes| {
                let digest = digest(&bytes);
                String::from_utf8(bytes).ok().map(|bytes| (digest, bytes))
            });
        // Its removal, decided on the record as it then stands: one running
        // or paused is stopped in the commit that removes it, and the file
        // that went is kept where the record doesn't hold it yet, since the
        // scheduler may have read it while it was there.
        let (checking, _) = self.decide(name, &mut state, |state| {
            let mut record = Vec::new();
            if matches!(state.status, Status::Running | Status::Paused { .. }) {
                let why = "the person removed it";
                record.push(RecordEvent::Stopped {
                    by: by.clone(),
                    why: why.to_owned(),
                    at: crate::pass::stamp(now),
                    // An ending the person didn't make is told them (§20).
                    told: (!by.is_person()).then(|| format!("{name} was stopped by {by}: {why}")),
                });
            }
            record.extend(
                going
                    .as_ref()
                    .filter(|(digest, _)| !state.revisions.contains_key(digest))
                    .map(|(digest, bytes)| RecordEvent::Revision {
                        digest: digest.clone(),
                        bytes: bytes.clone(),
                        at: crate::pass::stamp(now),
                    }),
            );
            record.push(RecordEvent::Removed {
                unlink: unlink.clone(),
                by: by.clone(),
                at: crate::pass::stamp(now),
            });
            Ok(Decision::action(
                record,
                state.goal.checking.as_ref().map(|check| check.run.clone()),
                acceptance,
            ))
        })?;
        if unlink.is_some() {
            self.write_accepted(name, &mut state, now, Some(name))?;
        }
        // Removal owns exactly the check observed at its commit, even if
        // a host started one between reading the file and removing it.
        if let Some(run) = checking
            && state
                .goal
                .checking
                .as_ref()
                .is_some_and(|check| check.run == run)
        {
            self.finish_removed_check(name, &mut state, now)?;
        }
        Ok(())
    }

    /// Write loop `name`'s file, whole or not at all.
    pub(crate) fn write_whole(&self, name: &LoopName, bytes: &[u8]) -> Result<(), LoopError> {
        let path = name.path(self.cwd());
        Self::ensure_loop_directory(&path)?;
        runx_runtime::durable::replace_file(&path, bytes)
            .map_err(|error| LoopError::io(format!("writing {}", path.display()), error))
    }

    /// Write a new loop unless another writer already took its name.
    pub(crate) fn write_new(&self, name: &LoopName, bytes: &[u8]) -> Result<bool, LoopError> {
        let path = name.path(self.cwd());
        Self::ensure_loop_directory(&path)?;
        match runx_runtime::durable::create_file(&path, bytes) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(LoopError::io(format!("writing {}", path.display()), error)),
        }
    }

    fn ensure_loop_directory(path: &std::path::Path) -> Result<(), LoopError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| LoopError::io("making loops/", error))?;
        }
        Ok(())
    }
}

/// A loop's inputs with an edit's written in: each input it gives replaces
/// that one whole, one it gives as null is taken away, and the rest stand,
/// so an edit names only the inputs it changes.
///
/// # Errors
///
/// Returns why an input given couldn't be read as JSON.
pub(crate) fn merged_inputs(
    mut written: serde_json::Map<String, Value>,
    edit: &JsonObject,
) -> Result<serde_json::Map<String, Value>, LoopError> {
    for (name, value) in edit {
        match value {
            JsonValue::Null => {
                written.shift_remove(name);
            }
            value => {
                written.insert(name.clone(), json(value)?);
            }
        }
    }
    Ok(written)
}

fn json<T: serde::Serialize>(written: &T) -> Result<Value, LoopError> {
    serde_json::to_value(written).map_err(|error| LoopError::Invalid(error.to_string()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::merged_inputs;

    /// An edit names only the inputs it changes: each replaces its own
    /// whole, null takes one away, and the rest stand as written.
    #[test]
    fn an_edit_writes_only_the_inputs_it_gives() -> Result<(), Box<dyn std::error::Error>> {
        let written = json!({"audience": "teams", "mail": {"connector": "nitrosend", "arrives": {"feed": "mail.events"}}, "footer": "Sam"});
        let edit =
            serde_json::from_value(json!({"audience": "teams of 50 to 500", "footer": null}))?;
        let merged = merged_inputs(written.as_object().cloned().unwrap_or_default(), &edit)?;
        assert_eq!(
            serde_json::Value::Object(merged),
            json!({"audience": "teams of 50 to 500", "mail": {"connector": "nitrosend", "arrives": {"feed": "mail.events"}}})
        );
        Ok(())
    }
}

#[cfg(test)]
mod removal_tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn earlier_file_identity_cannot_be_mistaken_for_a_replacement()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("acme.yaml");
        std::fs::write(&path, b"original")?;
        let earlier = digest(b"earlier identity");
        assert!(unlink_original(&path, &earlier).is_err());
        assert_eq!(std::fs::read(&path)?, b"original");
        std::fs::rename(&path, dir.path().join("saved"))?;
        std::fs::write(&path, b"replacement")?;
        assert!(unlink_original(&path, &earlier).is_err());
        assert_eq!(std::fs::read(&path)?, b"replacement");
        Ok(())
    }

    #[test]
    fn recovery_checks_the_file_actually_claimed() -> Result<(), Box<dyn std::error::Error>> {
        for (replace, conflict, restored) in [
            (false, false, false),
            (true, false, false),
            (true, false, true),
            (true, true, false),
        ] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("acme.yaml");
            std::fs::write(&path, b"original")?;
            let (token, _) = removal_file(&path)?.ok_or("missing original")?;
            let claim = claim_directory(&path, &token);
            std::fs::create_dir(&claim)?;
            if replace {
                std::fs::rename(&path, dir.path().join("old"))?;
                std::fs::write(&path, b"replacement")?;
            }
            std::fs::rename(&path, claim.join("entry"))?;
            if restored {
                std::fs::hard_link(claim.join("entry"), &path)?;
            }
            if conflict {
                std::fs::write(&path, b"newest")?;
            }
            assert!(removal_pending(&path, &token)?);
            let result = unlink_original(&path, &token);
            if conflict {
                assert!(result.is_err());
                assert_eq!(std::fs::read(&path)?, b"newest");
                assert_eq!(std::fs::read(claim.join("entry"))?, b"replacement");
            } else {
                result?;
                assert!(!claim.exists());
                if replace {
                    assert_eq!(std::fs::read(&path)?, b"replacement");
                } else {
                    assert!(!path.exists());
                }
            }
        }
        Ok(())
    }
}
