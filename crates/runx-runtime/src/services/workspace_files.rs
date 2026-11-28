use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read as _, Write};
use std::path::{Component, Path, PathBuf};

use runx_contracts::{Digest, JsonObject, JsonValue, Reach};
use sha2::{Digest as _, Sha256};
use thiserror::Error;

mod artifacts;
mod project_artifacts;

pub(crate) use project_artifacts::{is_project_artifact, persist_json_bytes};
pub use project_artifacts::{
    persist_canonical_json_artifact, persist_json_artifact, read_json_artifact,
};

pub(crate) use artifacts::{
    ArtifactPageEncoding, ArtifactRecordPage, DEFAULT_ARTIFACT_PAGE_BYTES, LocalArtifactService,
    MAX_ARTIFACT_BYTES,
};

/// Canonical paths named by the caller's run inputs, captured at admission.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct InputPaths {
    directories: BTreeSet<PathBuf>,
    files: BTreeSet<PathBuf>,
}

impl InputPaths {
    pub(crate) fn is_empty(&self) -> bool {
        self.directories.is_empty() && self.files.is_empty()
    }

    pub(crate) fn from_inputs(inputs: &JsonObject) -> Self {
        let mut paths = Self::default();
        let mut pending = inputs.values().collect::<Vec<_>>();
        while let Some(value) = pending.pop() {
            match value {
                JsonValue::Object(values) => pending.extend(values.values()),
                JsonValue::Array(values) => pending.extend(values.iter()),
                JsonValue::String(value) => {
                    let named = Path::new(value);
                    if !named.is_absolute() || is_secret_path(named) {
                        continue;
                    }
                    let Ok(path) = named.canonicalize() else {
                        continue;
                    };
                    if is_secret_path(&path) {
                        continue;
                    }
                    if path.is_dir() {
                        paths.directories.insert(path);
                    } else if path.is_file() {
                        paths.files.insert(path);
                    }
                }
                _ => {}
            }
        }
        paths
    }

    pub(crate) fn for_child(&self, inputs: &JsonObject) -> Self {
        let mut child = Self::from_inputs(inputs);
        child.directories.retain(|path| self.covers_directory(path));
        child.files.retain(|path| self.permits_file(path));
        child
    }

    fn covers_directory(&self, path: &Path) -> bool {
        self.directories.iter().any(|root| path.starts_with(root))
    }

    fn permits_file(&self, path: &Path) -> bool {
        self.files.contains(path) || self.covers_directory(path)
    }
}

/// Paths the operator registered as mounted secrets. Loading these reads
/// their locators from the home config without opening the secret files.
#[derive(Default)]
pub(crate) struct FileSecrets(BTreeSet<PathBuf>);

impl FileSecrets {
    pub(crate) fn load(
        env: &std::collections::BTreeMap<String, String>,
        skill_directory: &Path,
    ) -> Result<Self, WorkspaceFileError> {
        use crate::secrets::{SecretSource, list};
        let paths = crate::RunxPaths::resolve(env, skill_directory);
        let mut files = BTreeSet::new();
        for secret in list(&paths).map_err(WorkspaceFileError::SecretConfig)? {
            if let SecretSource::Reference { reference, .. } = secret.source
                && reference.scheme() == "file"
            {
                let path = Path::new(reference.locator());
                files.insert(path.to_path_buf());
                if let Ok(resolved) = path.canonicalize() {
                    files.insert(resolved);
                }
            }
        }
        Ok(Self(files))
    }

    pub(crate) fn contains(&self, path: &Path) -> bool {
        mounted_secret_path(path) || self.0.contains(path)
    }

    pub(crate) fn admit(&self, path: &Path) -> Result<(), WorkspaceFileError> {
        if self.contains(path) || path.canonicalize().is_ok_and(|path| self.contains(&path)) {
            return Err(WorkspaceFileError::Secret(path.to_path_buf()));
        }
        Ok(())
    }
}

pub(crate) struct ScopedRead {
    pub(crate) directory: PathBuf,
    pub(crate) secrets: FileSecrets,
}

impl ScopedRead {
    fn admitted(
        directory: PathBuf,
        below: &Path,
        env: &std::collections::BTreeMap<String, String>,
        skill_directory: &Path,
    ) -> Result<Self, WorkspaceFileError> {
        let secrets = FileSecrets::load(env, skill_directory)?;
        secrets.admit(&directory.join(below))?;
        Ok(Self { directory, secrets })
    }
}

pub(crate) fn admit_relative(path: &Path) -> Result<(), WorkspaceFileError> {
    validate_relative_file_path(path)?;
    admit_non_secret(path)
}

pub(crate) fn admit_non_secret(path: &Path) -> Result<(), WorkspaceFileError> {
    if is_secret_path(path) {
        return Err(WorkspaceFileError::Secret(path.to_path_buf()));
    }
    Ok(())
}

/// Protected state and conventional credential files, under every reach.
pub(crate) fn is_secret_path(path: &Path) -> bool {
    mounted_secret_path(path)
        || path.components().any(|component| {
            let Component::Normal(segment) = component else {
                return false;
            };
            let name = segment.to_string_lossy().to_ascii_lowercase();
            let environment_file = (name == ".env" || name.starts_with(".env."))
                && !matches!(
                    name.as_str(),
                    ".env.example" | ".env.sample" | ".env.template"
                );
            environment_file
                || [".pem", ".key", ".p12"]
                    .iter()
                    .any(|extension| name.ends_with(extension))
                || name.starts_with("id_rsa")
                || name.starts_with("id_ed25519")
                || matches!(
                    name.as_str(),
                    ".runx"
                        | ".git"
                        | ".priv"
                        | ".ssh"
                        | ".aws"
                        | ".gnupg"
                        | ".kube"
                        | ".envrc"
                        | ".npmrc"
                        | ".netrc"
                        | ".pgpass"
                )
        })
}

fn mounted_secret_path(path: &Path) -> bool {
    ["/run/secrets", "/var/run/secrets", "/run/credentials"]
        .iter()
        .any(|root| path.starts_with(root))
}

pub(crate) struct WorkspaceFile {
    path: PathBuf,
    relative_path: String,
    bytes: u64,
}

/// A window of a text file's lines: the lines asked for, as far as a read's
/// bytes hold them, with the whole file's size, line count and digest.
#[derive(Debug)]
pub(crate) struct WorkspaceTextWindow {
    pub(crate) relative_path: String,
    pub(crate) contents: String,
    pub(crate) bytes: u64,
    /// More of the file follows what the window holds.
    pub(crate) truncated: bool,
    pub(crate) total_lines: u64,
    pub(crate) digest: Digest,
}

/// The lines a window keeps, taken as the file streams past: only the
/// window and the line it's in are held, however large the file.
struct LineWindow {
    first: u64,
    count: u64,
    max_bytes: usize,
    pending: Vec<u8>,
    index: u64,
    taken: u64,
    contents: String,
    cut: bool,
    invalid: bool,
}

impl LineWindow {
    fn line(&mut self, line: &[u8]) {
        let Ok(text) = std::str::from_utf8(line) else {
            self.invalid = true;
            return;
        };
        if self.index >= self.first && !self.cut && self.taken < self.count {
            if self.contents.len() + text.len() > self.max_bytes {
                // A first line past the window's bytes is cut at a character.
                if self.taken == 0 {
                    let mut end = self.max_bytes.min(text.len());
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    self.contents.push_str(text.get(..end).unwrap_or_default());
                }
                self.cut = true;
            } else {
                self.contents.push_str(text);
                self.taken += 1;
            }
        }
        self.index += 1;
    }
}

impl Write for LineWindow {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let mut rest = bytes;
        while let Some(at) = memchr::memchr(b'\n', rest) {
            let (head, tail) = rest.split_at(at + 1);
            if self.pending.is_empty() {
                self.line(head);
            } else {
                self.pending.extend_from_slice(head);
                let line = std::mem::take(&mut self.pending);
                self.line(&line);
            }
            rest = tail;
        }
        self.pending.extend_from_slice(rest);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum WorkspaceFileError {
    #[error("workspace file path must be a non-empty relative path")]
    InvalidPath,
    #[error("workspace root is unavailable: {0}")]
    RootUnavailable(std::io::Error),
    #[error("workspace root is not a directory")]
    RootNotDirectory,
    #[error("a $package path names a file in its package, and {0} is outside it")]
    OutsidePackage(String),
    #[error("workspace file {path} is unavailable: {source}")]
    Unavailable {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("workspace file {0} escapes the workspace root")]
    EscapesRoot(PathBuf),
    #[error("path {0} is outside the run's workspace and the paths named by its inputs")]
    OutsideInputs(PathBuf),
    #[error("path {0} is outside the run's workspace")]
    OutsideWorkspace(PathBuf),
    #[error("{0} is a secret or runx's own state, which this run cannot read or write")]
    Secret(PathBuf),
    #[error("cannot check protected file paths: {0}")]
    SecretConfig(crate::secrets::SecretError),
    #[error("workspace file {0} is not a regular file")]
    NotAFile(PathBuf),
    #[error("workspace file {path} exceeds the {max_bytes}-byte structured-input limit")]
    TooLarge { path: PathBuf, max_bytes: u64 },
    #[error("workspace file {0} is not valid UTF-8")]
    InvalidUtf8(PathBuf),
    #[error("local artifact media_type must be non-empty")]
    InvalidMediaType,
    #[error("workspace artifact {path} exceeds the {max_bytes}-byte admission limit")]
    ArtifactTooLarge { path: PathBuf, max_bytes: u64 },
    #[error("local artifact snapshot is unavailable: {0}")]
    SnapshotUnavailable(std::io::Error),
    #[error("local artifact store is unavailable")]
    ArtifactStoreUnavailable,
    #[error("project artifact digest or byte count differs from the selected descriptor")]
    ArtifactDescriptorMismatch,
    #[error("local artifact snapshot manifest is corrupt or not bound to this reference")]
    SnapshotIntegrity,
    #[error(
        "the artifact snapshot is from before runx 0.12, which 0.12 doesn't read; admit or open its artifact again"
    )]
    SnapshotBeforeThisRunx,
    #[error("local artifact reference is malformed")]
    InvalidArtifactReference,
    #[error("local artifact reference is unknown in this run")]
    UnknownArtifactReference,
    #[error("artifact page size must be between 1 and {maximum} bytes")]
    InvalidPageSize { maximum: usize },
    #[error("artifact offset {offset} exceeds artifact length {bytes}")]
    InvalidArtifactOffset { offset: u64, bytes: u64 },
    #[error("artifact UTF-8 page offset {0} is not a character boundary")]
    InvalidArtifactUtf8Offset(u64),
    #[error("artifact JSON-array framing failed at byte {offset}: {message}")]
    InvalidArtifactFraming { offset: u64, message: String },
}

pub fn read_workspace_text(
    root: &Path,
    requested: &Path,
    max_bytes: u64,
) -> Result<String, WorkspaceFileError> {
    let source = WorkspaceFile::resolve(root, requested, Reach::Inputs)?;
    if source.bytes > max_bytes {
        return Err(WorkspaceFileError::TooLarge {
            path: requested.to_path_buf(),
            max_bytes,
        });
    }
    source.read_text(max_bytes)
}

impl WorkspaceFile {
    /// The file `requested` names under `root`, resolved through any symlink
    /// and refused if it leaves the root or `bounds` keep it from the run.
    pub(crate) fn resolve(
        root: &Path,
        requested: &Path,
        _reach: Reach,
    ) -> Result<Self, WorkspaceFileError> {
        admit_relative(requested)?;
        let root = std::fs::canonicalize(root).map_err(WorkspaceFileError::RootUnavailable)?;
        let path = std::fs::canonicalize(root.join(requested)).map_err(|source| {
            WorkspaceFileError::Unavailable {
                path: requested.to_path_buf(),
                source,
            }
        })?;
        if path != root && !path.starts_with(&root) {
            return Err(WorkspaceFileError::EscapesRoot(requested.to_path_buf()));
        }
        if let Ok(resolved) = path.strip_prefix(&root) {
            admit_non_secret(resolved)?;
        }
        if !path.is_file() {
            return Err(WorkspaceFileError::NotAFile(requested.to_path_buf()));
        }
        let bytes = path
            .metadata()
            .map_err(|source| WorkspaceFileError::Unavailable {
                path: requested.to_path_buf(),
                source,
            })?
            .len();
        let relative_path = path
            .strip_prefix(&root)
            .map_err(|_| WorkspaceFileError::EscapesRoot(requested.to_path_buf()))?
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        Ok(Self {
            path,
            relative_path,
            bytes,
        })
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }

    /// The whole file as text, within `max_bytes`.
    pub(crate) fn read_text(&self, max_bytes: u64) -> Result<String, WorkspaceFileError> {
        let capacity = usize::try_from(self.bytes.min(max_bytes)).unwrap_or(0);
        let mut bytes = Vec::with_capacity(capacity);
        self.copy_and_digest(&mut bytes, max_bytes)?;
        String::from_utf8(bytes)
            .map_err(|_| WorkspaceFileError::InvalidUtf8(self.relative_path.clone().into()))
    }

    /// The lines from `start_line`, at most `line_count` of them within
    /// `max_bytes`, read in one pass that also digests and counts the whole
    /// file, so a read of a large file holds only its window.
    pub(crate) fn read_lines(
        &self,
        start_line: u64,
        line_count: u64,
        max_bytes: usize,
    ) -> Result<WorkspaceTextWindow, WorkspaceFileError> {
        let mut window = LineWindow {
            first: start_line.saturating_sub(1),
            count: line_count,
            max_bytes,
            pending: Vec::new(),
            index: 0,
            taken: 0,
            contents: String::new(),
            cut: false,
            invalid: false,
        };
        let (bytes, digest) = self.copy_and_digest(&mut window, u64::MAX)?;
        if !window.pending.is_empty() {
            let last = std::mem::take(&mut window.pending);
            window.line(&last);
        }
        if window.invalid {
            return Err(WorkspaceFileError::InvalidUtf8(
                self.relative_path.clone().into(),
            ));
        }
        let truncated = window.cut || window.first.saturating_add(window.taken) < window.index;
        Ok(WorkspaceTextWindow {
            relative_path: self.relative_path.clone(),
            contents: window.contents,
            bytes,
            truncated,
            total_lines: window.index,
            digest,
        })
    }

    pub(crate) fn copy_and_digest(
        &self,
        target: &mut impl Write,
        max_bytes: u64,
    ) -> Result<(u64, Digest), WorkspaceFileError> {
        if self.bytes > max_bytes {
            return Err(WorkspaceFileError::ArtifactTooLarge {
                path: self.relative_path.clone().into(),
                max_bytes,
            });
        }
        let mut source =
            File::open(&self.path).map_err(|source| WorkspaceFileError::Unavailable {
                path: self.relative_path.clone().into(),
                source,
            })?;
        let mut digest = Sha256::new();
        let mut total = 0_u64;
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            let read =
                source
                    .read(&mut buffer)
                    .map_err(|source| WorkspaceFileError::Unavailable {
                        path: self.relative_path.clone().into(),
                        source,
                    })?;
            if read == 0 {
                break;
            }
            total = total
                .checked_add(read as u64)
                .ok_or_else(|| WorkspaceFileError::TooLarge {
                    path: self.relative_path.clone().into(),
                    max_bytes,
                })?;
            if total > max_bytes {
                return Err(WorkspaceFileError::TooLarge {
                    path: self.relative_path.clone().into(),
                    max_bytes,
                });
            }
            digest.update(&buffer[..read]);
            target
                .write_all(&buffer[..read])
                .map_err(WorkspaceFileError::SnapshotUnavailable)?;
        }
        Ok((total, Digest::from_sha256(digest.finalize().into())))
    }
}

fn validate_relative_file_path(requested: &Path) -> Result<(), WorkspaceFileError> {
    if requested.as_os_str().is_empty()
        || requested.is_absolute()
        || requested
            .components()
            .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
    {
        return Err(WorkspaceFileError::InvalidPath);
    }
    Ok(())
}

/// The base a path names its package's own files by: `$package`, or
/// `$package/<path in it>`.
pub(crate) const PACKAGE_BASE: &str = "$package";

/// The path below its package that `path` names, when it names one by
/// [`PACKAGE_BASE`]: empty for the package itself.
pub(crate) fn package_path(path: &str) -> Option<&str> {
    match path.strip_prefix(PACKAGE_BASE)? {
        "" => Some(""),
        rest => rest.strip_prefix('/'),
    }
}

/// Where a path a caller names is read: the root it resolves under, the path
/// below that root, and how a result names what it read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Rooted {
    /// The root: the workspace (`root`), [`PACKAGE_BASE`], or an absolute
    /// directory outside the workspace.
    pub(crate) base: String,
    /// The path below `base`, `.` for the root itself.
    pub(crate) below: String,
    /// What a result puts before `below` to name the file as its caller did:
    /// none for a path from the workspace root.
    pub(crate) prefix: Option<String>,
}

/// Split a workspace, package or absolute path into its directory and
/// the path beneath it, preserving how the caller named it.
pub(crate) fn rooted(path: &str) -> Rooted {
    if let Some(rest) = package_path(path) {
        return Rooted {
            base: PACKAGE_BASE.to_owned(),
            below: if rest.is_empty() { "." } else { rest }.to_owned(),
            prefix: Some(PACKAGE_BASE.to_owned()),
        };
    }
    let named = Path::new(path);
    if !named.is_absolute() {
        return Rooted {
            base: ".".to_owned(),
            below: path.to_owned(),
            prefix: None,
        };
    }
    if named.is_dir() {
        return Rooted {
            base: path.to_owned(),
            below: ".".to_owned(),
            prefix: Some(path.to_owned()),
        };
    }
    match (named.parent(), named.file_name()) {
        (Some(parent), Some(name)) => {
            let parent = parent.to_string_lossy().into_owned();
            Rooted {
                base: parent.clone(),
                below: name.to_string_lossy().into_owned(),
                prefix: Some(parent),
            }
        }
        _ => Rooted {
            base: path.to_owned(),
            below: ".".to_owned(),
            prefix: Some(path.to_owned()),
        },
    }
}

/// The directory a native tool works in, within the workspace, an explicit
/// input directory, or the skill's own package when named as `$package`.
pub(crate) fn resolve_scoped_root(
    requested_root: &str,
    env: &std::collections::BTreeMap<String, String>,
    skill_directory: &Path,
    reach: Reach,
    input_paths: &InputPaths,
) -> Result<PathBuf, WorkspaceFileError> {
    let (named, root, bound, package) = resolve_root(requested_root, env, skill_directory)?;
    if root.starts_with(&bound)
        || (!package && reach == Reach::Inputs && input_paths.covers_directory(&root))
    {
        return Ok(root);
    }
    Err(if package {
        WorkspaceFileError::OutsidePackage(requested_root.to_owned())
    } else {
        outside(reach, named)
    })
}

/// Admit the parent of one read. A single-file input grants no directory
/// access: only the exact canonical file named by this request can use it.
pub(crate) fn resolve_read_root(
    requested: &Rooted,
    env: &std::collections::BTreeMap<String, String>,
    skill_directory: &Path,
    reach: Reach,
    input_paths: &InputPaths,
) -> Result<ScopedRead, WorkspaceFileError> {
    let below = Path::new(&requested.below);
    admit_relative(below)?;
    let (named, root, bound, package) = resolve_root(&requested.base, env, skill_directory)?;
    if root.starts_with(&bound)
        || (!package && reach == Reach::Inputs && input_paths.covers_directory(&root))
    {
        return ScopedRead::admitted(root, below, env, skill_directory);
    }
    if package {
        return Err(WorkspaceFileError::OutsidePackage(requested.base.clone()));
    }
    if reach == Reach::Inputs && Path::new(&requested.base).is_absolute() && below != Path::new(".")
    {
        let candidate = root.join(below);
        if let Ok(resolved) = candidate.canonicalize() {
            admit_non_secret(&resolved)?;
            // Keep the subsequent read under this parent. A sibling cannot
            // use a grant for this file, and a file grant cannot start a walk.
            if resolved == candidate && input_paths.files.contains(&resolved) && resolved.is_file()
            {
                return ScopedRead::admitted(root, below, env, skill_directory);
            }
        }
    }
    Err(outside(reach, named.join(below)))
}

fn outside(reach: Reach, path: PathBuf) -> WorkspaceFileError {
    match reach {
        Reach::Workspace => WorkspaceFileError::OutsideWorkspace(path),
        Reach::Inputs => WorkspaceFileError::OutsideInputs(path),
    }
}

/// What a run may not reach is judged below its workspace, the base runx
/// gave it, so a workspace that itself lies under runx's own state, as a
/// test case's does, is still the run's. A path outside the workspace, which
/// only a run input can name, is judged whole.
fn admit_below(workspace: &Path, path: &Path) -> Result<(), WorkspaceFileError> {
    admit_non_secret(path.strip_prefix(workspace).unwrap_or(path))
}

fn resolve_root(
    requested: &str,
    env: &std::collections::BTreeMap<String, String>,
    skill_directory: &Path,
) -> Result<(PathBuf, PathBuf, PathBuf, bool), WorkspaceFileError> {
    let package = package_path(requested);
    let (base, path) = match package {
        Some(path) => (skill_directory.to_path_buf(), Path::new(path)),
        None => (
            crate::RunxPaths::resolve(env, skill_directory)
                .workspace()
                .to_path_buf(),
            Path::new(requested),
        ),
    };
    let bound = base
        .canonicalize()
        .map_err(WorkspaceFileError::RootUnavailable)?;
    let named = bound.join(path);
    let root = named
        .canonicalize()
        .map_err(WorkspaceFileError::RootUnavailable)?;
    if package.is_some() {
        admit_non_secret(path)?;
        if let Ok(relative) = root.strip_prefix(&bound) {
            admit_non_secret(relative)?;
        }
    } else {
        admit_below(&bound, &named)?;
        admit_below(&bound, &root)?;
    }
    if !root.is_dir() {
        return Err(WorkspaceFileError::RootNotDirectory);
    }
    Ok((named, root, bound, package.is_some()))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        InputPaths, JsonObject, JsonValue, Reach, Rooted, WorkspaceFile, WorkspaceFileError,
        is_secret_path, read_workspace_text, resolve_read_root, resolve_scoped_root, rooted,
    };

    fn env(workspace: &Path) -> std::collections::BTreeMap<String, String> {
        std::collections::BTreeMap::from([(
            crate::paths::RUNX_CWD_ENV.to_owned(),
            workspace.to_string_lossy().into_owned(),
        )])
    }

    #[test]
    fn an_absolute_path_is_read_under_the_directory_it_names()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let elsewhere = tempfile::tempdir()?;
        std::fs::create_dir_all(workspace.path().join("src"))?;
        std::fs::write(workspace.path().join("src/a.rs"), "")?;
        let env = env(workspace.path());
        // The workspace by its absolute path, however it's written, is the
        // workspace, so a run whose reach is the workspace reads it, and a
        // result names it as its caller did.
        let named = workspace.path().to_string_lossy().into_owned();
        let name = workspace
            .path()
            .file_name()
            .ok_or("the workspace has a name")?;
        let around = workspace.path().join("..").join(name);
        for written in [named.clone(), around.to_string_lossy().into_owned()] {
            assert_eq!(
                rooted(&written),
                Rooted {
                    base: written.clone(),
                    below: ".".to_owned(),
                    prefix: Some(written.clone()),
                }
            );
        }
        // A file inside it is read under its named directory, which a
        // workspace reach admits, and is named as its caller named it.
        let inside = rooted(&workspace.path().join("src/a.rs").to_string_lossy());
        assert_eq!(inside.base, workspace.path().join("src").to_string_lossy());
        assert_eq!(inside.below, "a.rs");
        assert_eq!(inside.prefix.as_deref(), Some(inside.base.as_str()));
        resolve_scoped_root(
            &inside.base,
            &env,
            workspace.path(),
            Reach::Workspace,
            &InputPaths::default(),
        )?;
        // A file elsewhere is read under its own directory, which only a
        // reach of inputs with a matching run input admits.
        let outside = rooted(&elsewhere.path().join("b.txt").to_string_lossy());
        assert_eq!(outside.base, elsewhere.path().to_string_lossy());
        assert!(
            resolve_scoped_root(
                &outside.base,
                &env,
                workspace.path(),
                Reach::Workspace,
                &InputPaths::default()
            )
            .is_err()
        );
        assert!(matches!(
            resolve_scoped_root(
                &outside.base,
                &env,
                workspace.path(),
                Reach::Inputs,
                &InputPaths::default()
            ),
            Err(WorkspaceFileError::OutsideInputs(_))
        ));
        Ok(())
    }

    #[test]
    fn a_named_file_does_not_grant_its_directory_or_siblings()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        let file = outside.path().join("named.txt");
        let sibling = outside.path().join("sibling.txt");
        std::fs::write(&file, "fixture")?;
        std::fs::write(&sibling, "fixture")?;
        let inputs = serde_json::from_value(serde_json::json!({"files": [file]}))?;
        let scope = InputPaths::from_inputs(&inputs);
        let env = env(workspace.path());
        let admit = |path: &Path| {
            let rooted = rooted(&path.to_string_lossy());
            resolve_read_root(&rooted, &env, workspace.path(), Reach::Inputs, &scope)
        };
        assert_eq!(admit(&file)?.directory, outside.path().canonicalize()?);
        assert!(matches!(
            admit(&sibling),
            Err(WorkspaceFileError::OutsideInputs(_))
        ));
        assert!(matches!(
            admit(outside.path()),
            Err(WorkspaceFileError::OutsideInputs(_))
        ));
        let broadened = serde_json::from_value(serde_json::json!({"root": outside.path()}))?;
        assert!(scope.for_child(&broadened).is_empty());
        assert_eq!(scope.for_child(&inputs), scope);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn admission_keeps_the_canonical_input_root_when_an_alias_moves()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let external = tempfile::tempdir()?;
        let approved = external.path().join("approved");
        let other = external.path().join("other");
        let alias = external.path().join("alias");
        std::fs::create_dir(&approved)?;
        std::fs::create_dir(&other)?;
        std::os::unix::fs::symlink(&approved, &alias)?;
        let inputs = serde_json::from_value(serde_json::json!({"root": alias}))?;
        let scope = InputPaths::from_inputs(&inputs);
        std::fs::remove_file(&alias)?;
        std::os::unix::fs::symlink(&other, &alias)?;
        let env = env(workspace.path());
        let admit = |path: &Path| {
            resolve_scoped_root(
                &path.to_string_lossy(),
                &env,
                workspace.path(),
                Reach::Inputs,
                &scope,
            )
        };
        assert!(matches!(
            admit(&alias),
            Err(WorkspaceFileError::OutsideInputs(_))
        ));
        assert_eq!(admit(&approved)?, approved.canonicalize()?);
        Ok(())
    }

    #[test]
    fn secrets_and_runx_state_are_named_by_one_predicate() {
        for secret in [
            ".env",
            ".env.local",
            "app/.env.production",
            "keys/server.pem",
            "deploy.key",
            "cert.p12",
            "home/id_rsa",
            "home/id_ed25519.pub",
            ".npmrc",
            ".netrc",
            ".pgpass",
            ".runx/kernel-v2.sqlite",
            ".git/config",
            ".PRIV/Details.md",
            ".ssh/config",
            "/run/secrets/token",
            "/run/credentials/job/token",
            "vendor/lib/.git/HEAD",
        ] {
            assert!(is_secret_path(Path::new(secret)), "{secret} is a secret");
        }
        for ordinary in [
            ".env.example",
            ".env.sample",
            ".env.template",
            ".gitignore",
            ".github/workflows/ci.yml",
            "src/main.rs",
            "docs/keys.md",
        ] {
            assert!(
                !is_secret_path(Path::new(ordinary)),
                "{ordinary} is ordinary"
            );
        }
    }

    #[test]
    fn reach_workspace_keeps_roots_inside_the_workspace_and_off_protected_directories()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let elsewhere = tempfile::tempdir()?;
        std::fs::create_dir_all(workspace.path().join("packages/app"))?;
        std::fs::create_dir_all(workspace.path().join(".git"))?;
        let env = env(workspace.path());
        let within = Reach::Workspace;

        assert_eq!(
            resolve_scoped_root(
                "packages/app",
                &env,
                workspace.path(),
                within,
                &InputPaths::default()
            )?,
            workspace.path().join("packages/app").canonicalize()?
        );
        assert!(matches!(
            resolve_scoped_root(
                &elsewhere.path().to_string_lossy(),
                &env,
                workspace.path(),
                within,
                &InputPaths::default(),
            ),
            Err(WorkspaceFileError::OutsideWorkspace(_))
        ));
        assert!(matches!(
            resolve_scoped_root("..", &env, workspace.path(), within, &InputPaths::default()),
            Err(WorkspaceFileError::OutsideWorkspace(_))
        ));
        assert!(matches!(
            resolve_scoped_root(
                ".git",
                &env,
                workspace.path(),
                within,
                &InputPaths::default()
            ),
            Err(WorkspaceFileError::Secret(_))
        ));
        let paths = InputPaths::from_inputs(&JsonObject::from([(
            "repository".to_owned(),
            JsonValue::String(elsewhere.path().to_string_lossy().into_owned()),
        )]));
        assert_eq!(
            resolve_scoped_root(
                &elsewhere.path().to_string_lossy(),
                &env,
                workspace.path(),
                Reach::Inputs,
                &paths,
            )?,
            elsewhere.path().canonicalize()?
        );
        Ok(())
    }

    /// A package's own directory is admitted as a workspace's is: a root
    /// under it named by `$package` is no secret and no runx state, whatever
    /// the run's reach, and never outside the package.
    #[test]
    fn a_package_root_is_admitted_as_a_workspace_root_is() -> Result<(), Box<dyn std::error::Error>>
    {
        let workspace = tempfile::tempdir()?;
        let package = workspace.path().join("skills/demo");
        std::fs::create_dir_all(package.join(".git"))?;
        std::fs::create_dir_all(package.join("fixtures"))?;
        let env = env(workspace.path());
        assert_eq!(
            resolve_scoped_root(
                "$package/fixtures",
                &env,
                &package,
                Reach::Inputs,
                &InputPaths::default()
            )?,
            package.join("fixtures").canonicalize()?
        );
        assert!(matches!(
            resolve_scoped_root(
                "$package/.git",
                &env,
                &package,
                Reach::Inputs,
                &InputPaths::default()
            ),
            Err(WorkspaceFileError::Secret(_))
        ));
        assert!(matches!(
            resolve_scoped_root(
                "$package/..",
                &env,
                &package,
                Reach::Inputs,
                &InputPaths::default()
            ),
            Err(WorkspaceFileError::OutsidePackage(_))
        ));
        Ok(())
    }

    #[test]
    fn reach_workspace_refuses_a_secret_by_name_and_through_a_symlink()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join(".env"), "TOKEN=1")?;
        std::fs::write(root.path().join("notes.md"), "notes")?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.path().join(".env"), root.path().join("config.txt"))?;
        let within = Reach::Workspace;

        assert!(matches!(
            WorkspaceFile::resolve(root.path(), Path::new(".env"), within),
            Err(WorkspaceFileError::Secret(_))
        ));
        #[cfg(unix)]
        assert!(matches!(
            WorkspaceFile::resolve(root.path(), Path::new("config.txt"), within),
            Err(WorkspaceFileError::Secret(_))
        ));
        assert!(WorkspaceFile::resolve(root.path(), Path::new("notes.md"), within).is_ok());
        assert!(WorkspaceFile::resolve(root.path(), Path::new(".env"), Reach::Inputs).is_err());
        Ok(())
    }

    #[test]
    fn reads_only_bounded_contained_utf8_files() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        std::fs::create_dir(root.path().join("inputs"))?;
        std::fs::write(root.path().join("inputs/value.json"), "{\"ok\":true}")?;

        assert_eq!(
            read_workspace_text(root.path(), std::path::Path::new("inputs/value.json"), 64)?,
            "{\"ok\":true}"
        );
        assert!(
            read_workspace_text(root.path(), std::path::Path::new("../value.json"), 64).is_err()
        );
        assert!(
            read_workspace_text(root.path(), &root.path().join("inputs/value.json"), 64).is_err()
        );
        assert!(
            read_workspace_text(root.path(), std::path::Path::new("inputs/value.json"), 4).is_err()
        );
        Ok(())
    }

    /// A workspace under runx's own state, as each `runx test` case's is,
    /// is still the run's own to read, and what it protects stays protected.
    #[test]
    fn a_workspace_under_runx_state_is_judged_below_itself()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let workspace = home.path().join(".runx/test/run-1/workspace");
        std::fs::create_dir_all(workspace.join("skill"))?;
        std::fs::create_dir_all(workspace.join(".runx"))?;
        std::fs::write(workspace.join("skill/SKILL.md"), "# skill")?;
        let env = std::collections::BTreeMap::from([(
            "RUNX_CWD".to_owned(),
            workspace.display().to_string(),
        )]);
        let inputs = InputPaths::default();
        assert!(resolve_scoped_root(".", &env, &workspace, Reach::Workspace, &inputs).is_ok());
        assert!(resolve_scoped_root("skill", &env, &workspace, Reach::Workspace, &inputs).is_ok());
        assert!(resolve_scoped_root(".runx", &env, &workspace, Reach::Workspace, &inputs).is_err());
        assert_eq!(
            read_workspace_text(&workspace, Path::new("skill/SKILL.md"), 64)?,
            "# skill"
        );
        Ok(())
    }
}
