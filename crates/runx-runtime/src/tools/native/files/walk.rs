//! Native bounded listing and search, ignore-file aware.
//!
//! A listing walks a directory; a search walks one, or reads one file. Both
//! walk beneath one resolved root, honour the project's ignore files as
//! Git does, never descend into `.git` or `.runx`, and skip a nested Git
//! worktree (a directory whose `.git` is a file) unless the request names a
//! path inside it, so agents that keep worktrees under the project do not see
//! every file twice. Secret paths are never listed or searched.

use std::io::{self, Read as _};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use ignore::WalkBuilder;
use regex::{Regex, RegexBuilder};

use runx_contracts::schema::{BoundedVec, NonEmptyString};
use runx_contracts::{
    Digest, FS_LIST_MAX_ENTRIES, FS_SEARCH_MAX_CONTEXT_LINES, FS_SEARCH_MAX_MATCHES, FileEntryKind,
    FileList, FileListEntry, FileSearch, FileSearchMatch,
};

use super::super::{NativeInvocation, invalid_input, non_empty};
use super::capability::{FileListInput, FileSearchInput};
use crate::RuntimeError;
use crate::services::is_secret_path;

pub(super) const LIST_TOOL: &str = "fs.list";
pub(super) const SEARCH_TOOL: &str = "fs.search";
const MAX_DEPTH: u64 = 16;
const MAX_LIST_ENTRIES: u64 = FS_LIST_MAX_ENTRIES as u64;
const MAX_SEARCH_RESULTS: u64 = FS_SEARCH_MAX_MATCHES as u64;
const MAX_CONTEXT_LINES: u64 = FS_SEARCH_MAX_CONTEXT_LINES as u64;
const MAX_SEARCHED_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_LINE_CHARS: usize = 500;
const BINARY_PROBE_BYTES: usize = 8 * 1024;

pub(super) fn list(
    invocation: &NativeInvocation<'_, FileListInput>,
) -> Result<FileList, RuntimeError> {
    let inputs = invocation.inputs;
    let rooted = crate::services::rooted(&inputs.path);
    let named = super::Named {
        prefix: rooted.prefix.as_deref(),
    };
    let path = rooted.below.as_str();
    let root = super::read_root(LIST_TOOL, &rooted, invocation)?;
    let depth = bounded(LIST_TOOL, "depth", inputs.depth, MAX_DEPTH)?;
    let limit = bounded(
        LIST_TOOL,
        "max_entries",
        inputs.max_entries,
        MAX_LIST_ENTRIES,
    )?;
    let glob = matcher(LIST_TOOL, inputs.glob.as_deref())?;
    let start = walk_start(LIST_TOOL, &root.directory, path)?;
    if !start.is_dir() {
        return Err(invalid_input(LIST_TOOL, "path must be a directory"));
    }
    let after = inputs
        .after
        .as_deref()
        .map(|after| resumed_after(&root.directory, &named, after))
        .transpose()?;
    let mut entries = Vec::new();
    let mut truncated = false;
    let mut skipped = Skipped::default();
    let depth = usize::try_from(depth).unwrap_or(usize::MAX);
    for entry in walker(&start, Some(depth), root.secrets, after.clone()) {
        let Some(entry) =
            skipped.entry(entry, LIST_TOOL, &root.directory, &named, &mut truncated)?
        else {
            continue;
        };
        // What holds `after` is walked to reach what follows it, and isn't
        // listed again.
        if entry.depth() == 0 || after.as_deref().is_some_and(|after| entry.path() <= after) {
            continue;
        }
        if glob
            .as_ref()
            .is_some_and(|glob| !glob.is_match(relative(&root.directory, entry.path())))
        {
            continue;
        }
        if entries.len() as u64 == limit {
            truncated = true;
            break;
        }
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        let kind = if file_type.is_dir() {
            FileEntryKind::Directory
        } else if file_type.is_symlink() {
            FileEntryKind::Symlink
        } else {
            FileEntryKind::File
        };
        let bytes = (kind == FileEntryKind::File)
            .then(|| entry.metadata().ok().map(|metadata| metadata.len()))
            .flatten();
        entries.push(FileListEntry {
            path: non_empty(
                LIST_TOOL,
                "path",
                named.path(&relative(&root.directory, entry.path())),
            )?,
            kind,
            bytes,
        });
    }
    Ok(FileList {
        path: non_empty(
            LIST_TOOL,
            "path",
            named.path(&relative(&root.directory, &start)),
        )?,
        entries: BoundedVec::new(entries)
            .ok_or_else(|| invalid_input(LIST_TOOL, "listing exceeded its entry bound"))?,
        truncated,
        skipped: BoundedVec::new(skipped.paths),
    })
}

pub(super) fn search(
    invocation: &NativeInvocation<'_, FileSearchInput>,
) -> Result<FileSearch, RuntimeError> {
    let inputs = invocation.inputs;
    let rooted = crate::services::rooted(&inputs.path);
    let named = super::Named {
        prefix: rooted.prefix.as_deref(),
    };
    let path = rooted.below.as_str();
    let root = super::read_root(SEARCH_TOOL, &rooted, invocation)?;
    let limit = bounded(
        SEARCH_TOOL,
        "max_results",
        inputs.max_results,
        MAX_SEARCH_RESULTS,
    )?;
    let context = usize::try_from(inputs.context_lines)
        .ok()
        .filter(|lines| *lines as u64 <= MAX_CONTEXT_LINES)
        .ok_or_else(|| {
            invalid_input(
                SEARCH_TOOL,
                format!("context_lines must be 0-{MAX_CONTEXT_LINES}"),
            )
        })?;
    let pattern = pattern(inputs)?;
    let glob = matcher(SEARCH_TOOL, inputs.glob.as_deref())?;
    let start = walk_start(SEARCH_TOOL, &root.directory, path)?;
    let mut matches = Vec::new();
    let mut files_searched = 0_u64;
    let mut truncated = false;
    let mut skipped = Skipped::default();
    'files: for entry in walker(&start, None, root.secrets, None) {
        let Some(entry) =
            skipped.entry(entry, SEARCH_TOOL, &root.directory, &named, &mut truncated)?
        else {
            continue;
        };
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        // A glob is matched under the root it searches, and a match is
        // named as its caller names the root.
        let under_root = relative(&root.directory, entry.path());
        if glob
            .as_ref()
            .is_some_and(|glob| !glob.is_match(&under_root))
        {
            continue;
        }
        let path = named.path(&under_root);
        let (text, digest) = match searchable_text(entry.path()) {
            Ok(Some(text)) => text,
            Ok(None) => continue,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                skipped.record(path, &mut truncated);
                continue;
            }
            Err(error) => return Err(RuntimeError::io(format!("reading {path}"), error)),
        };
        files_searched += 1;
        let lines = text.lines().collect::<Vec<_>>();
        for (index, line) in lines.iter().enumerate() {
            if !pattern.is_match(line) {
                continue;
            }
            if matches.len() as u64 == limit {
                truncated = true;
                break 'files;
            }
            let context_of = |lines: &[&str]| {
                BoundedVec::new(lines.iter().map(|line| clip(line)).collect())
                    .ok_or_else(|| invalid_input(SEARCH_TOOL, "context exceeded its line bound"))
            };
            matches.push(FileSearchMatch {
                path: non_empty(SEARCH_TOOL, "path", path.clone())?,
                line: NonZeroU64::MIN.saturating_add(index as u64),
                text: clip(line),
                before: context_of(&lines[index.saturating_sub(context)..index])?,
                after: context_of(&lines[index + 1..(index + 1 + context).min(lines.len())])?,
                content_digest: digest.clone(),
            });
        }
    }
    Ok(FileSearch {
        matches: BoundedVec::new(matches)
            .ok_or_else(|| invalid_input(SEARCH_TOOL, "search exceeded its match bound"))?,
        files_searched,
        truncated,
        skipped: BoundedVec::new(skipped.paths),
    })
}

fn pattern(inputs: &FileSearchInput) -> Result<Regex, RuntimeError> {
    if inputs.pattern.is_empty() {
        return Err(invalid_input(SEARCH_TOOL, "pattern must not be empty"));
    }
    let source = if inputs.regex {
        inputs.pattern.clone()
    } else {
        regex::escape(&inputs.pattern)
    };
    RegexBuilder::new(&source)
        .case_insensitive(!inputs.case_sensitive)
        .size_limit(1024 * 1024)
        .build()
        .map_err(|error| invalid_input(SEARCH_TOOL, format!("pattern is invalid: {error}")))
}

/// The matcher a `glob` input compiles to, matched against a path under the
/// root it's read under.
fn matcher(tool: &str, glob: Option<&str>) -> Result<Option<globset::GlobMatcher>, RuntimeError> {
    glob.map(|glob| {
        globset::Glob::new(glob)
            .map(|glob| glob.compile_matcher())
            .map_err(|error| invalid_input(tool, format!("glob is invalid: {error}")))
    })
    .transpose()
}

/// Where a listing named `after`, as an earlier listing returned it, is
/// under `root`: a walk goes on after it.
fn resumed_after(
    root: &Path,
    named: &super::Named<'_>,
    after: &str,
) -> Result<PathBuf, RuntimeError> {
    let below = match named.prefix {
        None => after,
        Some(prefix) => {
            let prefix = prefix.trim_end_matches('/');
            after
                .strip_prefix(prefix)
                .and_then(|rest| rest.strip_prefix('/'))
                .ok_or_else(|| {
                    invalid_input(LIST_TOOL, "after must be a path this listing returns")
                })?
        }
    };
    crate::services::admit_relative(Path::new(below))
        .map_err(|error| invalid_input(LIST_TOOL, format!("after {error}")))?;
    Ok(root.join(below))
}

/// What `requested` names under `root`, through any symlink.
fn walk_start(tool: &str, root: &Path, requested: &str) -> Result<PathBuf, RuntimeError> {
    let requested = Path::new(requested);
    crate::services::admit_relative(requested)
        .map_err(|error| invalid_input(tool, error.to_string()))?;
    let start = root
        .join(requested)
        .canonicalize()
        .map_err(|error| invalid_input(tool, format!("path is unavailable: {error}")))?;
    let relative = start
        .strip_prefix(root)
        .map_err(|_| invalid_input(tool, "path escapes the root"))?;
    crate::services::admit_non_secret(relative)
        .map_err(|error| invalid_input(tool, error.to_string()))?;
    Ok(start)
}

/// The bounded list of entries the filesystem refused to open.
#[derive(Default)]
struct Skipped {
    paths: Vec<NonEmptyString>,
}

impl Skipped {
    fn record(&mut self, path: String, truncated: &mut bool) {
        if self.paths.len() == 100 {
            *truncated = true;
        } else if let Some(path) = NonEmptyString::new(path) {
            self.paths.push(path);
        }
    }

    fn entry(
        &mut self,
        entry: Result<ignore::DirEntry, ignore::Error>,
        tool: &str,
        root: &Path,
        named: &super::Named<'_>,
        truncated: &mut bool,
    ) -> Result<Option<ignore::DirEntry>, RuntimeError> {
        match entry {
            Ok(entry) => Ok(Some(entry)),
            Err(error) => {
                if error
                    .io_error()
                    .is_some_and(|error| error.kind() == io::ErrorKind::PermissionDenied)
                    && let Some(path) = walker_error_path(&error)
                {
                    self.record(named.path(&relative(root, path)), truncated);
                    return Ok(None);
                }
                Err(invalid_input(tool, error.to_string()))
            }
        }
    }
}

fn walker_error_path(error: &ignore::Error) -> Option<&Path> {
    match error {
        ignore::Error::WithPath { path, .. } => Some(path),
        ignore::Error::WithDepth { err, .. } | ignore::Error::WithLineNumber { err, .. } => {
            walker_error_path(err)
        }
        _ => None,
    }
}

/// A walk under `start` that honours ignore rules there and skips protected
/// paths, and, given `after`, walks only what comes after it. A walk visits a
/// directory's entries by name, each directory before what it holds, which is
/// the order of paths compared part by part: what's before `after` and
/// doesn't hold it is never walked.
fn walker(
    start: &Path,
    depth: Option<usize>,
    secrets: crate::services::FileSecrets,
    after: Option<PathBuf>,
) -> ignore::Walk {
    let start_owned = start.to_path_buf();
    let mut builder = WalkBuilder::new(start);
    builder
        .hidden(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .ignore(true)
        .parents(false)
        .require_git(false)
        .follow_links(false)
        .sort_by_file_name(|left, right| left.cmp(right))
        .max_depth(depth);
    builder.filter_entry(move |entry| {
        let path = entry.path();
        if path == start_owned {
            return true;
        }
        let inside = path.strip_prefix(&start_owned).unwrap_or(path);
        if is_secret_path(inside) || secrets.contains(path) {
            return false;
        }
        if after
            .as_deref()
            .is_some_and(|after| path < after && !after.starts_with(path))
        {
            return false;
        }
        !(entry.file_type().is_some_and(|kind| kind.is_dir()) && path.join(".git").is_file())
    });
    builder.build()
}

/// A file's text and digest, or nothing for a file too large or binary to
/// search.
fn searchable_text(path: &Path) -> io::Result<Option<(String, Digest)>> {
    let metadata = std::fs::metadata(path)?;
    if metadata.len() > MAX_SEARCHED_FILE_BYTES {
        return Ok(None);
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    std::fs::File::open(path)?
        .take(MAX_SEARCHED_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_SEARCHED_FILE_BYTES {
        return Ok(None);
    }
    if bytes[..bytes.len().min(BINARY_PROBE_BYTES)].contains(&0) {
        return Ok(None);
    }
    let digest = Digest::of(&bytes);
    Ok(String::from_utf8(bytes).ok().map(|text| (text, digest)))
}

fn bounded(tool: &str, field: &str, value: u64, maximum: u64) -> Result<u64, RuntimeError> {
    if value == 0 || value > maximum {
        return Err(invalid_input(tool, format!("{field} must be 1-{maximum}")));
    }
    Ok(value)
}

fn relative(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    let text = relative
        .to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/");
    if text.is_empty() {
        ".".to_owned()
    } else {
        text
    }
}

fn clip(line: &str) -> String {
    if line.chars().count() <= MAX_LINE_CHARS {
        return line.to_owned();
    }
    let mut clipped = line.chars().take(MAX_LINE_CHARS).collect::<String>();
    clipped.push('…');
    clipped
}

#[cfg(test)]
mod tests;
