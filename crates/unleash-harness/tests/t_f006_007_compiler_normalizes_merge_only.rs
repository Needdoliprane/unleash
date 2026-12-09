// SPDX-License-Identifier: Apache-2.0
//! T-F006-007 / AC-F006-007 / REQ-COMP-007 — normalisation déterministe de Dev → Merge.

#![expect(
    clippy::expect_used,
    reason = "Les entrées du témoin sont des fixtures fixes"
)]

use serde_json::{Value, json};
use unleash_domain::Sha256Digest;
use unleash_harness::ast::{GuardOp, NodeKind, decode};
use unleash_harness::compiler::{
    CompilationDiagnostic, CompileWorkflowError, ResultOutputType, compile_workflow,
};
use unleash_harness::contract::{SchemaCheck, SchemaVerdict, evaluate_schema_rule};
use unleash_harness::profile::Profile;

const MERGE_ONLY: &[u8] = include_bytes!("../../../.claude/examples/merge-only-workflow.json");

// Tous les noms de propriétés sont ASCII et les nombres sont de petits entiers.
// Le document trié sert aussi de seconde entrée, avec "bindings" en tête.
const MERGE_ONLY_JCS: &[u8] = concat!(
    r#"{"bindings":{"developer":{"mode":"fixed","role":{"id":"role.repository.developer","version":1}},"integrator":{"mode":"fixed","role":{"id":"role.repository.integrator","version":1}}},"#,
    r#""body":{"id":"delivery","kind":"sequence","steps":["#,
    r#"{"binding":"developer","id":"develop","inputs":{"base_snapshot":"fixture-snapshot-base","change_request":"Réaliser la modification du scope"},"#,
    r#""kind":"task","max_attempts":2,"scope_key":"implementation","task_type":"execute_skill","timeout_seconds":1800},"#,
    r#"{"binding":"integrator","id":"merge","inputs":{"source_missions":["fixture-mission-current"],"target_ref":"refs/heads/main"},"#,
    r#""kind":"task","max_attempts":2,"scope_key":"integration","task_type":"integrate","timeout_seconds":1800}]},"#,
    r#""budget":{"max_agent_executions":5,"max_cost_microusd":20000000,"max_duration_seconds":14400,"max_llm_calls":100,"max_output_tokens":1000000,"max_step_activations":100},"#,
    r#""completion":{"success_when":{"op":"eq","path":"/results/delivery/outputs/integrated","value":true}},"#,
    r#""description":"Fixture du done utilisateur Dev → Merge, sans test ni audit imposé. Les autorisations et preuves d’intégration restent requises.","#,
    r#""name":"Développement puis merge","schema_version":"unleash.workflow.v1","version":1,"workflow_id":"workflow.merge-only"}"#,
)
.as_bytes();

const MERGE_ONLY_SHA256: &str = "5e0309449c265a65e65653567f52a97dc32ed9851dc79eb85a0ed7ebcc03ae79";

const FORBIDDEN_ROOT_FAIL: &[u8] = br#"{
  "workflow_id": "fixture.local-fail",
  "version": 1,
  "schema_version": "unleash.workflow.v1.1",
  "name": "Refus local",
  "description": "Fixture de compilation sans agent",
  "model_policy": "forbidden",
  "bindings": {},
  "budget": {
    "max_duration_seconds": 1,
    "max_step_activations": 1,
    "max_llm_calls": 0,
    "max_output_tokens": 0,
    "max_cost_microusd": 0,
    "max_agent_executions": 0,
    "max_concurrent_action_executions": 0
  },
  "body": {
    "kind": "fail",
    "id": "root",
    "message": "R\u00e8gle locale refus\u00e9e",
    "code": "LOCAL_RULE_FAILED"
  },
  "completion": {"success_when": {"path": "/results/root/status", "op": "exists"}}
}"#;

const FORBIDDEN_ROOT_FAIL_JCS: &[u8] = concat!(
    r#"{"bindings":{},"body":{"code":"LOCAL_RULE_FAILED","id":"root","kind":"fail","message":"Règle locale refusée"},"#,
    r#""budget":{"max_agent_executions":0,"max_concurrent_action_executions":0,"max_cost_microusd":0,"max_duration_seconds":1,"max_llm_calls":0,"max_output_tokens":0,"max_step_activations":1},"#,
    r#""completion":{"success_when":{"op":"exists","path":"/results/root/status"}},"#,
    r#""description":"Fixture de compilation sans agent","model_policy":"forbidden","name":"Refus local","schema_version":"unleash.workflow.v1.1","version":1,"workflow_id":"fixture.local-fail"}"#,
)
.as_bytes();

fn catalogue_document(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("document du catalogue de fixture")
}

fn merge_only_catalogue() -> [(Value, Value); 2] {
    // Chaque entrée associe le rôle de la fixture à son entry_skill exact.
    [
        (
            catalogue_document(include_bytes!("../../../.claude/examples/role.json")),
            catalogue_document(include_bytes!("../../../.claude/examples/skill.json")),
        ),
        (
            catalogue_document(include_bytes!(
                "../../../.claude/examples/integration-role.json"
            )),
            catalogue_document(include_bytes!(
                "../../../.claude/examples/integration-skill.json"
            )),
        ),
    ]
}

#[test]
fn merge_only_normalization_ignores_object_key_order() {
    assert_ne!(MERGE_ONLY, MERGE_ONLY_JCS);
    let catalogue = merge_only_catalogue();
    let original =
        compile_workflow(MERGE_ONLY, &catalogue).expect("compiler la fixture Dev → Merge");
    let reordered =
        compile_workflow(MERGE_ONLY_JCS, &catalogue).expect("compiler le document aux clés triées");

    assert_eq!(original, reordered);
    assert_eq!(original.profile, Profile::V1);
    assert_eq!(original.normalized_bytes.as_slice(), MERGE_ONLY_JCS);
    let expected_digest = Sha256Digest::parse_hex(MERGE_ONLY_SHA256).expect("digest JCS attendu");
    assert_eq!(original.normalized_digest, expected_digest);
    // Ce document v1 ne requiert aucune valeur par défaut.
    assert!(original.normalization_diff.is_empty());
    assert!(original.diagnostics.is_empty());
    assert!(!original.diagnostics_truncated);

    // Une activation pour la séquence, deux tentatives possibles par tâche.
    assert_eq!(original.bounds.activation_upper_bound, 5);
    assert_eq!(original.bounds.max_step_activations, 100);
    assert_eq!(original.bounds.max_agent_executions, 5);
    assert_eq!(original.bounds.max_concurrent_action_executions, 0);

    let normalized =
        decode(&original.normalized_bytes).expect("définition normalisée du profil v1");
    assert_eq!(normalized.body().id().as_str(), "delivery");
    let steps = match normalized.body().kind() {
        NodeKind::Sequence(sequence) => Some(sequence.steps()),
        _ => None,
    }
    .expect("la définition conserve la séquence Dev → Merge");
    let step_ids: Vec<_> = steps.map(|step| step.id().as_str()).collect();
    assert_eq!(step_ids, ["develop", "merge"]);
}

#[test]
fn t_f006_007_normalizes_forbidden_v1_1_root_fail() {
    assert_ne!(FORBIDDEN_ROOT_FAIL, FORBIDDEN_ROOT_FAIL_JCS);
    let compiled = compile_workflow(FORBIDDEN_ROOT_FAIL, &[])
        .expect("compiler le fail racine v1.1 sans modèle");
    let canonical = compile_workflow(FORBIDDEN_ROOT_FAIL_JCS, &[])
        .expect("compiler le même fail aux clés triées");
    assert_eq!(compiled, canonical);
    assert_eq!(compiled.profile, Profile::V1_1);
    assert_eq!(
        compiled.normalized_bytes.as_slice(),
        FORBIDDEN_ROOT_FAIL_JCS
    );
    assert_eq!(
        compiled.normalized_digest,
        Sha256Digest::from_bytes(FORBIDDEN_ROOT_FAIL_JCS)
    );
    assert!(compiled.normalization_diff.is_empty());
    assert!(compiled.diagnostics.is_empty());
    assert!(!compiled.diagnostics_truncated);
    assert_eq!(compiled.bounds.activation_upper_bound, 1);
    assert_eq!(compiled.bounds.max_step_activations, 1);
    assert_eq!(compiled.bounds.max_agent_executions, 0);
    assert_eq!(compiled.bounds.max_concurrent_action_executions, 0);

    let normalized = decode(&compiled.normalized_bytes).expect("relire le fail normalisé");
    assert_eq!(normalized.body().id().as_str(), "root");
    let failure = match normalized.body().kind() {
        NodeKind::Fail(failure) => Some(failure),
        _ => None,
    }
    .expect("conserver le nœud fail à la racine");
    assert_eq!(failure.code(), "LOCAL_RULE_FAILED");
    assert_eq!(failure.message().as_str(), "Règle locale refusée");
}

#[test]
fn t_f006_007_rejects_v1_1_root_action() {
    let draft = include_bytes!("../../../.claude/examples/automation-reconciliation-workflow.json");
    let result = compile_workflow(draft, &[]);
    assert!(
        matches!(
            &result,
            Err(CompileWorkflowError::UnsupportedProfile(Profile::V1_1))
        ),
        "le profil v1.1 avec une action racine reste hors périmètre, reçu {result:?}"
    );
}

fn numeric_catalogue_entry() -> (Value, Value) {
    let mut role = catalogue_document(include_bytes!("../../../.claude/examples/role.json"));
    let mut skill = catalogue_document(include_bytes!("../../../.claude/examples/skill.json"));
    // La nouvelle forme d'entrée possède ses propres versions de rôle, skill et contrat.
    for pointer in [
        "/version",
        "/skills/0/version",
        "/entry_skill/version",
        "/contracts/0/version",
    ] {
        *role.pointer_mut(pointer).expect("version épinglée du rôle") = json!(2);
    }
    for pointer in ["/version", "/contract/version"] {
        *skill
            .pointer_mut(pointer)
            .expect("version épinglée du skill") = json!(2);
    }
    let input_schema = skill
        .get_mut("input_schema")
        .and_then(Value::as_object_mut)
        .expect("schéma d'entrée du skill de fixture");
    let _ = input_schema.insert(
        "$schema".to_owned(),
        json!("https://json-schema.org/draft/2020-12/schema"),
    );
    let properties = input_schema
        .get_mut("properties")
        .and_then(Value::as_object_mut)
        .expect("propriétés déclarées du skill de fixture");
    assert!(
        properties
            .insert("weight".to_owned(), json!({"type": "number"}))
            .is_none()
    );
    (role, skill)
}

#[test]
fn numeric_skill_input_preserves_value_across_json_spellings() {
    let canonical = concat!(
        r#"{"bindings":{"worker":{"mode":"fixed","role":{"id":"role.repository.developer","version":2}}},"#,
        r#""body":{"binding":"worker","id":"prepare","inputs":{"base_snapshot":"fixture-base","change_request":"Préparer","weight":1},"#,
        r#""kind":"task","max_attempts":1,"scope_key":"implementation","task_type":"execute_skill","timeout_seconds":30},"#,
        r#""budget":{"max_agent_executions":1,"max_cost_microusd":1,"max_duration_seconds":60,"max_llm_calls":1,"max_output_tokens":1,"max_step_activations":1},"#,
        r#""completion":{"success_when":{"op":"eq","path":"/results/prepare/status","value":"succeeded"}},"#,
        r#""description":"Entrée numérique du skill de fixture","name":"Poids numérique","schema_version":"unleash.workflow.v1","version":1,"workflow_id":"workflow.fixture-numeric"}"#,
    );
    let decimal_source = canonical.replacen(r#""weight":1"#, r#""weight":1.0"#, 1);
    assert_ne!(decimal_source.as_bytes(), canonical.as_bytes());
    let (role, skill) = numeric_catalogue_entry();
    let schema = skill.get("input_schema").expect("schéma d'entrée du skill");
    let output = SchemaCheck {
        schema: skill
            .get("output_schema")
            .expect("schéma de sortie du skill"),
        instance: &Value::Null,
    };
    for source in [canonical, decimal_source.as_str()] {
        let draft = catalogue_document(source.as_bytes());
        let instance = draft.pointer("/body/inputs").expect("entrées de la tâche");
        assert_eq!(
            evaluate_schema_rule(
                "json_schema",
                &json!({"target": "input"}),
                SchemaCheck { schema, instance },
                output,
            )
            .expect("contrôle local du schéma d'entrée"),
            SchemaVerdict::Pass,
        );
    }
    let catalogue = [(role, skill)];
    let integer_result =
        compile_workflow(canonical.as_bytes(), &catalogue).expect("compiler le nombre 1");
    let decimal_result =
        compile_workflow(decimal_source.as_bytes(), &catalogue).expect("compiler le nombre 1.0");
    assert_eq!(
        integer_result.normalized_bytes.as_slice(),
        canonical.as_bytes()
    );
    assert_eq!(
        integer_result.normalized_digest,
        Sha256Digest::from_bytes(canonical.as_bytes())
    );
    assert_eq!(decimal_result, integer_result);
}

const MERGE_STATUS: &str = "/results/merge/status";

fn merge_only_with_completion_guard(guard: Value) -> Vec<u8> {
    let mut draft = catalogue_document(MERGE_ONLY);
    *draft
        .pointer_mut("/completion/success_when")
        .expect("garde de fin de la fixture") = guard;
    serde_json::to_vec(&draft).expect("brouillon avec garde de fin")
}

#[test]
fn t_f006_004_compile_accepts_textual_result_status() {
    let catalogue = merge_only_catalogue();
    for guard in [
        json!({"op": "eq", "path": MERGE_STATUS, "value": "succeeded"}),
        json!({"op": "in", "path": MERGE_STATUS, "values": ["succeeded", "failed"]}),
        json!({"op": "exists", "path": MERGE_STATUS}),
    ] {
        let compiled = compile_workflow(&merge_only_with_completion_guard(guard), &catalogue)
            .expect("compiler la garde de statut textuel");
        assert_eq!(compiled.profile, Profile::V1);
        assert!(compiled.diagnostics.is_empty());
    }
}

#[test]
fn t_f006_004_compile_rejects_incompatible_result_status() {
    let catalogue = merge_only_catalogue();
    for (expected_pointer, expected_operator, guard) in [
        (
            "/completion/success_when/term/terms/0/path",
            GuardOp::Eq,
            json!({
                "op": "not",
                "term": {
                    "op": "all",
                    "terms": [{"op": "eq", "path": MERGE_STATUS, "value": 1}]
                }
            }),
        ),
        (
            "/completion/success_when/path",
            GuardOp::Lt,
            json!({"op": "lt", "path": MERGE_STATUS, "value": 1}),
        ),
        (
            "/completion/success_when/path",
            GuardOp::Ne,
            json!({"op": "ne", "path": MERGE_STATUS, "value": false}),
        ),
        (
            "/completion/success_when/terms/1/path",
            GuardOp::In,
            json!({
                "op": "any",
                "terms": [
                    {"op": "exists", "path": MERGE_STATUS},
                    {"op": "in", "path": MERGE_STATUS, "values": [1, 2]}
                ]
            }),
        ),
    ] {
        let result =
            compile_workflow(&merge_only_with_completion_guard(guard), &catalogue).map(|_| ());
        assert!(
            matches!(
                &result,
                Err(CompileWorkflowError::Diagnostic(
                    CompilationDiagnostic::IncompatibleResultStatus {
                        pointer,
                        producer,
                        operator,
                    },
                )) if pointer == expected_pointer && producer.as_str() == "merge"
                    && *operator == expected_operator
            ),
            "diagnostic attendu pour {expected_operator:?} à {expected_pointer}, reçu {result:?}"
        );
    }
}

#[test]
fn t_f006_004_compile_contract_output_types_follow_the_last_sequence_child() {
    let mut catalogue = merge_only_catalogue();
    let [(_, developer_skill), (_, integration_skill)] = &mut catalogue;
    for (skill, schema_type) in [(developer_skill, "string"), (integration_skill, "integer")] {
        let output_properties = skill
            .pointer_mut("/output_schema/properties")
            .and_then(Value::as_object_mut)
            .expect("propriétés de sortie du skill de fixture");
        assert!(
            output_properties
                .insert("verified_revision".to_owned(), json!({"type": schema_type}))
                .is_none()
        );
    }
    let original =
        compile_workflow(MERGE_ONLY, &catalogue).expect("conserver la garde booléenne historique");
    assert_eq!(original.normalized_bytes.as_slice(), MERGE_ONLY_JCS);

    let path = "/results/develop/outputs/verified_revision";
    let draft = merge_only_with_completion_guard(json!({"op": "eq", "path": path, "value": "7"}));
    compile_workflow(&draft, &catalogue).expect("compiler la chaîne déclarée par develop");
    let draft = merge_only_with_completion_guard(json!({"op": "eq", "path": path, "value": 7}));
    assert_incompatible_output(
        &compile_workflow(&draft, &catalogue).map(|_| ()),
        "/completion/success_when/path",
        "develop",
        GuardOp::Eq,
        ResultOutputType::String,
    );

    for (producer, path) in [
        ("delivery", "/results/delivery/outputs/verified_revision"),
        ("merge", "/results/merge/outputs/verified_revision"),
    ] {
        for op in ["lt", "eq"] {
            let draft =
                merge_only_with_completion_guard(json!({"op": op, "path": path, "value": 7}));
            let result = compile_workflow(&draft, &catalogue).map(|_| ());
            assert!(
                result.is_ok(),
                "garde entière {op} à {path}, reçu {result:?}"
            );
        }

        let draft =
            merge_only_with_completion_guard(json!({"op": "eq", "path": path, "value": "7"}));
        assert_incompatible_output(
            &compile_workflow(&draft, &catalogue).map(|_| ()),
            "/completion/success_when/path",
            producer,
            GuardOp::Eq,
            ResultOutputType::Integer,
        );
    }
}

fn assert_incompatible_output(
    result: &Result<(), CompileWorkflowError>,
    expected_pointer: &str,
    expected_producer: &str,
    expected_operator: GuardOp,
    expected_type: ResultOutputType,
) {
    assert!(
        matches!(
            result,
            Err(CompileWorkflowError::Diagnostic(
                CompilationDiagnostic::IncompatibleResultOutput {
                    pointer,
                    producer,
                    operator,
                    expected,
                },
            )) if pointer == expected_pointer
                && producer.as_str() == expected_producer
                && *operator == expected_operator
                && *expected == expected_type
        ),
        "diagnostic {expected_type:?} pour {expected_producer} à {expected_pointer}, reçu {result:?}"
    );
}

#[test]
fn t_f006_004_compile_contract_output_types_follow_nested_sequences_and_escaped_properties() {
    let mut catalogue = merge_only_catalogue();
    let [_, (_, integration_skill)] = &mut catalogue;
    let properties = integration_skill
        .pointer_mut("/output_schema/properties")
        .and_then(Value::as_object_mut)
        .expect("propriétés de sortie du skill d'intégration");
    assert!(
        properties
            .insert(
                "audit/result".to_owned(),
                json!({"type": "object", "properties": {"tag~1": {"type": "null"}}}),
            )
            .is_none()
    );
    let mut draft = catalogue_document(MERGE_ONLY);
    let steps = draft
        .pointer_mut("/body/steps")
        .and_then(Value::as_array_mut)
        .expect("étapes de la fixture Dev → Merge");
    let merge = steps.pop().expect("dernière étape de la fixture");
    steps.push(json!({"id": "integration-phase", "kind": "sequence", "steps": [merge]}));

    let mut compile = |guard| {
        *draft
            .pointer_mut("/completion/success_when")
            .expect("garde de fin de la fixture") = guard;
        let bytes = serde_json::to_vec(&draft).expect("sérialiser la séquence imbriquée");
        compile_workflow(&bytes, &catalogue).map(|_| ())
    };
    let null_path = "/results/delivery/outputs/audit~1result/tag~01";
    let bool_path = "/results/delivery/outputs/integrated";
    let string_path = "/results/delivery/outputs/commit";
    compile(json!({
        "op": "all",
        "terms": [
            {"op": "exists", "path": null_path},
            {"op": "eq", "path": null_path, "value": null},
            {"op": "ne", "path": bool_path, "value": false},
            {"op": "in", "path": string_path, "values": ["fixture-commit"]}
        ]
    }))
    .expect("compiler les types déclarés de la séquence imbriquée");

    for (guard, operator, expected) in [
        (
            json!({"op": "eq", "path": null_path, "value": "null"}),
            GuardOp::Eq,
            ResultOutputType::Null,
        ),
        (
            json!({"op": "ne", "path": bool_path, "value": 0}),
            GuardOp::Ne,
            ResultOutputType::Boolean,
        ),
        (
            json!({"op": "in", "path": string_path, "values": [false]}),
            GuardOp::In,
            ResultOutputType::String,
        ),
    ] {
        assert_incompatible_output(
            &compile(json!({"op": "not", "term": guard})),
            "/completion/success_when/term/path",
            "delivery",
            operator,
            expected,
        );
    }
}
