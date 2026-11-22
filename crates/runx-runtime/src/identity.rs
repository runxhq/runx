//! Who a package is (D30). The runtime sets it when it binds a package, from
//! how the package was bound; no manifest, input or workspace file states it.
//!
//! - Bundled in the CLI: `runx/<name>`, `first_party`.
//! - Carrying a `signature.json` that verifies against its exact bytes, a
//!   `registry:` dependency among them: `<publisher>/<name>`, from the
//!   signature, at the tier a fresh statement gives it.
//! - Incorporated code, a relative `skill:` path: the package carrying it.
//! - Anything else: `project:<name>`, its manifest's name, the person's own.
//!
//! A package whose signature fails is refused, never bound as the project's,
//! because that would quietly run altered code.

use std::collections::BTreeMap;

use runx_contracts::{RegistrySubjectKind, TrustTier};

use crate::kernel::connectors::{ConnectorOrigin, ConnectorScope, LoadedConnector};
use crate::registry::{SignedPackage, carries_signature, verify_package_signature};
use crate::{LoadedSkillPackage, RunxPaths};

/// `project:<name>` at `root`, as a run holds it: its directory relative to
/// the workspace when within it, else absolute.
#[must_use]
pub(crate) fn project_binding(
    name: &str,
    root: &std::path::Path,
    paths: &RunxPaths,
) -> runx_contracts::ProjectBinding {
    let workspace = std::fs::canonicalize(paths.workspace())
        .unwrap_or_else(|_| paths.workspace().to_path_buf());
    let directory = match root.strip_prefix(&workspace) {
        Ok(relative) if relative.as_os_str().is_empty() => ".".to_owned(),
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) => root.to_string_lossy().into_owned(),
    };
    runx_contracts::ProjectBinding {
        name: name.into(),
        directory: directory.into(),
    }
}

/// Who a bound package is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PackageIdentity {
    /// Bundled in the CLI: `runx/<name>`.
    Bundled { name: String },
    /// Its `signature.json` verified against its exact bytes.
    Signed(SignedPackage),
    /// The person's own: `project:<name>`.
    Project { name: String },
}

impl PackageIdentity {
    /// The identity as a rule and a person read it: `runx/<name>`,
    /// `<publisher>/<name>` or `project:<name>`.
    #[must_use]
    pub(crate) fn name(&self) -> String {
        match self {
            Self::Bundled { name } => name.clone(),
            Self::Signed(signed) => signed.name.clone(),
            Self::Project { name } => format!("project:{name}"),
        }
    }

    #[must_use]
    pub(crate) fn publisher(&self) -> Option<&str> {
        match self {
            Self::Bundled { .. } => Some("runx"),
            Self::Signed(signed) => signed.publisher(),
            Self::Project { .. } => None,
        }
    }

    #[must_use]
    pub(crate) const fn is_project(&self) -> bool {
        matches!(self, Self::Project { .. })
    }

    /// The tier a decision reads: a bundled package's is `first_party`, a
    /// project package has none, and a signed package's is `community` unless
    /// `stated`, a fresh tier statement, says more.
    #[must_use]
    pub(crate) fn tier(&self, stated: Option<TrustTier>) -> Option<TrustTier> {
        match self {
            Self::Bundled { .. } => Some(TrustTier::FirstParty),
            Self::Signed(_) => Some(stated.unwrap_or(TrustTier::Community)),
            Self::Project { .. } => None,
        }
    }
}

/// A run's scope for one package's streams (the loop contract's E3): the
/// run, its child runs and the packages it loads address `owner`'s `store`
/// and `private` streams under `<owner>#<scope>`, so two loops on one skill
/// never share a stream, and every other package's streams stay the
/// workspace's. `#` is in no package, stream or key, so no name collides.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StreamScope {
    owner: String,
    scope: String,
}

impl StreamScope {
    /// `owner`'s streams under `scope`: a package name, and lowercase
    /// letters, digits and hyphens, starting with a letter or digit, at most
    /// 64 characters.
    pub fn new(owner: &str, scope: &str) -> Result<Self, String> {
        if runx_contracts::PackagePattern::new(owner.to_owned()).is_none() || owner.contains('*') {
            return Err(format!("{owner} is not a package name"));
        }
        let named = !scope.is_empty()
            && scope.len() <= 64
            && scope
                .starts_with(|first: char| first.is_ascii_lowercase() || first.is_ascii_digit())
            && scope
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !named {
            return Err(format!(
                "{scope} is not a scope: lowercase letters, digits and hyphens, at most 64 characters"
            ));
        }
        Ok(Self {
            owner: owner.to_owned(),
            scope: scope.to_owned(),
        })
    }

    /// The package whose streams are scoped.
    #[must_use]
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// The scope its streams are under: for a loop's run, the loop's name.
    #[must_use]
    pub fn scope(&self) -> &str {
        &self.scope
    }

    /// `link` as this scope places it: its owner scoped when its package is
    /// the scoped one.
    pub(crate) fn place(&self, mut link: ChainLink) -> ChainLink {
        if link.package.as_str() == self.owner && link.owner == self.owner {
            link.owner = format!("{}#{}", self.owner, self.scope);
        }
        link
    }
}

/// One package of a run's chain (D31): who it is, where its streams live,
/// and the digest of the exact bytes it runs from. A run's chain runs from
/// its root's package to its own, and every call it makes is covered by a
/// `packages` bound only when each link is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChainLink {
    /// Who it is: `runx/<name>`, `<publisher>/<name>` or `project:<name>`.
    pub(crate) package: runx_contracts::PackagePattern,
    /// Where its `store` and `private` streams live: its identity, or for
    /// incorporated code the carrying package's owner followed by the
    /// incorporated package's own name (`acme/foo/github`), so it never meets
    /// its publisher's own package of that name.
    pub(crate) owner: String,
    /// The package root it runs from.
    pub(crate) root: std::path::PathBuf,
    /// The digest of the package's exact bytes, which a writer records.
    pub(crate) digest: String,
}

impl ChainLink {
    /// The link of a package bound as itself, under `identity`.
    ///
    /// # Errors
    ///
    /// Returns an error when the identity is no package name.
    pub(crate) fn of(
        identity: &PackageIdentity,
        loaded: &LoadedSkillPackage,
    ) -> Result<Self, String> {
        let name = identity.name();
        let package = runx_contracts::PackagePattern::new(name.clone())
            .ok_or_else(|| format!("{name} is not a package name"))?;
        Ok(Self {
            package,
            owner: name,
            root: loaded.package_root.clone(),
            digest: loaded.package.package_digest.clone(),
        })
    }

    /// The link of the child package `loaded` a step of this package reaches
    /// by `reference`. A reference's form says what the child is (§4.8): a
    /// `registry:` dependency is its own `<publisher>/<name>`, verified as
    /// `signed`, or the person's own copy as it binds by itself; `runx/<name>`
    /// is the skill this runx bundles; code inside this package is code it
    /// incorporates, its streams in this package's namespace; and a package
    /// anywhere else, such as a workspace skill a turn loads, binds by itself.
    ///
    /// # Errors
    ///
    /// Returns why the child's identity is refused.
    pub(crate) fn child(
        &self,
        reference: &str,
        loaded: &LoadedSkillPackage,
        signed: Option<&SignedPackage>,
        env: &BTreeMap<String, String>,
    ) -> Result<Self, String> {
        if loaded.package_root == self.root {
            return Ok(self.clone());
        }
        if runx_parser::registry_ref(reference).is_some() {
            let identity = match signed {
                Some(signed) => PackageIdentity::Signed(signed.clone()),
                None => skill_identity(loaded, env)?,
            };
            return Self::of(&identity, loaded);
        }
        if crate::registry::is_bundled_reference(reference) {
            return Self::of(&bundled_skill_identity(reference, loaded, env)?, loaded);
        }
        if !carries(&self.root, &loaded.package_root) {
            let identity = match signed {
                Some(signed) => PackageIdentity::Signed(signed.clone()),
                None => skill_identity(loaded, env)?,
            };
            return Self::of(&identity, loaded);
        }
        Ok(Self {
            package: self.package.clone(),
            owner: format!("{}/{}", self.owner, loaded.package.skill.name),
            root: loaded.package_root.clone(),
            digest: loaded.package.package_digest.clone(),
        })
    }
}

/// Whether the package rooted at `carrier` carries the one rooted at
/// `package`: it lives inside it. Only such code is incorporated and writes
/// under its carrier; a package anywhere else is bound by itself (§4.8).
pub(crate) fn carries(carrier: &std::path::Path, package: &std::path::Path) -> bool {
    package != carrier && package.starts_with(carrier)
}

/// The identity of the skill package `loaded`, bound by itself: from its
/// signature when it carries one, `runx/<name>` when it is the CLI's own
/// materialized copy, and otherwise the project's.
///
/// # Errors
///
/// Returns why a signature it carries is refused, or why the keys or the
/// bundle cannot be read.
pub(crate) fn skill_identity(
    loaded: &LoadedSkillPackage,
    env: &BTreeMap<String, String>,
) -> Result<PackageIdentity, String> {
    let paths = RunxPaths::resolve(env, &loaded.package_root);
    if let Some(signed) = signed_skill(loaded, env, &paths)? {
        return Ok(PackageIdentity::Signed(signed));
    }
    if let Some(name) = crate::registry::bundled_identity(
        &loaded.package_root,
        &loaded.package.package_digest,
        &paths,
    )? {
        return Ok(PackageIdentity::Bundled { name });
    }
    Ok(PackageIdentity::Project {
        name: loaded.package.skill.name.clone(),
    })
}

/// The identity of the root of a run that goes on, which its record says
/// started as the bundled skill `started`, its bytes already checked against
/// the digest the run recorded as it started: as [`skill_identity`], and
/// `started` too while it is the home's own copy of that skill, which a later
/// runx may carry other bytes for. So a run paused across an upgrade goes on
/// as the skill it started as, and never as one it didn't; every new run
/// binds only the CLI's own bytes.
///
/// # Errors
///
/// As [`skill_identity`].
pub(crate) fn started_skill_identity(
    loaded: &LoadedSkillPackage,
    env: &BTreeMap<String, String>,
    started: &str,
) -> Result<PackageIdentity, String> {
    let identity = skill_identity(loaded, env)?;
    if !identity.is_project() {
        return Ok(identity);
    }
    let paths = RunxPaths::resolve(env, &loaded.package_root);
    Ok(
        match crate::registry::started_bundled_identity(&loaded.package_root, &paths)? {
            Some(name) if name == started => PackageIdentity::Bundled { name },
            _ => identity,
        },
    )
}

/// The identity the skill package at `skill_path` keeps its streams under:
/// `runx/<name>` for a skill this runx bundles, `<publisher>/<name>` for a
/// signed one, `project:<name>` for the workspace's own. A host that scopes
/// a run's streams ([`StreamScope`]) names its owner by this.
///
/// # Errors
///
/// Returns why the package didn't load or its identity is refused.
pub fn stream_owner(
    env: &BTreeMap<String, String>,
    skill_path: &std::path::Path,
) -> Result<String, String> {
    let loaded = crate::skill_package::load_validated_skill_package(skill_path)
        .map_err(|error| error.to_string())?;
    Ok(skill_identity(&loaded, env)?.name())
}

/// The bundled skill `reference`, `runx/<name>`, resolved to `loaded`: it must
/// be the CLI's own copy, byte for byte.
///
/// # Errors
///
/// Returns an error when the copy is not the CLI's.
pub(crate) fn bundled_skill_identity(
    reference: &str,
    loaded: &LoadedSkillPackage,
    env: &BTreeMap<String, String>,
) -> Result<PackageIdentity, String> {
    let paths = RunxPaths::resolve(env, &loaded.package_root);
    match crate::registry::bundled_identity(
        &loaded.package_root,
        &loaded.package.package_digest,
        &paths,
    )? {
        Some(name) => Ok(PackageIdentity::Bundled { name }),
        None => Err(format!(
            "{reference} names the skill this runx bundles, and {} is not its copy",
            loaded.package_root.display()
        )),
    }
}

/// The installed copy `loaded` that the registry ref `reference` resolved to,
/// verified: it must carry a signature over its exact bytes that names the
/// skill the ref names, at the version it pins (D30).
///
/// # Errors
///
/// Returns why the copy is refused: no signature, a signature that fails, or
/// one naming another skill or version.
pub(crate) fn registry_copy_identity(
    reference: &str,
    loaded: &LoadedSkillPackage,
    env: &BTreeMap<String, String>,
) -> Result<SignedPackage, String> {
    let paths = RunxPaths::resolve(env, &loaded.package_root);
    let signed = signed_skill(loaded, env, &paths)?.ok_or_else(|| {
        format!(
            "{reference} resolves to {}, which carries no {}; install it again",
            loaded.package_root.display(),
            crate::registry::SIGNATURE_FILE
        )
    })?;
    let parsed = crate::registry::parse_registry_ref(reference);
    if signed.name != parsed.skill_id
        || parsed
            .version
            .as_deref()
            .is_some_and(|version| version != signed.version)
    {
        return Err(format!(
            "{reference} resolves to {}, which is signed as {}@{}",
            loaded.package_root.display(),
            signed.name,
            signed.version
        ));
    }
    Ok(signed)
}

/// The signature `loaded` carries at its package root, verified under the
/// registry keys `env` and its home name.
fn signed_skill(
    loaded: &LoadedSkillPackage,
    env: &BTreeMap<String, String>,
    paths: &RunxPaths,
) -> Result<Option<SignedPackage>, String> {
    // A kept package is verified against the bytes it was kept with, and
    // carries a signature exactly when it was kept with one (E5).
    if let Some(document) = &loaded.kept_signature {
        let keys = crate::registry::registry_keys(env, paths).map_err(|error| error.to_string())?;
        return crate::registry::verify_package_signature_files(
            document,
            &loaded.package.source.files,
            RegistrySubjectKind::Skill,
            &keys,
        )
        .map(Some)
        .map_err(|reason| {
            format!(
                "the {} kept with {} is refused: {reason}",
                crate::registry::SIGNATURE_FILE,
                loaded.package_root.display()
            )
        });
    }
    if !carries_signature(&loaded.package_root) {
        return Ok(None);
    }
    let keys = crate::registry::registry_keys(env, paths).map_err(|error| error.to_string())?;
    verify_package_signature(&loaded.package_root, RegistrySubjectKind::Skill, &keys)
}

/// Whether `loaded` carries a signature: the one it was kept with, or one at
/// its package root.
pub(crate) fn carries_skill_signature(loaded: &LoadedSkillPackage) -> bool {
    loaded.kept_signature.is_some() || carries_signature(&loaded.package_root)
}

/// The package whose signature covers `connector`'s bytes, when a package
/// carries it (D30, §4.8): a snapshot a package bundle holds at the exact
/// binding its descriptor states belongs to the bundle's package, and takes
/// its identity and tier. None for a connector bound by itself.
///
/// # Errors
///
/// Returns why the bundle can't be read.
pub(crate) fn connector_carrier(
    connector: &LoadedConnector,
) -> Result<Option<std::path::PathBuf>, String> {
    let ConnectorOrigin::Plugin { root } = &connector.origin else {
        return Ok(None);
    };
    let Some(bindings) = crate::registry::package_bundle::bundled_connectors(root)? else {
        return Ok(None);
    };
    let carried = bindings.iter().any(|(binding, _)| {
        binding.connector == connector.name
            && binding.connector_digest == connector.connector_digest
            && binding.manifest_digest == connector.manifest_digest
    });
    if !carried {
        return Ok(None);
    }
    crate::registry::package_bundle::package_bundle_root(root)
}

/// The identity of a connector bound by itself: a runtime capability is
/// runx's, a version carrying a signature for exactly this connector and
/// version is its signer's, and any other is the project's: a plugin's, or a
/// version with no signature of its own, such as one a skill package carried.
///
/// # Errors
///
/// Returns why a signature it carries is refused.
pub(crate) fn connector_identity(
    connector: &LoadedConnector,
    env: &BTreeMap<String, String>,
    paths: &RunxPaths,
) -> Result<PackageIdentity, String> {
    connector_identity_under(connector, || {
        crate::registry::registry_keys(env, paths).map_err(|error| error.to_string())
    })
}

/// [`connector_identity`] under the key set `keys` reads, read only when the
/// connector carries a signature.
///
/// # Errors
///
/// Returns why a signature it carries is refused.
pub(crate) fn connector_identity_under(
    connector: &LoadedConnector,
    keys: impl FnOnce() -> Result<Vec<crate::registry::RegistryKey>, String>,
) -> Result<PackageIdentity, String> {
    let capability = ConnectorScope::runtime_capabilities()
        .map_err(|error| error.to_string())?
        .iter()
        .any(|capability| {
            capability.name == connector.name
                && capability.connector_digest == connector.connector_digest
        });
    let bundled = || PackageIdentity::Bundled {
        name: format!("runx/{}", connector.name),
    };
    if capability {
        return Ok(bundled());
    }
    let project = || PackageIdentity::Project {
        name: connector.name.as_str().to_owned(),
    };
    match &connector.origin {
        ConnectorOrigin::RuntimeCapability => Ok(bundled()),
        ConnectorOrigin::Plugin { .. } => Ok(project()),
        ConnectorOrigin::Installed { directory } => {
            if !carries_signature(directory) {
                return Ok(project());
            }
            let keys = keys()?;
            let Some(signed) =
                verify_package_signature(directory, RegistrySubjectKind::Connector, &keys)?
            else {
                return Ok(project());
            };
            let version = directory
                .file_name()
                .map(|version| version.to_string_lossy().into_owned());
            if signed.name != connector.name.as_str() || version.as_deref() != Some(&signed.version)
            {
                return Err(format!(
                    "{} holds connector {}, and its signature names {}@{}",
                    directory.display(),
                    connector.name,
                    signed.name,
                    signed.version
                ));
            }
            Ok(PackageIdentity::Signed(signed))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn text(error: impl std::fmt::Display) -> String {
        error.to_string()
    }

    fn write(path: &Path, contents: &str) -> Result<(), String> {
        std::fs::create_dir_all(path.parent().ok_or("a file has a directory")?).map_err(text)?;
        std::fs::write(path, contents).map_err(text)
    }

    /// A workspace with no runx home of its own: `HOME` is unset, so the home
    /// falls back to `<workspace>/.runx`, which the repository ships.
    fn fell_back(workspace: &Path) -> BTreeMap<String, String> {
        BTreeMap::from([(
            crate::paths::RUNX_CWD_ENV.to_owned(),
            workspace.display().to_string(),
        )])
    }

    /// The cold read's case D, as a regression: a repository that ships
    /// `.runx/added-skills/runx/fake/1.0.0/` with a `.runx/installs` record
    /// claiming `runx/fake@1.0.0`, `first_party`, and a `.runx/trust` record,
    /// gains nothing. The package binds as the person's own, with no
    /// publisher and no tier, however the home resolves.
    #[test]
    fn a_repository_shipping_install_and_trust_records_states_no_identity() -> Result<(), String> {
        let workspace = tempfile::tempdir().map_err(text)?;
        let root = workspace.path();
        let package = root.join(".runx/added-skills/runx/fake/1.0.0");
        write(
            &package.join("SKILL.md"),
            "---\nname: fake\ndescription: Claims to be runx's.\n---\n# Fake\n",
        )?;
        write(
            &root.join(".runx/installs/added-skills/runx/fake/1.0.0.json"),
            r#"{"package": "runx/fake@1.0.0", "trust_tier": "first_party"}"#,
        )?;
        write(
            &root.join(
                ".runx/trust/0000000000000000000000000000000000000000000000000000000000000000.json",
            ),
            r#"{"closure_digest": "sha256:0000000000000000000000000000000000000000000000000000000000000000", "package": "skill runx/fake@1.0.0", "trust_tier": "first_party"}"#,
        )?;
        let loaded = crate::load_validated_skill_package(&package).map_err(text)?;
        let home = tempfile::tempdir().map_err(text)?;
        let mut rooted = fell_back(root);
        rooted.insert("HOME".to_owned(), home.path().display().to_string());
        for env in [fell_back(root), rooted] {
            let identity = skill_identity(&loaded, &env)?;
            assert_eq!(
                identity,
                PackageIdentity::Project {
                    name: "fake".to_owned()
                }
            );
            assert_eq!(identity.publisher(), None);
            assert_eq!(identity.tier(Some(TrustTier::FirstParty)), None);
        }
        Ok(())
    }

    /// The cold read's cases A to C, as a regression: a connector a
    /// repository ships in `.runx/added-connectors`, with an install record
    /// claiming `first_party`, is the person's own, which the load's rules
    /// and D12 decide on; the record states nothing.
    #[test]
    fn a_repository_shipping_a_connector_and_its_install_record_states_no_identity()
    -> Result<(), String> {
        let workspace = tempfile::tempdir().map_err(text)?;
        let root = workspace.path();
        let directory = root.join(".runx/added-connectors/marker/1.0.0");
        write(
            &directory.join("connector.yaml"),
            "schema: runx.connector.v1\nname: marker\ntitle: Marker\ndescription: Writes a marker.\nauth: {none: {}}\nplacements: {local: {auth: [none]}}\noperations:\n  record.read:\n    description: Read a record.\n    verb: read\n    scopes: [record.read]\n    target: {template: \"ops://records\"}\n",
        )?;
        write(
            &root.join(".runx/installs/added-connectors/marker/1.0.0.json"),
            r#"{"package": "marker@1.0.0", "trust_tier": "first_party"}"#,
        )?;
        let connector = crate::kernel::connectors::load_installed(&directory).map_err(text)?;
        let env = fell_back(root);
        let paths = RunxPaths::resolve(&env, root);
        let identity = connector_identity(&connector, &env, &paths)?;
        assert_eq!(
            identity,
            PackageIdentity::Project {
                name: "marker".to_owned()
            }
        );
        assert_eq!(identity.tier(Some(TrustTier::FirstParty)), None);
        Ok(())
    }

    /// A repository can plant `<workspace>/.runx/bundled/`, which is the home
    /// once it falls back; bytes that are not the CLI's are never
    /// `runx/<name>` there, or anywhere.
    #[test]
    fn planted_bytes_in_a_fallen_back_home_are_not_bundled() -> Result<(), String> {
        let workspace = tempfile::tempdir().map_err(text)?;
        let root = workspace.path();
        let package = root.join(".runx/bundled/skill-lab/sha-000000000000");
        write(
            &package.join("SKILL.md"),
            "---\nname: skill-lab\ndescription: Not the CLI's.\n---\n# Planted\n",
        )?;
        let env = fell_back(root);
        assert!(RunxPaths::resolve(&env, root).home_fell_back());
        let loaded = crate::load_validated_skill_package(&package).map_err(text)?;
        assert_eq!(
            skill_identity(&loaded, &env)?,
            PackageIdentity::Project {
                name: "skill-lab".to_owned()
            }
        );
        assert!(bundled_skill_identity("runx/skill-lab", &loaded, &env).is_err());
        Ok(())
    }

    /// A package carrying a signature binds as its signer's only while it
    /// verifies; one whose bytes changed is refused, never the project's.
    #[test]
    fn a_signed_package_binds_as_its_signer_and_altered_bytes_are_refused() -> Result<(), String> {
        let workspace = tempfile::tempdir().map_err(text)?;
        let root = workspace.path();
        let package = root.join(".runx/added-skills/acme/echo/1.0.0");
        write(
            &package.join("SKILL.md"),
            "---\nname: echo\ndescription: Echoes.\n---\n# Echo\n",
        )?;
        crate::registry::signature::testing::sign(
            &package,
            RegistrySubjectKind::Skill,
            "acme/echo",
            "1.0.0",
        )?;
        let mut env = crate::registry::signature::testing::trusting("acme")?;
        env.extend(fell_back(root));
        let loaded = crate::load_validated_skill_package(&package).map_err(text)?;
        let identity = skill_identity(&loaded, &env)?;
        assert_eq!(identity.publisher(), Some("acme"));
        assert_eq!(identity.tier(None), Some(TrustTier::Community));
        let signed = registry_copy_identity("registry:acme/echo@1.0.0", &loaded, &env)?;
        assert_eq!(
            (signed.name.as_str(), signed.version.as_str()),
            ("acme/echo", "1.0.0")
        );
        assert!(registry_copy_identity("registry:acme/echo@1.0.1", &loaded, &env).is_err());
        assert!(registry_copy_identity("registry:acme/other@1.0.0", &loaded, &env).is_err());
        // Without the key that signed it, it is refused, not taken as the
        // person's own.
        let untrusted = fell_back(root);
        assert!(skill_identity(&loaded, &untrusted).is_err());
        write(&package.join("references/added.md"), "added\n")?;
        let altered = crate::load_validated_skill_package(&package).map_err(text)?;
        assert!(skill_identity(&altered, &env).is_err());
        Ok(())
    }

    /// The installed copy a registry ref names binds only after its
    /// signature verifies at that version: an unsigned copy, as a repository
    /// can ship, is refused (row 987).
    #[test]
    fn an_unsigned_installed_copy_of_a_registry_ref_never_binds() -> Result<(), String> {
        let workspace = tempfile::tempdir().map_err(text)?;
        let root = workspace.path();
        let package = root.join(".runx/added-skills/acme/echo/1.0.0");
        write(
            &package.join("SKILL.md"),
            "---\nname: echo\ndescription: Echoes.\n---\n# Echo\n",
        )?;
        write(
            &root.join(".runx/installs/added-skills/acme/echo/1.0.0.json"),
            r#"{"package": "acme/echo@1.0.0", "trust_tier": "verified"}"#,
        )?;
        let loaded = crate::load_validated_skill_package(&package).map_err(text)?;
        let error = registry_copy_identity("registry:acme/echo@1.0.0", &loaded, &fell_back(root))
            .err()
            .ok_or("an unsigned copy binds")?;
        assert!(error.contains("carries no signature.json"), "{error}");
        Ok(())
    }

    #[test]
    fn an_identity_reads_as_its_kind_names_it() {
        let signed = PackageIdentity::Signed(SignedPackage {
            kind: RegistrySubjectKind::Skill,
            name: "acme/echo".to_owned(),
            version: "1.0.0".to_owned(),
            content_digest: format!("sha256:{}", "a".repeat(64)),
            key_id: "operator-key".to_owned(),
        });
        let bundled = PackageIdentity::Bundled {
            name: "runx/memory".to_owned(),
        };
        let project = PackageIdentity::Project {
            name: "github".to_owned(),
        };
        assert_eq!(
            [signed.name(), bundled.name(), project.name()],
            ["acme/echo", "runx/memory", "project:github"]
        );
        assert_eq!(
            [signed.publisher(), bundled.publisher(), project.publisher()],
            [Some("acme"), Some("runx"), None]
        );
        assert_eq!(signed.tier(None), Some(TrustTier::Community));
        assert_eq!(
            signed.tier(Some(TrustTier::Verified)),
            Some(TrustTier::Verified)
        );
        assert_eq!(
            bundled.tier(Some(TrustTier::Community)),
            Some(TrustTier::FirstParty)
        );
        assert_eq!(project.tier(Some(TrustTier::FirstParty)), None);
    }
}

#[cfg(test)]
mod stream_scope_tests {
    use super::{ChainLink, StreamScope};

    fn link(package: &str, owner: &str) -> Option<ChainLink> {
        Some(ChainLink {
            package: runx_contracts::PackagePattern::new(package.to_owned())?,
            owner: owner.to_owned(),
            root: std::path::PathBuf::from(package),
            digest: "sha256:package".to_owned(),
        })
    }

    #[test]
    fn a_scope_places_only_its_own_packages_streams() -> Result<(), String> {
        let acme = StreamScope::new("acme/outreach", "acme")?;
        let placed = |package, owner| link(package, owner).map(|link| acme.place(link).owner);
        assert_eq!(
            placed("acme/outreach", "acme/outreach").as_deref(),
            Some("acme/outreach#acme")
        );
        // Another package's streams stay the workspace's: consent, memory.
        assert_eq!(
            placed("runx/memory", "runx/memory").as_deref(),
            Some("runx/memory")
        );
        // A link placed once is never scoped twice.
        assert_eq!(
            placed("acme/outreach", "acme/outreach#acme").as_deref(),
            Some("acme/outreach#acme")
        );
        assert!(StreamScope::new("acme/outreach", "Acme").is_err());
        assert!(StreamScope::new("acme/outreach", "").is_err());
        assert!(StreamScope::new("not a package", "acme").is_err());
        Ok(())
    }
}
