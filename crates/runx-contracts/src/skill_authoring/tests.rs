use serde_json::{Value, json};

use super::{SkillChangeBundle, SkillChangeDraft};
use crate::schema::RunxSchema;

#[test]
fn a_change_bundle_is_its_decision_base_and_files_and_nothing_else() {
    let value = json!({
        "schema": "runx.skill.change_bundle.v1",
        "decision": "write",
        "base_digest": digest('a'),
        "summary": "Create the bounded package.",
        "writes": [
            { "path": "skills/demo/SKILL.md", "contents": "---\nname: demo\ndescription: demo fixture.\n---\n" },
            { "path": "skills/demo/run.yaml", "contents": "minimum_runx: 0.12.0\n" }
        ],
        "deletes": []
    });
    assert!(serde_json::from_value::<SkillChangeBundle>(value.clone()).is_ok());

    let mut unknown = value.clone();
    unknown["writes"][0]["mode"] = json!("executable");
    assert!(serde_json::from_value::<SkillChangeBundle>(unknown).is_err());
    // The architecture form is gone, and its digest with it.
    let mut planned = value;
    planned["plan_digest"] = json!(digest('b'));
    assert!(serde_json::from_value::<SkillChangeBundle>(planned).is_err());
}

#[test]
fn skill_authoring_generated_objects_are_recursively_closed() {
    assert_closed_objects(&SkillChangeDraft::json_schema());
    assert_closed_objects(&SkillChangeBundle::json_schema());
}

#[test]
fn an_authored_test_exposes_the_native_case_shape() -> Result<(), Box<dyn std::error::Error>> {
    let schema = SkillChangeDraft::json_schema();
    let case = schema
        .pointer("/properties/tests/items/properties/case")
        .ok_or("the native case schema")?;
    assert_eq!(case["properties"]["inputs"]["type"], "object");
    assert_eq!(case["properties"]["expect"]["type"], "object");
    assert!(case["properties"]["expect"]["properties"]["output"]["anyOf"].is_array());
    let mut draft = json!({
        "schema": "runx.skill.change_draft.v1", "decision": "write",
        "summary": "Repair the recorded behavior.", "writes": [], "deletes": [],
        "tests": [{"path": "skills/demo/tests/recorded.yaml", "case": {
            "name": "recorded", "method": "digest", "inputs": {"value": "original"},
            "expect": {"status": "sealed", "output": {"subset": {"value": "original"}}}
        }}]
    });
    assert!(serde_json::from_value::<SkillChangeDraft>(draft.clone()).is_ok());
    let output = crate::parse_output_contract(&crate::JsonObject::from([(
        "change_draft".to_owned(),
        crate::JsonValue::from_serialize(&schema)?,
    )]))?;
    let answer = crate::JsonValue::from_serialize(&json!({"change_draft":draft.clone()}))?;
    crate::validate_output_value(Some(&output), &answer)?;
    draft["tests"][0]["case"]["inputs"] = json!("{value: original}");
    assert!(serde_json::from_value::<SkillChangeDraft>(draft.clone()).is_err());
    draft["tests"][0]["case"]["inputs"] = json!({"value": "original"});
    draft["tests"][0]["case"]["expect"] = json!("sealed");
    assert!(serde_json::from_value::<SkillChangeDraft>(draft.clone()).is_err());
    draft["tests"][0]["case"]["expect"] = json!({"output":{"subset":"{value: original}"}});
    assert!(serde_json::from_value::<SkillChangeDraft>(draft).is_err());
    Ok(())
}

fn digest(character: char) -> String {
    format!("sha256:{}", character.to_string().repeat(64))
}

fn assert_closed_objects(value: &Value) {
    match value {
        Value::Object(object) => {
            if object.get("type") == Some(&Value::String("object".to_owned()))
                && object.contains_key("properties")
            {
                assert_eq!(
                    object.get("additionalProperties"),
                    Some(&Value::Bool(false)),
                    "open object schema: {value}"
                );
            }
            for child in object.values() {
                assert_closed_objects(child);
            }
        }
        Value::Array(values) => values.iter().for_each(assert_closed_objects),
        _ => {}
    }
}
