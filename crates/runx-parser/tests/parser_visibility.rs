use runx_contracts::Visibility;
use runx_parser::{parse_method_manifest_yaml, validate_method_manifest};

fn parse_manifest(yaml: &str) -> Result<runx_parser::SkillMethodManifest, String> {
    let raw = parse_method_manifest_yaml(yaml).map_err(|error| error.to_string())?;
    validate_method_manifest("demo", raw).map_err(|error| error.to_string())
}

#[test]
fn visibility_parses_to_its_enum() -> Result<(), String> {
    let manifest = parse_manifest(
        r#"
minimum_runx: 0.12.0
visibility: internal
methods:
  default:
    steps:
      - id: default
        tool: {command: node}
"#,
    )?;

    assert_eq!(manifest.visibility, Some(Visibility::Internal));
    // A typed visibility serializes back to its wire string.
    assert_eq!(Visibility::Internal.as_str(), "internal");
    assert!(!manifest.is_public());
    Ok(())
}

#[test]
fn a_package_that_states_no_visibility_is_public() -> Result<(), String> {
    let manifest = parse_manifest(
        r#"
minimum_runx: 0.12.0
tags: [demo]
methods:
  default:
    steps:
      - id: default
        tool: {command: node}
"#,
    )?;

    assert_eq!(manifest.visibility, None);
    assert!(manifest.is_public());
    Ok(())
}

#[test]
fn an_unknown_visibility_or_field_fails_closed() -> Result<(), String> {
    for (field, expected) in [
        (
            "visibility: secret",
            "visibility must be public or internal",
        ),
        ("kind: not-a-kind", "run.yaml.kind is not supported"),
    ] {
        let raw = parse_method_manifest_yaml(&format!(
            "minimum_runx: 0.12.0\n{field}\nmethods:\n  default:\n    steps:\n      - id: default\n        tool: {{command: node}}\n"
        ))
        .map_err(|error| error.to_string())?;
        let error = validate_method_manifest("demo", raw)
            .err()
            .ok_or_else(|| format!("{field} must fail closed at validation time"))?;
        assert!(error.to_string().contains(expected), "{error}");
    }
    Ok(())
}
