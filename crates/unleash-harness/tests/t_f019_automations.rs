// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration TDD pour F019 (automatisations réutilisables, templates Q-20,
//! replay sans modèle, supervision par blocs et évaluation dry-run).

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    reason = "Tests d'intégration F019 : fixtures et assertions explicites"
)]

use jsonschema::Draft;
use serde_json::{Value, json};
use unleash_domain::{ModelPolicy, Sha256Digest};
use unleash_harness::ast::decode;
use unleash_harness::compiler::{validate_local_references, validate_result_visibility};
use unleash_harness::engine::automation::ExecutionMode;
use unleash_harness::profile::Profile;
use unleash_harness::templates::{
    GuidedTemplateCatalog, GuidedTemplateId, RecommendationContext, TemplatePrerequisite,
    compile_template_from_value, validate_template_params,
};

const WORKFLOW_V1_2_SCHEMA: &[u8] =
    include_bytes!("../../../.claude/schemas/workflow-v1.2.schema.json");

fn assert_valid_v1_2_schema(bytes: &[u8]) {
    let schema: Value =
        serde_json::from_slice(WORKFLOW_V1_2_SCHEMA).expect("schéma v1.2 JSON valide");
    let instance: Value = serde_json::from_slice(bytes).expect("workflow compilé JSON valide");
    assert_eq!(Draft::Draft202012.detect(&schema), Draft::Draft202012);
    let validator = jsonschema::draft202012::options()
        .offline()
        .should_validate_formats(true)
        .build(&schema)
        .expect("compilateur JSON Schema v1.2");
    let errors: Vec<String> = validator
        .iter_errors(&instance)
        .map(|err| format!("{err} at {}", err.instance_path()))
        .collect();
    assert!(
        errors.is_empty(),
        "le workflow compilé doit satisfaire workflow-v1.2.schema.json : {errors:?}"
    );
}

// T-F019-002 / AC-F019-002 / REQ-AUTO-002 (+ Q-20 catalogue déterministe)
#[test]
fn t_f019_002_q20_catalog_lists_all_six_templates_and_recommends_deterministically() {
    let all = GuidedTemplateCatalog::list_templates();
    assert_eq!(all.len(), 6);

    let expected_ids = [
        GuidedTemplateId::ReconcileCsv,
        GuidedTemplateId::ReplayRows,
        GuidedTemplateId::SupervisedReport,
        GuidedTemplateId::LearnBrowser,
        GuidedTemplateId::DevMergeOnly,
        GuidedTemplateId::DevFeature,
    ];
    let observed_ids: Vec<GuidedTemplateId> = all.iter().map(|spec| spec.template_id).collect();
    assert_eq!(observed_ids, expected_ids);

    // Profil vierge : template.reconcile-csv recommandé en tête, prêt sans agent/dépôt/modèle.
    let blank = RecommendationContext::default();
    let blank_recs = GuidedTemplateCatalog::recommend(&blank);
    assert_eq!(blank_recs.len(), 6);
    assert_eq!(
        blank_recs[0].spec.template_id,
        GuidedTemplateId::ReconcileCsv
    );
    assert!(blank_recs[0].recommended);
    assert!(blank_recs[0].ready);
    assert!(blank_recs[0].missing_prerequisites.is_empty());
    assert_eq!(blank_recs[0].spec.model_policy, ModelPolicy::Forbidden);
    assert_eq!(
        blank_recs[0].spec.default_mode,
        ExecutionMode::DeterministicReplay
    );

    // Sans fournisseur actif, les templates forbidden précèdent ceux qui demandent un modèle.
    assert_eq!(blank_recs[1].spec.template_id, GuidedTemplateId::ReplayRows);
    assert_eq!(blank_recs[1].spec.model_policy, ModelPolicy::Forbidden);
    assert!(!blank_recs[1].ready);
    assert!(
        blank_recs[1]
            .missing_prerequisites
            .contains(&TemplatePrerequisite::PublishedAutomation)
    );

    for rec in &blank_recs[2..] {
        assert_eq!(rec.spec.model_policy, ModelPolicy::AllowedBounded);
        assert!(
            rec.missing_prerequisites
                .contains(&TemplatePrerequisite::ActiveModelProvider)
        );
    }

    // Sans dépôt enregistré, les templates dev restent accessibles mais non recommandés.
    for rec in &blank_recs {
        if matches!(
            rec.spec.template_id,
            GuidedTemplateId::DevMergeOnly | GuidedTemplateId::DevFeature
        ) {
            assert!(!rec.recommended);
            assert!(
                rec.missing_prerequisites
                    .contains(&TemplatePrerequisite::RegisteredRepository)
            );
        }
    }

    // Recommandation déterministe et identités immuables d'un appel à l'autre.
    assert_eq!(blank_recs, GuidedTemplateCatalog::recommend(&blank));

    // Avec dépôt et fournisseur actifs, tous les prérequis dev deviennent prêts.
    let full = RecommendationContext {
        has_active_provider: true,
        has_registered_repo: true,
        has_published_automation: true,
        has_browser_runtime: true,
    };
    let full_recs = GuidedTemplateCatalog::recommend(&full);
    assert!(
        full_recs
            .iter()
            .all(|rec| rec.ready && rec.missing_prerequisites.is_empty())
    );
}

// T-F019-003 / AC-F019-003 / REQ-AUTO-003 — Compilation déterministe v1.2 + rejets fermés
#[test]
fn t_f019_003_compiles_all_six_templates_deterministically_and_rejects_invalid_params() {
    let cases = [
        (
            GuidedTemplateId::ReconcileCsv,
            json!({
                "left_source": "/exports/left.csv",
                "right_source": "/exports/right.csv",
                "join_key": "invoice_id",
                "compare_columns": ["account_id", "currency"],
                "amount_columns": ["amount_minor"],
                "separator": "comma",
                "duplicate_policy": "block",
                "max_items": 500,
                "max_bytes": 1_048_576
            }),
            json!({
                "max_bytes": 1_048_576,
                "max_items": 500,
                "duplicate_policy": "block",
                "separator": "comma",
                "amount_columns": ["amount_minor"],
                "compare_columns": ["account_id", "currency"],
                "join_key": "invoice_id",
                "right_source": "/exports/right.csv",
                "left_source": "/exports/left.csv"
            }),
        ),
        (
            GuidedTemplateId::ReplayRows,
            json!({
                "procedure_id": "fixture.rows-replay",
                "procedure_version": 1,
                "data_source": "/exports/rows.csv",
                "target_scope": "fixture-records",
                "max_items": 1000,
                "batch_size": 100
            }),
            json!({
                "batch_size": 100,
                "max_items": 1000,
                "target_scope": "fixture-records",
                "data_source": "/exports/rows.csv",
                "procedure_version": 1,
                "procedure_id": "fixture.rows-replay"
            }),
        ),
        (
            GuidedTemplateId::SupervisedReport,
            json!({
                "data_source": "/exports/ledger.csv",
                "report_title": "Rapprochement trimestriel",
                "checkpoint_batch_size": 50,
                "max_llm_calls": 1,
                "max_cost_microusd": 1_000_000
            }),
            json!({
                "max_cost_microusd": 1_000_000,
                "max_llm_calls": 1,
                "checkpoint_batch_size": 50,
                "report_title": "Rapprochement trimestriel",
                "data_source": "/exports/ledger.csv"
            }),
        ),
        (
            GuidedTemplateId::LearnBrowser,
            json!({
                "target_origin": "https://fixture.example.test",
                "objective": "Ajouter les articles du CSV au panier de test",
                "sample_data_source": "/exports/panier.csv",
                "max_cost_microusd": 2_000_000
            }),
            json!({
                "max_cost_microusd": 2_000_000,
                "sample_data_source": "/exports/panier.csv",
                "objective": "Ajouter les articles du CSV au panier de test",
                "target_origin": "https://fixture.example.test"
            }),
        ),
        (
            GuidedTemplateId::DevMergeOnly,
            json!({
                "repository_id": "repo.demo",
                "change_request": "Implémenter le module de parsing CSV",
                "base_snapshot": "fixture-snapshot-base",
                "target_ref": "refs/heads/dev"
            }),
            json!({
                "target_ref": "refs/heads/dev",
                "base_snapshot": "fixture-snapshot-base",
                "change_request": "Implémenter le module de parsing CSV",
                "repository_id": "repo.demo"
            }),
        ),
        (
            GuidedTemplateId::DevFeature,
            json!({
                "repository_id": "repo.demo",
                "api_change_request": "Ajouter l'endpoint de rapport",
                "ui_change_request": "Afficher le panneau de rapprochement",
                "base_snapshot": "fixture-snapshot-base",
                "target_ref": "refs/heads/dev"
            }),
            json!({
                "target_ref": "refs/heads/dev",
                "base_snapshot": "fixture-snapshot-base",
                "ui_change_request": "Afficher le panneau de rapprochement",
                "api_change_request": "Ajouter l'endpoint de rapport",
                "repository_id": "repo.demo"
            }),
        ),
    ];

    for (template_id, params_a, params_b) in cases {
        let compiled_a = compile_template_from_value(template_id, &params_a)
            .unwrap_or_else(|e| panic!("compilation de {template_id:?} échouée : {e}"));
        let compiled_b = compile_template_from_value(template_id, &params_b)
            .unwrap_or_else(|e| panic!("recompilation de {template_id:?} échouée : {e}"));

        assert_eq!(compiled_a.profile, Profile::V1_2);
        assert_eq!(compiled_a.normalized_bytes, compiled_b.normalized_bytes);
        assert_eq!(compiled_a.normalized_digest, compiled_b.normalized_digest);
        assert_eq!(
            compiled_a.normalized_digest,
            Sha256Digest::from_bytes(&compiled_a.normalized_bytes)
        );
        assert!(compiled_a.activation_upper_bound <= 100_000);

        let decoded = decode(&compiled_a.normalized_bytes)
            .unwrap_or_else(|e| panic!("ast::decode de {template_id:?} échoué : {e}"));
        assert_eq!(decoded.profile(), Profile::V1_2);
        assert!(validate_local_references(&decoded).is_empty());
        assert!(validate_result_visibility(&decoded).is_empty());
        assert_valid_v1_2_schema(&compiled_a.normalized_bytes);
    }

    // Rejets fermés : champs inconnus, chemins relatifs, .claude/, secrets littéraux, bornes.
    let invalid_cases = [
        (
            "champ inconnu (deny_unknown_fields)",
            GuidedTemplateId::ReconcileCsv,
            json!({
                "left_source": "/exports/left.csv",
                "right_source": "/exports/right.csv",
                "join_key": "invoice_id",
                "compare_columns": [],
                "amount_columns": [],
                "separator": "comma",
                "duplicate_policy": "block",
                "max_items": 10,
                "max_bytes": 1024,
                "unexpected_field": true
            }),
        ),
        (
            "chemin relatif interdit",
            GuidedTemplateId::ReconcileCsv,
            json!({
                "left_source": "exports/left.csv",
                "right_source": "/exports/right.csv",
                "join_key": "invoice_id",
                "compare_columns": [],
                "amount_columns": [],
                "separator": "comma",
                "duplicate_policy": "block",
                "max_items": 10,
                "max_bytes": 1024
            }),
        ),
        (
            "traversée .. vers .claude/ interdite",
            GuidedTemplateId::ReconcileCsv,
            json!({
                "left_source": "/exports/../.claude/brief/invariants.md",
                "right_source": "/exports/right.csv",
                "join_key": "invoice_id",
                "compare_columns": [],
                "amount_columns": [],
                "separator": "comma",
                "duplicate_policy": "block",
                "max_items": 10,
                "max_bytes": 1024
            }),
        ),
        (
            "chemin direct .claude/ interdit",
            GuidedTemplateId::ReplayRows,
            json!({
                "procedure_id": "fixture.rows-replay",
                "procedure_version": 1,
                "data_source": "/repo/.claude/examples/automation-rows-workflow.json",
                "target_scope": "fixture-records",
                "max_items": 10,
                "batch_size": 5
            }),
        ),
        (
            "secret littéral sk-ant- rejeté",
            GuidedTemplateId::DevMergeOnly,
            json!({
                "repository_id": "repo.demo",
                "change_request": "Utiliser sk-ant-api03-secretvalue1234567890",
                "base_snapshot": "fixture-snapshot-base",
                "target_ref": "refs/heads/dev"
            }),
        ),
        (
            "identifiants URL rejetés",
            GuidedTemplateId::LearnBrowser,
            json!({
                "target_origin": "https://user:supersecret@fixture.example.test",
                "objective": "Tester panier",
                "sample_data_source": null,
                "max_cost_microusd": 1_000_000
            }),
        ),
        (
            "max_items hors borne (> 10000)",
            GuidedTemplateId::ReplayRows,
            json!({
                "procedure_id": "fixture.rows-replay",
                "procedure_version": 1,
                "data_source": "/exports/rows.csv",
                "target_scope": "fixture-records",
                "max_items": 10_001,
                "batch_size": 100
            }),
        ),
        (
            "max_bytes hors borne (> 10 MiB)",
            GuidedTemplateId::ReconcileCsv,
            json!({
                "left_source": "/exports/left.csv",
                "right_source": "/exports/right.csv",
                "join_key": "invoice_id",
                "compare_columns": [],
                "amount_columns": [],
                "separator": "comma",
                "duplicate_policy": "block",
                "max_items": 10,
                "max_bytes": 10 * 1024 * 1024 + 1
            }),
        ),
    ];

    for (label, template_id, invalid_params) in invalid_cases {
        let validated = validate_template_params(template_id, &invalid_params);
        assert!(
            validated.is_err(),
            "le cas invalide `{label}` devait être rejeté, reçu {validated:?}"
        );
    }
}
