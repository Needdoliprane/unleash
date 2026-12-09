// SPDX-License-Identifier: Apache-2.0
//! T-F006-002 / AC-F006-002 / REQ-COMP-002 — exemples de conception et rejets du décodeur.
//!
//! Les cinq exemples de `.claude/examples/` se décodent strictement sur leur profil :
//! `feature-workflow.json` et `merge-only-workflow.json` en v1,
//! `automation-supervised-workflow.json` et `automation-reconciliation-workflow.json` en v1.1,
//! `automation-rows-workflow.json` en v1.2.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    clippy::uninlined_format_args
)]

use std::collections::BTreeMap;

use serde_json::{Value, json};
use unleash_harness::ast::{
    ActionInput, Binding, DecodeError, Definition, Guard, GuardOp, Join, ModelPolicy, Node,
    NodeKind, NodeKindName, RetryPolicy, SequenceNode, TaskType, decode,
};
use unleash_harness::profile::{MAX_DEFINITION_BYTES, MAX_JSON_DEPTH, Profile};
use unleash_harness::values::{Counter, Identifier, Level, Root, Scalar, Version, VersionRef};

const FEATURE: &[u8] = include_bytes!("../../../.claude/examples/feature-workflow.json");
const MERGE_ONLY: &[u8] = include_bytes!("../../../.claude/examples/merge-only-workflow.json");
const SUPERVISED: &[u8] =
    include_bytes!("../../../.claude/examples/automation-supervised-workflow.json");
const RECONCILIATION: &[u8] =
    include_bytes!("../../../.claude/examples/automation-reconciliation-workflow.json");
const ROWS: &[u8] = include_bytes!("../../../.claude/examples/automation-rows-workflow.json");

fn id(value: &str) -> Identifier {
    value
        .parse()
        .unwrap_or_else(|e| panic!("identifiant `{value}` refusé : {e}"))
}

fn vref(value: &str, version: u64) -> VersionRef {
    VersionRef::new(id(value), Version::new(version).expect("version"))
}

fn text(value: &str) -> Scalar {
    Scalar::Text(value.parse().expect("texte"))
}

fn decode_example(bytes: &[u8]) -> Result<Definition, DecodeError> {
    decode(bytes)
}

fn task_types(sequence: &SequenceNode) -> Vec<Option<TaskType>> {
    sequence.steps().map(Node::task_type).collect()
}

#[test]
fn decodes_feature_workflow_on_profile_v1() {
    let definition = decode_example(FEATURE).expect("feature-workflow.json se décode strictement");

    assert_eq!(definition.profile(), Profile::V1);
    assert_eq!(definition.schema_version(), "unleash.workflow.v1");
    assert_eq!(definition.workflow_id().as_str(), "workflow.feature");
    assert_eq!(definition.version().get(), 1);
    assert_eq!(
        definition.name().as_str(),
        "Feature parallèle et intégration décidée"
    );
    assert_eq!(definition.model_policy(), None);

    let slots: Vec<&str> = definition
        .bindings()
        .map(|(slot, _)| slot.as_str())
        .collect();
    assert_eq!(slots, vec!["developer", "integrator", "leader"]);
    assert_eq!(
        definition.binding(&id("developer")),
        Some(&Binding::Fixed {
            role: vref("role.repository.developer", 1)
        })
    );
    assert_eq!(
        definition.binding(&id("integrator")),
        Some(&Binding::Late {
            level: Level::N,
            capability_ceiling: vec![
                id("git.inspect"),
                id("git.integrate"),
                id("registry.search")
            ],
            contract_profile: vref("contract.repository.integrate", 1),
        })
    );
    assert_eq!(
        definition.binding(&id("leader")),
        Some(&Binding::Fixed {
            role: vref("role.mission.leader", 1)
        })
    );

    assert_eq!(definition.body().id().as_str(), "delivery");
    let NodeKind::Sequence(delivery) = definition.body().kind() else {
        panic!("le body doit être une séquence");
    };
    let steps: Vec<&Node> = delivery.steps().collect();
    assert_eq!(steps.len(), 3);

    assert_eq!(steps[0].kind_name(), NodeKindName::Parallel);
    let NodeKind::Parallel(build) = steps[0].kind() else {
        panic!("build doit être un bloc parallèle");
    };
    assert_eq!(build.join(), Join::All);
    assert_eq!(build.required_successes(), None);
    assert_eq!(build.branches().count(), 2);
    let NodeKind::Task(develop_api) = build.branches().next().expect("branche").kind() else {
        panic!("develop-api doit être une tâche");
    };
    assert_eq!(develop_api.task_type(), TaskType::ExecuteSkill);
    assert_eq!(develop_api.binding().as_str(), "developer");
    assert_eq!(develop_api.scope_key().as_str(), "api");
    assert_eq!(develop_api.timeout_seconds().get(), 1800);
    assert_eq!(develop_api.max_attempts().get(), 2);
    assert_eq!(
        develop_api.inputs().get("change_request"),
        Some(&serde_json::json!("Modifier le composant API du scope"))
    );

    assert_eq!(steps[1].kind_name(), NodeKindName::Task);
    let NodeKind::Task(leader_check) = steps[1].kind() else {
        panic!("leader-check doit être une tâche");
    };
    assert_eq!(leader_check.task_type(), TaskType::LeaderDecision);
    assert_eq!(leader_check.binding().as_str(), "leader");

    assert_eq!(steps[2].kind_name(), NodeKindName::Choice);
    let NodeKind::Choice(decision) = steps[2].kind() else {
        panic!("decision doit être un choix");
    };
    let cases: Vec<_> = decision.cases().collect();
    assert_eq!(cases.len(), 1);
    assert_eq!(
        cases[0].when(),
        &Guard::Eq {
            path: "/results/leader-check/outputs/decision"
                .parse()
                .expect("pointeur"),
            value: text("accept"),
        }
    );
    assert_eq!(cases[0].then().kind_name(), NodeKindName::Task);
    let NodeKind::Task(merge) = cases[0].then().kind() else {
        panic!("merge doit être une tâche");
    };
    assert_eq!(merge.task_type(), TaskType::Integrate);
    assert_eq!(merge.binding().as_str(), "integrator");
    assert_eq!(decision.otherwise().kind_name(), NodeKindName::Fail);

    assert_eq!(
        definition.success_when(),
        &Guard::Eq {
            path: "/results/delivery/outputs/integrated"
                .parse()
                .expect("pointeur"),
            value: Scalar::Bool(true),
        }
    );

    let budget = definition.budget();
    assert_eq!(budget.max_duration_seconds().get(), 14_400);
    assert_eq!(budget.max_step_activations().get(), 100);
    assert_eq!(budget.max_llm_calls().get(), 100);
    assert_eq!(budget.max_output_tokens().get(), 1_000_000);
    assert_eq!(budget.max_cost_microusd().get(), 20_000_000);
    assert_eq!(budget.max_agent_executions().get(), 5);
    assert_eq!(budget.max_concurrent_action_executions(), None);
}

#[test]
fn decodes_merge_only_workflow_on_profile_v1() {
    let definition =
        decode_example(MERGE_ONLY).expect("merge-only-workflow.json se décode strictement");

    assert_eq!(definition.profile(), Profile::V1);
    assert_eq!(definition.workflow_id().as_str(), "workflow.merge-only");
    let mut fixed: BTreeMap<&str, &str> = BTreeMap::new();
    for (slot, binding) in definition.bindings() {
        let Binding::Fixed { role } = binding else {
            panic!("les slots de merge-only sont fixes");
        };
        fixed.insert(slot.as_str(), role.id.as_str());
    }
    assert_eq!(
        fixed,
        BTreeMap::from([
            ("developer", "role.repository.developer"),
            ("integrator", "role.repository.integrator"),
        ])
    );
    assert_eq!(definition.model_policy(), None);

    let NodeKind::Sequence(delivery) = definition.body().kind() else {
        panic!("le body doit être une séquence");
    };
    let kinds: Vec<NodeKindName> = delivery.steps().map(Node::kind_name).collect();
    assert_eq!(kinds, vec![NodeKindName::Task, NodeKindName::Task]);
    assert_eq!(
        task_types(delivery),
        vec![Some(TaskType::ExecuteSkill), Some(TaskType::Integrate)]
    );
}

#[test]
fn decodes_supervised_workflow_on_profile_v1_1() {
    let definition = decode_example(SUPERVISED).expect("supervised se décode strictement");

    assert_eq!(definition.profile(), Profile::V1_1);
    assert_eq!(definition.schema_version(), "unleash.workflow.v1.1");
    assert_eq!(definition.model_policy(), Some(ModelPolicy::AllowedBounded));

    let NodeKind::Sequence(report) = definition.body().kind() else {
        panic!("le body doit être une séquence");
    };
    let steps: Vec<&Node> = report.steps().collect();
    let kinds: Vec<NodeKindName> = steps.iter().map(|step| step.kind_name()).collect();
    assert_eq!(
        kinds,
        vec![
            NodeKindName::Action,
            NodeKindName::Task,
            NodeKindName::Choice
        ]
    );

    let NodeKind::Action(observe) = steps[0].kind() else {
        panic!("observe doit être une action");
    };
    assert_eq!(observe.operation(), &vref("demo.data.observe", 1));
    assert_eq!(
        observe.contract_profile(),
        &vref("demo.contract.observe", 1)
    );
    assert_eq!(observe.retry_policy(), RetryPolicy::ReadOnly);
    assert_eq!(
        observe.inputs().get("data_revision"),
        Some(&ActionInput::Path {
            path: "/input/data_revision_id".parse().expect("pointeur"),
        })
    );

    let walk: Vec<&str> = definition
        .body()
        .walk()
        .map(|node| node.id().as_str())
        .collect();
    assert_eq!(
        walk,
        vec![
            "supervised-report",
            "observe",
            "review",
            "decision",
            "render",
            "hold"
        ]
    );
    assert_eq!(
        definition.body().find(&id("hold")).map(Node::kind_name),
        Some(NodeKindName::Fail)
    );

    let NodeKind::Choice(decision) = steps[2].kind() else {
        panic!("decision doit être un choix");
    };
    assert_eq!(decision.cases().count(), 1);
    assert_eq!(
        decision.cases().next().map(|case| case.when().op()),
        Some(GuardOp::All)
    );
    assert_eq!(
        definition.success_when(),
        &Guard::Eq {
            path: "/results/supervised-report/outputs/report_complete"
                .parse()
                .expect("pointeur"),
            value: Scalar::Bool(true),
        }
    );

    let budget = definition.budget();
    assert_eq!(budget.max_llm_calls().get(), 1);
    assert_eq!(
        budget.max_concurrent_action_executions().map(Counter::get),
        Some(1)
    );
}

#[test]
fn decodes_reconciliation_workflow_on_profile_v1_1() {
    let definition = decode_example(RECONCILIATION).expect("reconciliation se décode strictement");

    assert_eq!(definition.profile(), Profile::V1_1);
    assert_eq!(definition.model_policy(), Some(ModelPolicy::Forbidden));
    assert_eq!(definition.bindings().count(), 0);

    let NodeKind::Action(compare) = definition.body().kind() else {
        panic!("le body doit être une action");
    };
    assert_eq!(compare.operation(), &vref("demo.data.reconcile", 1));
    assert_eq!(compare.retry_policy(), RetryPolicy::Never);
    assert_eq!(
        compare.inputs().get("join_key"),
        Some(&ActionInput::Literal(serde_json::json!("invoice_id")))
    );
    assert_eq!(compare.inputs().len(), 4);

    let budget = definition.budget();
    assert_eq!(budget.max_llm_calls().get(), 0);
    assert_eq!(budget.max_output_tokens().get(), 0);
    assert_eq!(budget.max_cost_microusd().get(), 0);
    assert_eq!(budget.max_agent_executions().get(), 0);
    assert_eq!(
        budget.max_concurrent_action_executions().map(Counter::get),
        Some(1)
    );
}

#[test]
fn decodes_rows_workflow_on_profile_v1_2() {
    let definition = decode_example(ROWS).expect("rows se décode strictement");

    assert_eq!(definition.profile(), Profile::V1_2);
    assert_eq!(definition.schema_version(), "unleash.workflow.v1.2");
    assert_eq!(definition.model_policy(), Some(ModelPolicy::Forbidden));

    let NodeKind::ForEach(rows) = definition.body().kind() else {
        panic!("le body doit être un for_each");
    };
    let items = rows.items_path();
    assert_eq!(items.as_str(), "/input/rows");
    assert_eq!(items.root(), Root::Input);
    assert_eq!(rows.max_items().get(), 10_000);
    assert_eq!(rows.batch_size().get(), 1_000);
    assert_eq!(rows.body().kind_name(), NodeKindName::Action);
    let after_batch = rows.after_batch().expect("after_batch publié");
    assert_eq!(after_batch.kind_name(), NodeKindName::Action);
    let NodeKind::Action(record_batch) = after_batch.kind() else {
        panic!("record-batch doit être une action");
    };
    let Some(ActionInput::Path { path }) = record_batch.inputs().get("batch") else {
        panic!("batch doit être une lecture de chemin");
    };
    assert_eq!(path.root(), Root::Items);
    assert_eq!(path.as_str(), "/items/rows/batch");
}

fn example_document(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("exemple JSON")
}

fn assert_structure_error(document: &Value, pointer: &str, reason: &str) {
    let bytes = serde_json::to_vec(document).expect("définition JSON en mémoire");
    assert_structure_error_bytes(&bytes, pointer, reason);
}

fn assert_structure_error_bytes(bytes: &[u8], pointer: &str, reason: &str) {
    let error = decode(bytes).expect_err("définition refusée");
    let DecodeError::InvalidStructure {
        pointer: observed,
        reason: observed_reason,
    } = error
    else {
        panic!("diagnostic structurel attendu, reçu {error:?}");
    };
    assert_eq!((observed.as_str(), observed_reason), (pointer, reason));
}

#[test]
fn rejects_malformed_json() {
    let errors: &[&[u8]] = &[b"{", b"{\"bad\":\"\xff\"}", b"{}{}"];
    for input in errors {
        assert!(matches!(
            decode(input),
            Err(DecodeError::InvalidSyntax { line: 1, .. })
        ));
    }
}

#[test]
fn rejects_duplicate_key_in_literal_input() {
    let input = br#"{"body":{"inputs":{"literal":{"key":0,
        "\u006bey":1}}}}"#;

    assert!(matches!(
        decode(input),
        Err(DecodeError::DuplicateKey { line: 2, .. })
    ));
}

#[test]
fn reports_exact_pointer_for_duplicate_json_keys() {
    let root = "{\r\n  \"nom\": \"été\",\r\n  \"nom\": \"deux\"\r\n}\r\n";
    let nested = r#"{"rows/~":[{},{"a~/b":null,"a~/b":null}]}"#;

    for (input, expected_pointer, expected_position) in [
        (root, "/nom", (3, 7)),
        (nested, "/rows~1~0/1/a~0~1b", (1, 33)),
    ] {
        let error = decode(input.as_bytes()).expect_err("clé dupliquée attendue");
        let DecodeError::DuplicateKey {
            pointer,
            line,
            column,
        } = error
        else {
            panic!("diagnostic de clé dupliquée attendu, reçu {error:?}");
        };
        assert_eq!(pointer, expected_pointer);
        assert_eq!((line, column), expected_position);
    }
}

#[test]
fn rejects_unknown_action_input_field() {
    let mut document = example_document(SUPERVISED);
    document["body"]["steps"][0]["inputs"]["data_revision"]["extra/~"] = json!(true);

    assert_structure_error(
        &document,
        "/body/steps/0/inputs/data_revision/extra~1~0",
        "champ inconnu pour cette forme",
    );
}

#[test]
fn rejects_unknown_schema_and_out_of_profile_node() {
    let mut document = example_document(ROWS);
    document["schema_version"] = json!("unleash.workflow.v2");
    assert_structure_error(&document, "/schema_version", "type ou valeur hors profil");

    document["schema_version"] = json!("unleash.workflow.v1.1");
    assert_structure_error(
        &document,
        "/body/kind",
        "variante de nœud étrangère au profil",
    );
}

#[test]
fn rejects_object_schema_version() {
    let mut document = example_document(MERGE_ONLY);
    document["schema_version"] = json!({"unleash.workflow.v1": null});

    assert_structure_error(&document, "/schema_version", "type ou valeur hors profil");
}

#[test]
fn rejects_object_node_kind() {
    let mut document = example_document(MERGE_ONLY);
    document["body"]["kind"] = json!({"sequence": null});

    assert_structure_error(&document, "/body/kind", "type ou valeur hors profil");
}

#[test]
fn rejects_array_role_reference() {
    let mut document = example_document(MERGE_ONLY);
    document["bindings"]["developer"]["role"] = json!(["role.repository.developer", 1]);

    assert_structure_error(
        &document,
        "/bindings/developer/role",
        "type ou valeur hors profil",
    );
}

#[test]
fn rejects_document_above_byte_cap() {
    let mut bytes = MERGE_ONLY.to_vec();
    bytes.resize(MAX_DEFINITION_BYTES, b' ');
    assert!(decode(&bytes).is_ok());

    bytes.push(b' ');
    assert!(matches!(
        decode(&bytes),
        Err(DecodeError::TooLarge { actual, limit })
            if actual == MAX_DEFINITION_BYTES + 1 && limit == MAX_DEFINITION_BYTES
    ));
}

#[test]
fn rejects_excessive_raw_json_depth() {
    let depth = MAX_JSON_DEPTH + 1;
    let bytes = format!("{}null{}", "[".repeat(depth), "]".repeat(depth));

    assert!(matches!(
        decode(bytes.as_bytes()),
        Err(DecodeError::JsonDepth { line: 1, .. })
    ));
}

#[test]
fn rejects_more_than_256_nodes() {
    let mut document = example_document(MERGE_ONLY);
    let steps: Vec<Value> = (0..256)
        .map(|index| {
            json!({
                "id": format!("fail-{index}"),
                "kind": "fail",
                "code": "NO",
                "message": "Échec"
            })
        })
        .collect();
    document["body"] = json!({"id": "sequence", "kind": "sequence", "steps": steps});

    assert_structure_error(
        &document,
        "/body/steps/255",
        "nombre total de nœuds excessif",
    );
}

#[test]
fn rejects_excessive_node_depth() {
    let mut document = example_document(MERGE_ONLY);
    let mut body = json!({"id": "leaf", "kind": "fail", "code": "NO", "message": "Échec"});
    for index in 0..16 {
        body = json!({"id": format!("sequence-{index}"), "kind": "sequence", "steps": [body]});
    }
    document["body"] = body;

    let pointer = format!("/body{}", "/steps/0".repeat(16));
    assert_structure_error(&document, &pointer, "profondeur des nœuds excessive");
}

#[test]
fn rejects_excessive_guard_depth() {
    let mut document = example_document(MERGE_ONLY);
    let mut guard = json!({"op": "exists", "path": "/input/request"});
    for _ in 0..8 {
        guard = json!({"op": "not", "term": guard});
    }
    document["completion"]["success_when"] = guard;

    let pointer = format!("/completion/success_when{}", "/term".repeat(8));
    assert_structure_error(&document, &pointer, "profondeur de garde excessive");
}

fn merge_only_replacing(fragment: &str, replacement: &str) -> String {
    let source = std::str::from_utf8(MERGE_ONLY).expect("exemple UTF-8");
    assert_eq!(source.matches(fragment).count(), 1);
    source.replacen(fragment, replacement, 1)
}

fn merge_only_with_version(lexeme: &str) -> String {
    merge_only_replacing(
        "\n  \"version\": 1,",
        &format!("\n  \"version\": {lexeme},"),
    )
}

#[test]
fn decodes_version_written_as_decimal_integer() {
    let document = merge_only_with_version("1.0");
    let definition = decode(document.as_bytes()).expect("version entière écrite 1.0");

    assert_eq!(definition.version().get(), 1);
}

#[test]
fn decodes_version_written_as_integer_with_exponent() {
    let document = merge_only_with_version("1e0");
    let definition = decode(document.as_bytes()).expect("version entière écrite 1e0");

    assert_eq!(definition.version().get(), 1);
}

#[test]
fn rejects_fractional_guard_value_even_when_close_to_integer() {
    let document = merge_only_replacing(r#""value": true"#, r#""value": 1.00000000000000001"#);

    assert_structure_error_bytes(
        document.as_bytes(),
        "/completion/success_when/value",
        "type ou valeur hors profil",
    );
}

#[test]
fn rejects_version_above_safe_integer_limit() {
    let document = merge_only_with_version("9007199254740992");

    assert_structure_error_bytes(
        document.as_bytes(),
        "/version",
        "type ou valeur hors profil",
    );
}
