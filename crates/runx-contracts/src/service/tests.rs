#![allow(clippy::expect_used, clippy::unwrap_used)]

use serde_json::{Value, json};

use super::{ServiceRecord, ServiceRecordError};

fn record(value: Value) -> ServiceRecord {
    serde_json::from_value(value).expect("a service record")
}

fn github() -> Value {
    json!({
        "schema": "runx.service.v1",
        "name": "github",
        "title": "GitHub",
        "sources": {
            "rest-auth": {"url": "https://docs.github.com/en/rest/authentication", "checked": "2026-12-03"},
            "oauth-apps": {"url": "https://docs.github.com/en/apps/oauth-apps", "checked": "2026-12-03"},
            "issues": {"url": "https://docs.github.com/en/rest/issues/issues", "checked": "2026-12-03"}
        },
        "apis": {
            "rest": {"origin": "https://api.github.com", "takes": [{"type": "bearer"}], "source": "rest-auth"}
        },
        "identity": {"url": "https://api.github.com/user", "id": "id", "login": "login", "source": "rest-auth"},
        "authorization": {
            "authorization_endpoint": "https://github.com/login/oauth/authorize",
            "token_endpoint": "https://github.com/login/oauth/access_token",
            "revocation": {"endpoint": "https://api.github.com/applications/{client_id}/grant", "protocol": "github"},
            "client_authentication": "post",
            "pkce": true,
            "scope_parameter": "scope",
            "scope_separator": " ",
            "grant": {"refreshes": false, "lifetime": {"kind": "idle", "seconds": 31_536_000}},
            "sources": ["oauth-apps"]
        },
        "operations": {
            "issues.get": {
                "api": "rest",
                "method": "GET",
                "path": "/repos/{owner}/{repo}/issues/{issue_number}",
                "scopes": [["repo"]],
                "sources": ["issues", "oauth-apps"]
            }
        }
    })
}

#[test]
fn a_record_whose_facts_each_cite_a_listed_page_checks() {
    let github = record(github());
    assert_eq!(github.check(), Ok(()));
    let (api, operation) = github.operation("issues.get").expect("the operation");
    assert_eq!(api.origin.as_str(), "https://api.github.com");
    assert_eq!(operation.scopes[0].as_slice()[0].as_str(), "repo");
    // It reads back as it was written.
    assert_eq!(
        serde_json::to_value(&github).expect("serializes"),
        self::github()
    );
}

#[test]
fn every_fact_cites_a_listed_page_and_every_page_is_cited() {
    let mut value = github();
    value["operations"]["issues.get"]["sources"] = json!(["pulls"]);
    value["sources"]["unused"] =
        json!({"url": "https://example.com/unused", "checked": "2026-12-03"});
    let errors = record(value).check().expect_err("refused");
    assert!(errors.contains(&ServiceRecordError::UnknownSource {
        at: "operation 'issues.get'".to_owned(),
        source_id: "pulls".to_owned(),
    }));
    assert!(errors.contains(&ServiceRecordError::UncitedSource {
        source_id: "issues".to_owned(),
    }));
    assert!(errors.contains(&ServiceRecordError::UncitedSource {
        source_id: "unused".to_owned(),
    }));
}

#[test]
fn an_api_is_an_https_origin_and_an_operation_a_path_on_one() {
    let mut value = github();
    value["apis"]["rest"]["origin"] = json!("https://api.github.com/v3");
    value["operations"]["issues.get"]["api"] = json!("graphql");
    value["operations"]["issues.get"]["path"] = json!("repos?state=open");
    let errors = record(value).check().expect_err("refused");
    assert!(errors.contains(&ServiceRecordError::NotOrigin {
        api: "rest".to_owned(),
        value: "https://api.github.com/v3".to_owned(),
    }));
    assert!(errors.contains(&ServiceRecordError::UnknownApi {
        operation: "issues.get".to_owned(),
        api: "graphql".to_owned(),
    }));
    assert!(errors.contains(&ServiceRecordError::NotPath {
        operation: "issues.get".to_owned(),
        value: "repos?state=open".to_owned(),
    }));
}

#[test]
fn an_account_label_is_a_placeholder_and_the_identity_is_on_an_api() {
    let mut value = github();
    value["apis"]["rest"]["origin"] = json!("https://{account}.app.n8n.cloud");
    value["identity"]["url"] = json!("https://acme.app.n8n.cloud/api/v1/me");
    assert_eq!(record(value.clone()).check(), Ok(()));
    value["identity"]["url"] = json!("https://elsewhere.example/me");
    assert!(record(value).check().expect_err("refused").contains(
        &ServiceRecordError::IdentityOffApi {
            url: "https://elsewhere.example/me".to_owned()
        }
    ));
}

#[test]
fn every_url_is_https() {
    let mut value = github();
    value["authorization"]["token_endpoint"] = json!("http://github.com/login/oauth/access_token");
    assert!(
        record(value)
            .check()
            .expect_err("refused")
            .contains(&ServiceRecordError::NotHttps {
                at: "the token endpoint".to_owned(),
                value: "http://github.com/login/oauth/access_token".to_owned(),
            })
    );
}

#[test]
fn a_record_names_no_field_it_does_not_define() {
    let mut value = github();
    value["apis"]["rest"]["base_path"] = json!("/v3");
    assert!(serde_json::from_value::<ServiceRecord>(value).is_err());
}

#[test]
fn an_api_mirrors_one_that_is_itself_no_mirror() {
    let mut value = github();
    value["apis"]["sandbox"] = json!({"origin": "https://api.sandbox.github.com", "mirrors": "rest", "source": "rest-auth"});
    assert_eq!(record(value.clone()).check(), Ok(()));
    value["apis"]["staging"] = json!({"origin": "https://api.staging.github.com", "mirrors": "sandbox", "source": "rest-auth"});
    assert!(record(value).check().expect_err("refused").contains(
        &ServiceRecordError::UnknownMirror {
            api: "staging".to_owned(),
            mirrored: "sandbox".to_owned(),
        }
    ));
}
