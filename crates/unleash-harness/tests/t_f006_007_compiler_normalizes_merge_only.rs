//! T-F006-007 / AC-F006-007 / REQ-COMP-007 — normalisation déterministe de Dev → Merge.

#![expect(clippy::expect_used, reason = "Les entrées du témoin sont des fixtures fixes")]

use serde_json::Value;
use unleash_domain::Sha256Digest;
use unleash_harness::ast::{NodeKind, decode};
use unleash_harness::compiler::compile_workflow;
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

fn catalogue_document(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("document du catalogue de fixture")
}

#[test]
fn merge_only_normalization_ignores_object_key_order() {
    assert_ne!(MERGE_ONLY, MERGE_ONLY_JCS);
    // Chaque entrée associe le rôle de la fixture à son entry_skill exact.
    let catalogue = [
        (
            catalogue_document(include_bytes!("../../../.claude/examples/role.json")),
            catalogue_document(include_bytes!("../../../.claude/examples/skill.json")),
        ),
        (
            catalogue_document(include_bytes!("../../../.claude/examples/integration-role.json")),
            catalogue_document(include_bytes!("../../../.claude/examples/integration-skill.json")),
        ),
    ];
    let original = compile_workflow(MERGE_ONLY, &catalogue).expect("compiler la fixture Dev → Merge");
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

    let normalized = decode(&original.normalized_bytes).expect("définition normalisée du profil v1");
    assert_eq!(normalized.body().id().as_str(), "delivery");
    let steps = match normalized.body().kind() {
        NodeKind::Sequence(sequence) => Some(sequence.steps()),
        _ => None,
    }
    .expect("la définition conserve la séquence Dev → Merge");
    let step_ids: Vec<_> = steps.map(|step| step.id().as_str()).collect();
    assert_eq!(step_ids, ["develop", "merge"]);
}
