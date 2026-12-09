// SPDX-License-Identifier: Apache-2.0
//! T-F008-001 / AC-F008-001 / REQ-CONTRACT-001 — contrôle structurel local.
//! T-F008-002 / AC-F008-002 / REQ-CONTRACT-002 — paramètres et validateur.

#![expect(clippy::expect_used, reason = "Les fixtures du témoin sont fixes")]

use serde_json::{Value, json};
use unleash_harness::contract::{
    SchemaCheck, SchemaRuleError, SchemaVerdict, evaluate_schema_rule,
};

const INTEGRATION_SKILL: &str = include_str!("../../../.claude/examples/integration-skill.json");

fn integration_skill() -> Value {
    let mut skill: Value = serde_json::from_str(INTEGRATION_SKILL).expect("fixture JSON du skill");
    let output_schema = skill
        .get_mut("output_schema")
        .and_then(Value::as_object_mut)
        .expect("schéma de sortie de la fixture");
    let _ = output_schema.insert(
        "$schema".to_owned(),
        json!("https://json-schema.org/draft/2020-12/schema"),
    );
    skill
}

fn output_shape(skill: &Value) -> (&str, &Value) {
    let rule = skill
        .pointer("/contract/rules")
        .and_then(Value::as_array)
        .and_then(|rules| {
            rules
                .iter()
                .find(|rule| rule.get("id").and_then(Value::as_str) == Some("output-shape"))
        })
        .expect("règle output-shape de la fixture");
    let validator = rule
        .get("validator")
        .and_then(Value::as_str)
        .expect("nom du validateur");
    let parameters = rule.get("parameters").expect("paramètres de la règle");
    (validator, parameters)
}

fn evaluate(
    skill: &Value,
    validator: &str,
    parameters: &Value,
    output: &Value,
) -> Result<SchemaVerdict, SchemaRuleError> {
    let input = json!({
        "source_missions": ["mission.fixture"],
        "target_ref": "refs/heads/fixture"
    });
    let input_schema = skill
        .get("input_schema")
        .expect("schéma d’entrée de la fixture");
    let output_schema = skill
        .get("output_schema")
        .expect("schéma de sortie de la fixture");

    evaluate_schema_rule(
        validator,
        parameters,
        SchemaCheck {
            schema: input_schema,
            instance: &input,
        },
        SchemaCheck {
            schema: output_schema,
            instance: output,
        },
    )
}

fn candidate_output() -> Value {
    json!({
        "integrated": true,
        "target_ref": "refs/heads/fixture",
        "commit": "fixture-commit",
        "observation_id": "fixture-unverified"
    })
}

#[test]
fn output_shape_checks_the_output_even_when_the_input_is_valid() {
    let skill = integration_skill();
    let (validator, parameters) = output_shape(&skill);
    let output = candidate_output();
    let mut wrong_type = output.clone();
    *wrong_type.get_mut("integrated").expect("champ integrated") = json!("true");
    let mut missing_field = output.clone();
    let _ = missing_field
        .as_object_mut()
        .expect("objet de sortie")
        .remove("observation_id");
    let cases = [
        (
            "forme valide avec une affirmation sans preuve d’intégration",
            output,
            SchemaVerdict::Pass,
        ),
        (
            "type de integrated incorrect",
            wrong_type,
            SchemaVerdict::Fail,
        ),
        ("observation_id absent", missing_field, SchemaVerdict::Fail),
    ];

    for (case, output, expected) in cases {
        let verdict = evaluate(&skill, validator, parameters, &output)
            .expect("la règle documentée est valide");
        assert_eq!(verdict, expected, "{case}");
    }
}

#[test]
fn json_schema_rejects_parameters_other_than_a_supported_target() {
    let skill = integration_skill();
    let (validator, _) = output_shape(&skill);
    let output = candidate_output();
    for parameters in [
        json!({}),
        json!({"target": "context"}),
        json!({"target": "output", "script": "texte de fixture"}),
    ] {
        let result = evaluate(&skill, validator, &parameters, &output);
        assert!(
            matches!(result, Err(SchemaRuleError::InvalidRuleParameters)),
            "paramètres {parameters}, résultat {result:?}"
        );
    }
}

#[test]
fn a_rule_cannot_select_an_unavailable_validator() {
    let skill = integration_skill();
    let (_, parameters) = output_shape(&skill);
    let result = evaluate(
        &skill,
        "fixture_unknown_validator",
        parameters,
        &candidate_output(),
    );
    assert!(
        matches!(result, Err(SchemaRuleError::UnknownValidator)),
        "{result:?}"
    );
}
