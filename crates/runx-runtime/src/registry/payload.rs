use runx_contracts::schema::NonEmptyString;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::connector_install::RegistryConnectorVersion;
use super::http::RegistryClientError;
use super::types::{
    AcquiredRegistrySkill, RegistryConnectorDetail, RegistryConnectorSearchResult,
    RegistrySearchResult, RegistrySkillDetail, RegistrySkillVersion,
};

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum SuccessStatus {
    Success,
}

#[derive(Deserialize)]
struct SearchEnvelope {
    #[serde(rename = "status")]
    _status: SuccessStatus,
    skills: Vec<RegistrySearchResult>,
}

#[derive(Deserialize)]
struct CatalogEnvelope {
    #[serde(rename = "status")]
    _status: SuccessStatus,
    skills: Vec<CatalogSkill>,
    next_cursor: Option<String>,
}

/// One page of the registry's catalog, as a person browses it, and the
/// cursor of the next when there is one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogPage {
    pub skills: Vec<CatalogSkill>,
    pub next_cursor: Option<String>,
}

/// A skill as the catalog's card shows it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CatalogSkill {
    pub skill_id: NonEmptyString,
    pub name: NonEmptyString,
    pub title: Option<String>,
    /// The card's one line, when the skill declares one.
    pub summary: Option<String>,
    pub description: Option<String>,
    pub publisher: CatalogPublisher,
    pub trust_tier: runx_contracts::TrustTier,
    pub maturity_tier: Option<runx_contracts::maturity::MaturityTier>,
    pub version: NonEmptyString,
    pub mark: Option<CatalogMark>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CatalogPublisher {
    pub slug: NonEmptyString,
    pub display_name: NonEmptyString,
    pub verified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CatalogMark {
    pub url: String,
}

#[derive(Deserialize)]
struct ReadEnvelope {
    #[serde(rename = "status")]
    _status: SuccessStatus,
    skill: RegistrySkillDetail,
}

#[derive(Deserialize)]
struct AcquireEnvelope {
    #[serde(rename = "status")]
    _status: SuccessStatus,
    install_count: u64,
    acquisition: AcquiredRegistrySkill,
}

#[derive(Deserialize)]
struct RecordEnvelope {
    #[serde(rename = "status")]
    _status: SuccessStatus,
    record: RegistrySkillVersion,
}

#[derive(Deserialize)]
struct ConnectorEnvelope {
    #[serde(rename = "status")]
    _status: SuccessStatus,
    connector: RegistryConnectorDetail,
}

#[derive(Deserialize)]
struct ConnectorSearchEnvelope {
    #[serde(rename = "status")]
    _status: SuccessStatus,
    connectors: Vec<RegistryConnectorSearchResult>,
}

#[derive(Deserialize)]
struct ConnectorPackageEnvelope {
    #[serde(rename = "status")]
    _status: SuccessStatus,
    package: RegistryConnectorVersion,
}

#[derive(Deserialize)]
struct VersionsEnvelope {
    #[serde(rename = "status")]
    _status: SuccessStatus,
    versions: Vec<ListedVersion>,
    has_more: bool,
    next_cursor: Option<String>,
}

#[derive(Deserialize)]
struct ListedVersion {
    version: String,
}

/// One page of the versions a registry publishes under a name, newest first,
/// and the cursor of the next when there is one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VersionPage {
    pub versions: Vec<String>,
    pub next_cursor: Option<String>,
}

/// Only whether a served package was withdrawn, read before its contract.
#[derive(Deserialize)]
struct WithdrawnProbe {
    package: WithdrawnPackage,
}

#[derive(Deserialize)]
struct WithdrawnPackage {
    connector: String,
    version: String,
    withdrawn_at: Option<String>,
}

pub(crate) fn parse_search(
    route: &str,
    body: &str,
) -> Result<Vec<RegistrySearchResult>, RegistryClientError> {
    decode::<SearchEnvelope>(route, body).map(|envelope| envelope.skills)
}

pub(crate) fn parse_catalog(route: &str, body: &str) -> Result<CatalogPage, RegistryClientError> {
    decode::<CatalogEnvelope>(route, body).map(|envelope| CatalogPage {
        skills: envelope.skills,
        next_cursor: envelope.next_cursor,
    })
}

pub(crate) fn parse_read(
    route: &str,
    body: &str,
) -> Result<RegistrySkillDetail, RegistryClientError> {
    decode::<ReadEnvelope>(route, body).map(|envelope| envelope.skill)
}

pub(crate) fn parse_acquire(
    route: &str,
    body: &str,
) -> Result<AcquiredRegistrySkill, RegistryClientError> {
    decode::<AcquireEnvelope>(route, body).map(|envelope| AcquiredRegistrySkill {
        install_count: envelope.install_count,
        ..envelope.acquisition
    })
}

pub(crate) fn parse_record(
    route: &str,
    body: &str,
) -> Result<RegistrySkillVersion, RegistryClientError> {
    decode::<RecordEnvelope>(route, body).map(|envelope| envelope.record)
}

pub(crate) fn parse_connector(
    route: &str,
    body: &str,
) -> Result<RegistryConnectorDetail, RegistryClientError> {
    decode::<ConnectorEnvelope>(route, body).map(|envelope| envelope.connector)
}

pub(crate) fn parse_connector_search(
    route: &str,
    body: &str,
) -> Result<Vec<RegistryConnectorSearchResult>, RegistryClientError> {
    decode::<ConnectorSearchEnvelope>(route, body).map(|envelope| envelope.connectors)
}

pub(crate) fn parse_versions(route: &str, body: &str) -> Result<VersionPage, RegistryClientError> {
    let envelope = decode::<VersionsEnvelope>(route, body)?;
    if envelope.has_more != envelope.next_cursor.is_some() {
        return Err(RegistryClientError::Contract {
            route: route.to_owned(),
            field_path: "$.next_cursor".to_owned(),
            message: "a page has a next cursor exactly when it has more".to_owned(),
        });
    }
    Ok(VersionPage {
        versions: envelope
            .versions
            .into_iter()
            .map(|listed| listed.version)
            .collect(),
        next_cursor: envelope.next_cursor,
    })
}

pub(crate) fn parse_connector_package(
    route: &str,
    body: &str,
) -> Result<RegistryConnectorVersion, RegistryClientError> {
    // A withdrawn version is served as its stored bytes, which no current
    // contract reads and nothing installs.
    if let Ok(WithdrawnProbe {
        package:
            WithdrawnPackage {
                connector,
                version,
                withdrawn_at: Some(withdrawn_at),
            },
    }) = serde_json::from_str::<WithdrawnProbe>(body)
    {
        return Err(RegistryClientError::Withdrawn {
            subject: format!("{connector}@{version}"),
            withdrawn_at,
        });
    }
    decode::<ConnectorPackageEnvelope>(route, body).map(|envelope| envelope.package)
}

fn decode<T: DeserializeOwned>(route: &str, body: &str) -> Result<T, RegistryClientError> {
    let mut deserializer = serde_json::Deserializer::from_str(body);
    serde_path_to_error::deserialize(&mut deserializer).map_err(|error| {
        let field_path = json_path(error.path());
        let error = error.into_inner();
        if error.classify() == serde_json::error::Category::Data {
            RegistryClientError::Contract {
                route: route.to_owned(),
                field_path,
                message: error.to_string(),
            }
        } else {
            RegistryClientError::InvalidJson {
                route: route.to_owned(),
                message: error.to_string(),
            }
        }
    })
}

fn json_path(path: &serde_path_to_error::Path) -> String {
    let path = path.to_string();
    if path.is_empty() || path == "." {
        "$".to_owned()
    } else if path.starts_with('[') {
        format!("${path}")
    } else {
        format!("$.{path}")
    }
}
