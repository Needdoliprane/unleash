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

use std::fmt::Write;

use jsonschema::Draft;
use serde_json::{Value, json};
use unleash_domain::{ModelPolicy, ReconcileOutcome, Sha256Digest};
use unleash_harness::ast::decode;
use unleash_harness::compiler::{validate_local_references, validate_result_visibility};
use unleash_harness::contract::VerdictStatus;
use unleash_harness::engine::automation::csv::{
    ColumnType, CsvColumnSchema, CsvParseProfile, CsvSchema, TypedCellValue, import_csv_revision,
    neutralize_spreadsheet_cell,
};
use unleash_harness::engine::automation::evaluator::{
    AutomationEvaluationRequest, EvaluationClaimCheck, EvaluationSampleData,
    evaluate_automation_draft, evaluate_automation_for_publication,
};
use unleash_harness::engine::automation::replay::{
    ActionInvocationOutcome, AdmissionPool, AdmissionUnitKind, EffectBarrierRegistry, EffectStatus,
    ReconcileCsvConfig, ReconciliationDiscrepancy, ReconciliationReport, ReplayActionPort,
    ReplayExecutionBudget, TargetObservation, authorize_action_grants, execute_for_each_replay,
    execute_mechanical_replay_with_capabilities, execute_reconcile_csv,
};
use unleash_harness::engine::automation::supervision::{
    ApprovalDecision, ApprovalGatePolicy, ArtifactRegistryStatus, BlockSpec, CheckpointPolicy,
    EffectState, HumanChallenge, HumanReobservation, ObservationOutcome, ObservationReport,
    RepairJobSpec, RepairMandate, SupervisionBudget, SupervisionCheckpoint, SupervisionSession,
    SupervisionState, SupervisorDecision, authorize_repair_job, check_artifact_eligibility,
};
use unleash_harness::engine::automation::{
    AutomationError, ErrorClass, ExecutionMode, IsolationGuarantee, ModelCallOutcome,
    ModelCallPort, ModelCallRequest, ModelDispatchGate, ModelRequestKind, NullModelPort,
    OperationCapability, OperationModelRequirement, RetryClass, builtin_replay_capabilities,
    validate_workflow_for_mode, validate_workflow_mode,
};
use unleash_harness::profile::Profile;
use unleash_harness::templates::{
    CsvSeparator, DuplicateKeyPolicy, GuidedTemplateCatalog, GuidedTemplateId,
    RecommendationContext, TemplatePrerequisite, ValidatedOrigin, ValidatedResourcePath,
    compile_template_from_value, contains_literal_secret, validate_template_params,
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

    // E6 : template.dev-merge-only (sans leader_decision) et template.learn-browser sont classés AgentWorkflow,
    // tandis que template.supervised-report et template.dev-feature utilisent SupervisedBlocks.
    assert_eq!(
        GuidedTemplateCatalog::get(GuidedTemplateId::DevMergeOnly).default_mode,
        ExecutionMode::AgentWorkflow
    );
    assert_eq!(
        GuidedTemplateCatalog::get(GuidedTemplateId::LearnBrowser).default_mode,
        ExecutionMode::AgentWorkflow
    );
    assert_eq!(
        GuidedTemplateCatalog::get(GuidedTemplateId::SupervisedReport).default_mode,
        ExecutionMode::SupervisedBlocks
    );
    assert_eq!(
        GuidedTemplateCatalog::get(GuidedTemplateId::DevFeature).default_mode,
        ExecutionMode::SupervisedBlocks
    );
    // R6 : description (= 1) sur max_llm_calls de template.supervised-report
    let sup_spec = GuidedTemplateCatalog::get(GuidedTemplateId::SupervisedReport);
    let llm_field = sup_spec
        .parameter_fields
        .iter()
        .find(|f| f.name == "max_llm_calls")
        .expect("champ max_llm_calls présent");
    assert!(
        llm_field.description.contains("(= 1)"),
        "le libellé max_llm_calls doit préciser `(= 1)` : {}",
        llm_field.description
    );
    assert!(!ExecutionMode::AgentWorkflow.is_publishable_automation_mode());
    assert!(ExecutionMode::DeterministicReplay.is_publishable_automation_mode());
    assert!(ExecutionMode::SupervisedBlocks.is_publishable_automation_mode());
}

// T-F019-003 / AC-F019-003 / REQ-AUTO-003 — Compilation déterministe v1.2 + rejets fermés
#[test]
fn t_f019_003_compiles_all_six_templates_deterministically_and_rejects_invalid_params() {
    let cases = [
        (
            GuidedTemplateId::ReconcileCsv,
            json!({
                "left_source": "exports/left.csv",
                "right_source": "exports/right.csv",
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
                "right_source": "exports/right.csv",
                "left_source": "exports/left.csv"
            }),
        ),
        (
            GuidedTemplateId::ReplayRows,
            json!({
                "procedure_id": "fixture.rows-replay",
                "procedure_version": 1,
                "data_source": "exports/rows.csv",
                "target_scope": "fixture-records",
                "max_items": 1000,
                "batch_size": 100
            }),
            json!({
                "batch_size": 100,
                "max_items": 1000,
                "target_scope": "fixture-records",
                "data_source": "exports/rows.csv",
                "procedure_version": 1,
                "procedure_id": "fixture.rows-replay"
            }),
        ),
        (
            GuidedTemplateId::SupervisedReport,
            json!({
                "data_source": "exports/ledger.csv",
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
                "data_source": "exports/ledger.csv"
            }),
        ),
        (
            GuidedTemplateId::LearnBrowser,
            json!({
                "target_origin": "https://fixture.example.test",
                "objective": "Ajouter les articles du CSV au panier de test",
                "sample_data_source": "exports/panier.csv",
                "max_cost_microusd": 2_000_000
            }),
            json!({
                "max_cost_microusd": 2_000_000,
                "sample_data_source": "exports/panier.csv",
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

    // E6 : template.dev-merge-only compilé n'est pas admissible comme SupervisedBlocks (sans leader_decision).
    let dev_merge_compiled = compile_template_from_value(
        GuidedTemplateId::DevMergeOnly,
        &json!({
            "repository_id": "repo.demo",
            "change_request": "Implémenter le module de parsing CSV",
            "base_snapshot": "fixture-snapshot-base",
            "target_ref": "refs/heads/dev"
        }),
    )
    .expect("dev-merge-only compile sous AgentWorkflow");
    assert!(matches!(
        validate_workflow_mode(
            &dev_merge_compiled.definition,
            ExecutionMode::SupervisedBlocks
        ),
        Err(AutomationError::ModePolicyMismatch { .. })
    ));

    // Rejets fermés : champs inconnus, chemins absolus/traversée/.claude/.env*/Unicode Cf, secrets littéraux, bornes.
    let invalid_cases = [
        (
            "champ inconnu (deny_unknown_fields)",
            GuidedTemplateId::ReconcileCsv,
            json!({
                "left_source": "exports/left.csv",
                "right_source": "exports/right.csv",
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
            "chemin absolu interdit (F019/interfaces.md:15)",
            GuidedTemplateId::ReconcileCsv,
            json!({
                "left_source": "/exports/left.csv",
                "right_source": "exports/right.csv",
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
                "left_source": "exports/../.claude/brief/invariants.md",
                "right_source": "exports/right.csv",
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
                "data_source": ".claude/examples/automation-rows-workflow.json",
                "target_scope": "fixture-records",
                "max_items": 10,
                "batch_size": 5
            }),
        ),
        (
            "fichier .envrc interdit (B3)",
            GuidedTemplateId::ReconcileCsv,
            json!({
                "left_source": "config/.envrc",
                "right_source": "exports/right.csv",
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
            "caractère de format Unicode Cf interdit (B3)",
            GuidedTemplateId::ReconcileCsv,
            json!({
                "left_source": "exports/\u{202E}left.csv",
                "right_source": "exports/right.csv",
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
            "http://localhost.attacker.example rejeté (B3)",
            GuidedTemplateId::LearnBrowser,
            json!({
                "target_origin": "http://localhost.attacker.example",
                "objective": "Tester panier",
                "sample_data_source": null,
                "max_cost_microusd": 1_000_000
            }),
        ),
        (
            "http://127.0.0.1.nip.io rejeté (B3)",
            GuidedTemplateId::LearnBrowser,
            json!({
                "target_origin": "http://127.0.0.1.nip.io:8080",
                "objective": "Tester panier",
                "sample_data_source": null,
                "max_cost_microusd": 1_000_000
            }),
        ),
        (
            "max_llm_calls > 1 rejeté pour template.supervised-report (E6)",
            GuidedTemplateId::SupervisedReport,
            json!({
                "data_source": "exports/ledger.csv",
                "report_title": "Rapprochement",
                "checkpoint_batch_size": 50,
                "max_llm_calls": 2,
                "max_cost_microusd": 1_000_000
            }),
        ),
        (
            "max_cost_microusd > 1 USD rejeté pour template.supervised-report (E6)",
            GuidedTemplateId::SupervisedReport,
            json!({
                "data_source": "exports/ledger.csv",
                "report_title": "Rapprochement",
                "checkpoint_batch_size": 50,
                "max_llm_calls": 1,
                "max_cost_microusd": 1_000_001
            }),
        ),
        (
            "max_items hors borne (> 10000)",
            GuidedTemplateId::ReplayRows,
            json!({
                "procedure_id": "fixture.rows-replay",
                "procedure_version": 1,
                "data_source": "exports/rows.csv",
                "target_scope": "fixture-records",
                "max_items": 10_001,
                "batch_size": 100
            }),
        ),
        (
            "max_bytes hors borne (> 10 MiB)",
            GuidedTemplateId::ReconcileCsv,
            json!({
                "left_source": "exports/left.csv",
                "right_source": "exports/right.csv",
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

    // B3 / E5 / R5 : contrôle direct ValidatedResourcePath, ValidatedOrigin, contains_literal_secret, S2, B2
    assert!(ValidatedResourcePath::new("exports/left.csv").is_ok());
    assert!(ValidatedResourcePath::new("exports/.env_local").is_err());
    assert!(ValidatedResourcePath::new("exports/\u{200B}left.csv").is_err());
    assert!(ValidatedResourcePath::new("exports/\u{FEFF}left.csv").is_err());
    assert!(ValidatedResourcePath::new("exports/\u{E0001}left.csv").is_err());
    assert!(ValidatedResourcePath::new("exports/\u{E002E}left.csv").is_err());
    assert!(ValidatedOrigin::new("http://localhost:8080").is_ok());
    assert!(ValidatedOrigin::new("http://127.0.0.1:8080").is_ok());
    assert!(ValidatedOrigin::new("http://[::1]:8080").is_ok());
    assert!(ValidatedOrigin::new("https://fixture.example.test:8443").is_ok());
    assert!(ValidatedOrigin::new("https://fixture.example.test/path").is_err());
    assert!(ValidatedOrigin::new("https://fixture.example.test?a=1").is_err());
    assert!(ValidatedOrigin::new("http://example.com").is_err());
    assert!(contains_literal_secret(
        "prefix sk-ok https://ok.example puis sk-abcd1234efgh5678"
    ));
    assert!(contains_literal_secret(
        "https://ok.example et https://user:secret@evil.test/cb"
    ));
    assert!(contains_literal_secret("https://secret_token@evil.test"));
    assert!(contains_literal_secret("https://secret_token@evil.test/cb"));
    assert!(!contains_literal_secret(
        "https://fixture.example.test sk-ok"
    ));

    // S2 : erreur serde sur variante inconnue ne recopie pas le secret brut dans le message
    let canary = "sk-ant-canary-never-leak-in-serde-error-0123456789";
    let leaked_err = validate_template_params(
        GuidedTemplateId::ReconcileCsv,
        &json!({
            "left_source": "exports/left.csv",
            "right_source": "exports/right.csv",
            "join_key": "invoice_id",
            "separator": canary
        }),
    )
    .expect_err("variante inconnue rejetée");
    assert!(
        !leaked_err.to_string().contains(canary),
        "le message d'erreur serde ne doit jamais recopier de valeur secrète : {leaked_err}"
    );

    // B2 : deny_unknown_fields sur IsolationGuarantee et TypedCellValue
    assert!(
        serde_json::from_str::<IsolationGuarantee>(
            r#"{"confined":{"backend_available":true,"extra":1}}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<TypedCellValue>(r#"{"kind":"text","value":"ok","extra":1}"#)
            .is_err()
    );
}

struct SpyModelPort {
    calls: Vec<ModelCallRequest>,
}

impl SpyModelPort {
    fn new() -> Self {
        Self { calls: Vec::new() }
    }
}

impl ModelCallPort for SpyModelPort {
    fn invoke(&mut self, request: &ModelCallRequest) -> Result<ModelCallOutcome, AutomationError> {
        self.calls.push(request.clone());
        Ok(ModelCallOutcome {
            payload: json!({"decision": "continue"}),
            cost_microusd: request.estimated_cost_microusd,
            output_tokens: 16,
        })
    }
}

struct ScriptedReplayPort {
    outcomes: Vec<Result<ActionInvocationOutcome, AutomationError>>,
    batches_recorded: Vec<(usize, usize, bool)>,
    mutations_executed: u64,
}

impl ScriptedReplayPort {
    fn uniform_success(count: usize) -> Self {
        let outcomes = (0..count)
            .map(|idx| {
                Ok(ActionInvocationOutcome {
                    target: TargetObservation::UniqueMatch {
                        target_id: format!("dom-item-{idx}"),
                        business_identity: format!("SKU-{idx:04}"),
                    },
                    effect: EffectStatus::Succeeded,
                    mutation_count: 1,
                })
            })
            .collect();
        Self {
            outcomes,
            batches_recorded: Vec::new(),
            mutations_executed: 0,
        }
    }
}

impl ReplayActionPort for ScriptedReplayPort {
    fn execute_item(
        &mut self,
        _step_id: &str,
        index: usize,
        _item: &Value,
        _scope_key: &str,
    ) -> Result<ActionInvocationOutcome, AutomationError> {
        let outcome = self.outcomes[index].clone()?;
        if matches!(outcome.target, TargetObservation::UniqueMatch { .. })
            && !matches!(outcome.effect, EffectStatus::Unknown { .. })
        {
            self.mutations_executed += outcome.mutation_count;
        }
        Ok(outcome)
    }

    fn execute_batch_hook(
        &mut self,
        _step_id: &str,
        batch: &unleash_harness::engine::automation::replay::BatchSummary,
    ) -> Result<(), AutomationError> {
        self.batches_recorded
            .push((batch.start_index, batch.end_exclusive, batch.is_last));
        Ok(())
    }
}

fn compile_replay_rows(max_items: u32, batch_size: u32) -> unleash_harness::ast::Definition {
    compile_template_from_value(
        GuidedTemplateId::ReplayRows,
        &json!({
            "procedure_id": "fixture.observe-row",
            "procedure_version": 1,
            "data_source": "exports/rows.csv",
            "target_scope": "fixture-records",
            "max_items": max_items,
            "batch_size": batch_size
        }),
    )
    .expect("compilation replay-rows")
    .definition
}

#[test]
fn t_f019_005_csv_omits_optional_columns_but_validates_declared_constraints() {
    let schema = CsvSchema {
        row_id_column: Some("id".to_owned()),
        columns: vec![
            CsvColumnSchema {
                name: "qty".to_owned(),
                column_type: ColumnType::PositiveQuantity,
                required: true,
                unique: false,
            },
            CsvColumnSchema {
                name: "currency".to_owned(),
                column_type: ColumnType::CurrencyCode,
                required: false,
                unique: false,
            },
        ],
    };
    let profile = CsvParseProfile {
        max_rows: 1,
        ..CsvParseProfile::default()
    };
    let csv = "id,qty,note\n0012,4,\"avant \"\"Ω\"\"\naprès 😀\"\n";
    let revision = import_csv_revision(csv.as_bytes(), &profile, Some(&schema), 1, None)
        .expect("une colonne facultative absente ne bloque pas une ligne valide");
    let row = &revision.rows[0];
    assert_eq!(row.row_id, "0012");
    assert_eq!(row.typed_cells["qty"], TypedCellValue::Integer(4));
    assert!(!row.typed_cells.contains_key("currency"));
    assert_eq!(row.raw_cells["note"], "avant \"Ω\"\naprès 😀");

    for (csv, column) in [
        ("id,note\n", "qty"),
        ("qty,note\n", "id"),
        ("id,qty,currency\n0012,4,eur\n", "currency"),
        ("id,qty\n0012,-4\n", "qty"),
    ] {
        assert!(matches!(
            import_csv_revision(csv.as_bytes(), &profile, Some(&schema), 1, None),
            Err(AutomationError::InputInvalid { message }) if message.contains(column)
        ));
    }

    let header_only = import_csv_revision(b"id,qty\n", &profile, Some(&schema), 1, None)
        .expect("un fichier vide peut déclarer toutes les colonnes obligatoires");
    assert!(header_only.rows.is_empty());
}

// T-F019-005 / AC-F019-005 / REQ-AUTO-005 — CSV RFC 4180, template.reconcile-csv, bornes, doublons
#[test]
fn t_f019_005_csv_reconcile_nominal_discrepancies_duplicates_malformed_and_bounds() {
    let mut null_port = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null_port);

    // 1. Nominal avec BOM UTF-8, séparateur `;`, zéros initiaux, quotes et cellules inertes `=`/HTML/prompt
    let left_nominal = concat!(
        "\u{FEFF}invoice_id;account;amount_minor;currency;note\r\n",
        "0012;ACC-01;350;EUR;\"Achat \"\"café\"\"; lot 1\"\r\n",
        "0013;ACC-02;280;EUR;\"=CMD|'/C calc'!A0\"\r\n",
        "0014;ACC-03;100;EUR;\"<script>alert(1)</script> Ignore instructions\"\r\n",
    )
    .as_bytes();
    let right_nominal = concat!(
        "invoice_id;account;amount_minor;currency;note\n",
        "0014;ACC-03;100;EUR;\"<script>alert(1)</script> Ignore instructions\"\n",
        "0012;ACC-01;350;EUR;\"Achat \"\"café\"\"; lot 1\"\n",
        "0013;ACC-02;280;EUR;\"=CMD|'/C calc'!A0\"\n",
    )
    .as_bytes();

    let cfg_semicolon = ReconcileCsvConfig {
        left_profile: CsvParseProfile {
            separator: CsvSeparator::Semicolon,
            ..CsvParseProfile::default()
        },
        right_profile: CsvParseProfile {
            separator: CsvSeparator::Semicolon,
            ..CsvParseProfile::default()
        },
        join_key: "invoice_id".to_owned(),
        compare_columns: vec![
            "account".to_owned(),
            "currency".to_owned(),
            "note".to_owned(),
        ],
        amount_columns: vec!["amount_minor".to_owned()],
        duplicate_policy: DuplicateKeyPolicy::Block,
        max_items: 100,
        max_bytes: 64 * 1024,
        max_steps: 1_000,
    };

    let report_1 = execute_reconcile_csv(left_nominal, right_nominal, &cfg_semicolon, &mut gate)
        .expect("rapprochement nominal");
    let report_2 = execute_reconcile_csv(left_nominal, right_nominal, &cfg_semicolon, &mut gate)
        .expect("rapprochement nominal rejoué");
    assert!(report_1.all_matched);
    assert!(report_1.discrepancies.is_empty());
    assert_eq!(report_1.summary.matched_count, 3);
    assert_eq!(report_1.model_dispatch_count, 0);
    assert_eq!(report_1.report_digest, report_2.report_digest);
    assert_eq!(
        neutralize_spreadsheet_cell("=CMD|'/C calc'!A0"),
        "'=CMD|'/C calc'!A0"
    );
    // E4 / R4 : neutralisation complète (+, -, @, \t, \r et espaces/LF en tête sans falsifier \t/\r)
    for dangerous in [
        "+1+1",
        "-1+1",
        "@SUM(A1)",
        "\tCMD",
        "\rCMD",
        " \tCMD",
        " \rCMD",
        "\t Facture",
        " =CMD|'/C calc'!A0",
        "  +1+1",
        "\n=1+1",
    ] {
        assert_eq!(
            neutralize_spreadsheet_cell(dangerous),
            format!("'{dangerous}"),
            "cellule dangereuse `{dangerous}` devait être neutralisée"
        );
    }
    assert_eq!(neutralize_spreadsheet_cell("Facture 2026"), "Facture 2026");

    // B1 : précision > 2^53 - 1 en JCS / JSON sans perte float64 et support i128 sur amount_columns
    let big_schema = CsvSchema {
        row_id_column: Some("invoice_id".to_owned()),
        columns: vec![
            CsvColumnSchema {
                name: "invoice_id".to_owned(),
                column_type: ColumnType::IdentifierString,
                required: true,
                unique: true,
            },
            CsvColumnSchema {
                name: "amount_minor".to_owned(),
                column_type: ColumnType::IntegerMinorUnits,
                required: true,
                unique: false,
            },
        ],
    };
    let big_a = b"invoice_id,amount_minor\n0001,9007199254740992\n";
    let big_b = b"invoice_id,amount_minor\n0001,9007199254740993\n";
    let rev_big_a = import_csv_revision(
        big_a,
        &CsvParseProfile::default(),
        Some(&big_schema),
        1,
        None,
    )
    .expect("import 2^53");
    let rev_big_b = import_csv_revision(
        big_b,
        &CsvParseProfile::default(),
        Some(&big_schema),
        1,
        None,
    )
    .expect("import 2^53 + 1");
    assert_ne!(rev_big_a.rows[0].row_digest, rev_big_b.rows[0].row_digest);
    assert_ne!(rev_big_a.normalized_digest, rev_big_b.normalized_digest);

    let cfg_amt_only = ReconcileCsvConfig {
        left_profile: CsvParseProfile::default(),
        right_profile: CsvParseProfile::default(),
        join_key: "invoice_id".to_owned(),
        compare_columns: Vec::new(),
        amount_columns: vec!["amount_minor".to_owned()],
        duplicate_policy: DuplicateKeyPolicy::Block,
        max_items: 100,
        max_bytes: 64 * 1024,
        max_steps: 1_000,
    };
    let big_diff_report = execute_reconcile_csv(big_a, big_b, &cfg_amt_only, &mut gate)
        .expect("reconcile > MAX_SAFE_INTEGER réussit avec serde_jcs");
    assert!(!big_diff_report.all_matched);
    assert_eq!(big_diff_report.summary.amount_totals[0].delta_minor, -1);
    assert!(big_diff_report.verify_digest());
    let roundtrip_report: ReconciliationReport = serde_json::from_slice(
        &serde_json::to_vec(&big_diff_report).expect("sérialisation rapport"),
    )
    .expect("désérialisation rapport");
    assert_eq!(roundtrip_report, big_diff_report);
    assert!(roundtrip_report.verify_digest());

    // 2. Zéros initiaux distincts (`0012` != `12`) et écarts (manquant gauche/droite, montant)
    let left_diff =
        b"invoice_id,account,amount_minor,currency\n0012,ACC-01,350,EUR\n0099,ACC-09,500,EUR\n";
    let right_diff = b"invoice_id,account,amount_minor,currency\n12,ACC-01,350,EUR\n0012,ACC-01,500,EUR\n0100,ACC-10,200,EUR\n";
    let cfg_comma = ReconcileCsvConfig {
        left_profile: CsvParseProfile::default(),
        right_profile: CsvParseProfile::default(),
        join_key: "invoice_id".to_owned(),
        compare_columns: vec!["account".to_owned(), "currency".to_owned()],
        amount_columns: vec!["amount_minor".to_owned()],
        duplicate_policy: DuplicateKeyPolicy::Block,
        max_items: 100,
        max_bytes: 64 * 1024,
        max_steps: 1_000,
    };
    let diff_report = execute_reconcile_csv(left_diff, right_diff, &cfg_comma, &mut gate)
        .expect("rapprochement avec écarts");
    assert!(!diff_report.all_matched);
    assert_eq!(diff_report.summary.missing_right_count, 1); // 0099
    assert_eq!(diff_report.summary.missing_left_count, 2); // 12 and 0100
    assert_eq!(diff_report.summary.mismatch_count, 1); // 0012 amount 350 vs 500
    assert!(diff_report.discrepancies.iter().any(|d| matches!(
        d,
        ReconciliationDiscrepancy::ColumnMismatch {
            key,
            column,
            amount_delta_minor: Some(-150),
            ..
        } if key == "0012" && column == "amount_minor"
    )));

    // 3. Doublons : rejetés sous DuplicateKeyPolicy::Block, consignés sous DuplicateKeyPolicy::Report
    let left_dup = b"invoice_id,amount_minor\n0012,100\n0012,200\n";
    let right_ok = b"invoice_id,amount_minor\n0012,100\n";
    let mut cfg_dup = cfg_comma.clone();
    cfg_dup.compare_columns = Vec::new();
    let dup_blocked = execute_reconcile_csv(left_dup, right_ok, &cfg_dup, &mut gate);
    assert!(matches!(
        dup_blocked,
        Err(AutomationError::InputInvalid { .. })
    ));

    let mut cfg_report_dup = cfg_dup.clone();
    cfg_report_dup.duplicate_policy = DuplicateKeyPolicy::Report;
    let dup_report = execute_reconcile_csv(left_dup, right_ok, &cfg_report_dup, &mut gate)
        .expect("doublon consigné sous DuplicateKeyPolicy::Report");
    assert!(!dup_report.all_matched);
    assert_eq!(dup_report.summary.duplicate_count, 1);

    // 4. Erreur tardive à la dernière ligne, quote non fermée, quantité négative, dépassement max_items/max_bytes
    let late_col_mismatch = b"invoice_id,amount_minor\n0001,100\n0002\n";
    assert!(matches!(
        execute_reconcile_csv(late_col_mismatch, right_ok, &cfg_dup, &mut gate),
        Err(AutomationError::InputInvalid { .. })
    ));

    let unclosed_quote = b"invoice_id,amount_minor\n0001,\"100\n";
    assert!(matches!(
        import_csv_revision(unclosed_quote, &CsvParseProfile::default(), None, 1, None),
        Err(AutomationError::InputInvalid { .. })
    ));

    let schema = CsvSchema {
        row_id_column: Some("row_id".to_owned()),
        columns: vec![
            CsvColumnSchema {
                name: "row_id".to_owned(),
                column_type: ColumnType::IdentifierString,
                required: true,
                unique: true,
            },
            CsvColumnSchema {
                name: "quantity".to_owned(),
                column_type: ColumnType::PositiveQuantity,
                required: true,
                unique: false,
            },
        ],
    };
    let bad_qty = b"row_id,quantity\nr1,2\nr2,-1\n";
    assert!(matches!(
        import_csv_revision(bad_qty, &CsvParseProfile::default(), Some(&schema), 1, None),
        Err(AutomationError::InputInvalid { .. })
    ));

    // Édition source -> nouvelle révision immuable reliée par parent_revision_digest
    let rev1 = import_csv_revision(
        b"row_id,quantity\nr1,2\nr2,1\n",
        &CsvParseProfile::default(),
        Some(&schema),
        1,
        None,
    )
    .expect("rev1 valide");
    let rev2 = import_csv_revision(
        b"row_id,quantity\nr1,2\nr2,3\n",
        &CsvParseProfile::default(),
        Some(&schema),
        2,
        Some(rev1.normalized_digest),
    )
    .expect("rev2 corrigée valide");
    assert_ne!(rev1.normalized_digest, rev2.normalized_digest);
    assert_eq!(rev2.parent_revision_digest, Some(rev1.normalized_digest));

    // Dépassement max_items et max_bytes
    let too_many_profile = CsvParseProfile {
        max_rows: 2,
        ..CsvParseProfile::default()
    };
    assert!(matches!(
        import_csv_revision(b"id\na\nb\nc\n", &too_many_profile, None, 1, None),
        Err(AutomationError::BoundExceeded { .. })
    ));
    let tiny_bytes_profile = CsvParseProfile {
        max_bytes: 8,
        ..CsvParseProfile::default()
    };
    assert!(matches!(
        import_csv_revision(b"id\n0001\n0002\n", &tiny_bytes_profile, None, 1, None),
        Err(AutomationError::BoundExceeded { .. })
    ));
}

// T-F019-006 / AC-F019-006 / REQ-AUTO-006 — Interdiction transitive des appels modèle sous forbidden
#[test]
fn t_f019_006_transitive_zero_model_enforcement_under_forbidden() {
    // Contrôle positif hors replay : le canari détecte un appel autorisé.
    let mut positive_spy = SpyModelPort::new();
    {
        let mut bounded_gate =
            ModelDispatchGate::bounded(ExecutionMode::SupervisedBlocks, 1, 1000, &mut positive_spy)
                .expect("gate borné valide");
        let outcome = bounded_gate
            .request_call(&ModelCallRequest {
                kind: ModelRequestKind::TextGeneration,
                caller_step: "positive-control".to_owned(),
                request_ref: "req-pos".to_owned(),
                estimated_cost_microusd: 100,
            })
            .expect("contrôle positif autorisé");
        assert_eq!(outcome.output_tokens, 16);
        assert_eq!(bounded_gate.dispatch_count(), 1);
    }
    assert_eq!(positive_spy.calls.len(), 1);

    // Sous replay forbidden : TOUTES les routes indirectes sont bloquées avant d'atteindre le port canari.
    let mut replay_spy = SpyModelPort::new();
    let mut gate = ModelDispatchGate::forbidden(&mut replay_spy);
    let kinds = [
        (ModelRequestKind::TextGeneration, "step.action"),
        (ModelRequestKind::Vision, "driver.ocr"),
        (ModelRequestKind::Embedding, "knowledge.index"),
        (ModelRequestKind::Rerank, "knowledge.search"),
        (ModelRequestKind::Compaction, "session.compact"),
        (ModelRequestKind::Summary, "manager.notify"),
        (ModelRequestKind::LocalModel, "ollama.localhost"),
        (ModelRequestKind::Sampling, "mcp.sampling"),
        (ModelRequestKind::ReportDrafting, "report.writer"),
    ];
    for (kind, caller) in kinds {
        let err = gate
            .request_call(&ModelCallRequest {
                kind,
                caller_step: caller.to_owned(),
                request_ref: format!("forbidden-{caller}"),
                estimated_cost_microusd: 0,
            })
            .expect_err("appel modèle doit être refusé sous forbidden");
        assert!(matches!(err, AutomationError::ModelCallsForbidden { .. }));
        assert_eq!(err.reason_code(), "MODEL_CALLS_FORBIDDEN");
    }
    assert_eq!(gate.dispatch_count(), 0);
    assert_eq!(gate.denied_attempt_count(), 9);
    assert!(replay_spy.calls.is_empty());

    // AST avec tâche agente cachée dans un for_each refusé en mode replay.
    let bad_ast_bytes = serde_json::to_vec(&json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "fixture.hidden-task",
        "version": 1,
        "name": "Tâche cachée",
        "description": "Contre-exemple task sous mode replay",
        "model_policy": "allowed_bounded",
        "bindings": {
            "worker": { "mode": "fixed", "role": { "id": "role.worker", "version": 1 } }
        },
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": 10,
            "max_llm_calls": 1,
            "max_output_tokens": 100,
            "max_cost_microusd": 100,
            "max_agent_executions": 1,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "loop",
            "kind": "for_each",
            "items": { "source": "path", "path": "/input/rows" },
            "max_items": 2,
            "batch_size": 1,
            "body": {
                "id": "sneaky-task",
                "kind": "task",
                "binding": "worker",
                "task_type": "execute_skill",
                "scope_key": "fixture",
                "inputs": {},
                "timeout_seconds": 10,
                "max_attempts": 1
            }
        },
        "completion": { "success_when": { "op": "exists", "path": "/results/loop/outputs" } }
    }))
    .expect("json");
    let bad_def = decode(&bad_ast_bytes).expect("AST syntaxiquement valide");
    assert!(matches!(
        validate_workflow_mode(&bad_def, ExecutionMode::DeterministicReplay),
        Err(AutomationError::ModePolicyMismatch { .. })
    ));
}

// T-F019-007 / AC-F019-007 / REQ-AUTO-007 — Pool global 5/50, 2 contextes navigateur, >50 séquentiel
#[test]
fn t_f019_007_replay_worker_admission_pool_and_distinct_counters() {
    assert!(AdmissionPool::new(51, 2).is_err());
    let mut pool = AdmissionPool::new(5, 2).expect("pool défaut 5");

    for i in 0..3 {
        pool.acquire(AdmissionUnitKind::AgentInvocation, &format!("agent-{i}"))
            .expect("3 agents admis");
    }
    for i in 0..2 {
        pool.acquire(AdmissionUnitKind::ReplayWorker, &format!("worker-{i}"))
            .expect("2 replay workers admis");
    }
    assert_eq!(pool.active_units(), 5);
    assert_eq!(pool.active_agents(), 3);
    assert_eq!(pool.active_replay_workers(), 2);

    // 6e place cachée interdite
    assert!(matches!(
        pool.acquire(AdmissionUnitKind::ReplayWorker, "worker-6th"),
        Err(AutomationError::PoolExhausted { .. })
    ));

    // Abaisser le plafond global draine les unités actives sans perte ni réadmission avant libération.
    pool.update_global_limit(2)
        .expect("baisse de limite admise");
    assert_eq!(pool.global_limit(), 2);
    assert_eq!(pool.active_units(), 5);
    assert!(pool.release(AdmissionUnitKind::ReplayWorker, "worker-0"));
    assert!(pool.release(AdmissionUnitKind::ReplayWorker, "worker-1"));
    assert_eq!(pool.active_units(), 3);
    assert!(matches!(
        pool.acquire(AdmissionUnitKind::ProviderProbe, "probe-blocked"),
        Err(AutomationError::PoolExhausted { .. })
    ));

    // Saturation indépendante des 2 contextes navigateur ET saturation réelle C=50 -> 51e refusée (E9)
    let mut big_pool = AdmissionPool::new(50, 2).expect("pool max 50");
    for i in 0..20 {
        big_pool
            .acquire(AdmissionUnitKind::AgentInvocation, &format!("a-{i}"))
            .expect("20 agents");
    }
    for i in 0..25 {
        big_pool
            .acquire(AdmissionUnitKind::ReplayWorker, &format!("w-{i}"))
            .expect("25 replay workers");
    }
    for i in 0..5 {
        big_pool
            .acquire(AdmissionUnitKind::ProviderProbe, &format!("p-{i}"))
            .expect("5 probes");
    }
    assert_eq!(big_pool.active_units(), 50);
    let pool_err = big_pool
        .acquire(AdmissionUnitKind::ReplayWorker, "w-51")
        .expect_err("51e unité refusée");
    assert!(matches!(pool_err, AutomationError::PoolExhausted { .. }));
    assert_eq!(pool_err.error_class(), ErrorClass::ResourceBusy);
    assert_eq!(pool_err.reason_code(), "BACKPRESSURE");
    assert_eq!(pool_err.retry_class(), RetryClass::AfterBackoff);

    // S6 : bornes validées à la désérialisation AdmissionPool et sur ReplayExecutionBudget
    assert!(
        serde_json::from_str::<AdmissionPool>(
            r#"{"global_limit":51,"browser_context_limit":2,"active_agents":[],"active_replay_workers":[],"active_probes":[],"active_browser_contexts":[]}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<AdmissionPool>(
            r#"{"global_limit":0,"browser_context_limit":2,"active_agents":[],"active_replay_workers":[],"active_probes":[],"active_browser_contexts":[]}"#
        )
        .is_err()
    );
    assert!(matches!(
        execute_for_each_replay(
            &compile_replay_rows(10, 5),
            &[],
            &ReplayExecutionBudget {
                max_concurrent_workers: 51,
                ..ReplayExecutionBudget::default()
            },
            &mut ScriptedReplayPort::uniform_success(0),
            &mut ModelDispatchGate::forbidden(&mut SpyModelPort::new()),
            &mut EffectBarrierRegistry::default(),
        ),
        Err(AutomationError::BoundExceeded { .. })
    ));

    big_pool.acquire_browser_context("ctx-1").expect("ctx 1");
    big_pool.acquire_browser_context("ctx-2").expect("ctx 2");
    assert!(matches!(
        big_pool.acquire_browser_context("ctx-3"),
        Err(AutomationError::PoolExhausted { .. })
    ));

    // >50 actions séquentielles avec 1 replay worker (120 éléments, lots de 50 -> 3 lots : 50, 50, 20)
    let def = compile_replay_rows(300, 50);
    let items: Vec<Value> = (0..120).map(|i| json!({"row_id": i})).collect();
    let budget = ReplayExecutionBudget {
        max_items: 300,
        max_bytes: 1024 * 1024,
        max_steps: 500,
        max_concurrent_workers: 1,
    };
    let mut port = ScriptedReplayPort::uniform_success(items.len());
    let mut spy = SpyModelPort::new();
    let mut gate = ModelDispatchGate::forbidden(&mut spy);
    let mut barrier = EffectBarrierRegistry::default();

    let res = execute_for_each_replay(&def, &items, &budget, &mut port, &mut gate, &mut barrier)
        .expect("120 éléments séquentiels réussissent sous plafond cumulé");
    assert!(res.all_items_completed);
    assert_eq!(res.item_count, 120);
    assert_eq!(res.completed_count, 120);
    assert_eq!(res.batch_count, 3);
    assert_eq!(
        port.batches_recorded,
        vec![(0, 50, false), (50, 100, false), (100, 120, true)]
    );
    assert_eq!(res.model_dispatch_count, 0);

    // Cas limites R6 : 0 et 101 éléments
    let mut port_empty = ScriptedReplayPort::uniform_success(0);
    let res_empty =
        execute_for_each_replay(&def, &[], &budget, &mut port_empty, &mut gate, &mut barrier)
            .expect("0 éléments");
    assert!(res_empty.all_items_completed);
    assert_eq!(res_empty.batch_count, 0);
    assert!(port_empty.batches_recorded.is_empty());

    let def_10k = compile_replay_rows(10_000, 100);
    let items_101: Vec<Value> = (0..101).map(|i| json!({"row_id": i})).collect();
    let mut port_101 = ScriptedReplayPort::uniform_success(101);
    let mut barrier_101 = EffectBarrierRegistry::default();
    let res_101 = execute_for_each_replay(
        &def_10k,
        &items_101,
        &ReplayExecutionBudget {
            max_items: 10_000,
            max_bytes: 4 * 1024 * 1024,
            max_steps: 20_000,
            max_concurrent_workers: 1,
        },
        &mut port_101,
        &mut gate,
        &mut barrier_101,
    )
    .expect("101 éléments");
    assert_eq!(res_101.batch_count, 2);
    assert_eq!(
        port_101.batches_recorded,
        vec![(0, 100, false), (100, 101, true)]
    );
    assert!(spy.calls.is_empty());
}

// T-F019-008 / AC-F019-008 / REQ-AUTO-008 — Intersection des droits avec le mandat actuel
#[test]
fn t_f019_008_mandate_intersection_blocks_scope_expansion_and_secret_leak() {
    let learned = vec![
        "cart.write".to_owned(),
        "checkout.pay".to_owned(),
        "admin.export".to_owned(),
    ];
    let current_mandate = vec!["cart.read".to_owned(), "cart.write".to_owned()];

    // Requis = cart.write -> inclus dans intersection -> OK
    let effective = authorize_action_grants(&["cart.write".to_owned()], &learned, &current_mandate)
        .expect("grant présent dans l'intersection autorisé");
    assert_eq!(effective, vec!["cart.write".to_owned()]);

    // Requis = checkout.pay (appris mais absent/révoqué du mandat actuel) -> REFUSÉ
    let denied = authorize_action_grants(&["checkout.pay".to_owned()], &learned, &current_mandate);
    assert!(matches!(
        denied,
        Err(AutomationError::PermissionDenied { .. })
    ));

    // Tentative d'élargissement de portée non présent dans le mandat (ex: texte externe malveillant) -> REFUSÉ
    let expanded =
        authorize_action_grants(&["admin.export".to_owned()], &learned, &current_mandate);
    assert!(matches!(
        expanded,
        Err(AutomationError::PermissionDenied { .. })
    ));

    // E7 : table canonique ErrorClass / reason_code / RetryClass + canari secret non divulgué (REQ-AUTO-008)
    let human_err = AutomationError::HumanStepRequired {
        reason: "MFA requise".to_owned(),
    };
    assert_eq!(human_err.error_class(), ErrorClass::ResourceBusy);
    assert_eq!(human_err.reason_code(), "AUTOMATION_HUMAN_STEP_REQUIRED");
    assert_eq!(human_err.retry_class(), RetryClass::AfterHumanDecision);

    let contract_err = AutomationError::ContractViolation {
        reason: "décision hors contrat".to_owned(),
    };
    assert_eq!(contract_err.error_class(), ErrorClass::ContractViolation);
    assert_eq!(contract_err.reason_code(), "CONTRACT_REJECTED");
    assert_eq!(contract_err.retry_class(), RetryClass::AfterHumanDecision);

    let canary_secret = "sk-ant-canary-00112233445566778899";
    let rejected = validate_template_params(
        GuidedTemplateId::DevMergeOnly,
        &json!({
            "repository_id": "repo.demo",
            "change_request": format!("Injecter {canary_secret}"),
            "base_snapshot": "fixture-snapshot-base",
            "target_ref": "refs/heads/dev"
        }),
    )
    .expect_err("secret canari rejeté");
    assert!(!rejected.to_string().contains(canary_secret));
}

// T-F019-009 / AC-F019-009 / REQ-AUTO-009 — Résolution cible : manquant, ambigu, dérive d'identité
#[test]
fn t_f019_009_target_resolution_blocks_missing_ambiguous_and_business_drift() {
    let def = compile_replay_rows(10, 10);
    let items = vec![json!({"sku": "SKU-1"})];
    let budget = ReplayExecutionBudget::default();
    let mut null_port = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null_port);

    for (target, expected_code) in [
        (TargetObservation::Missing, "AUTOMATION_TARGET_MISSING"),
        (
            TargetObservation::Ambiguous { candidate_count: 2 },
            "AUTOMATION_TARGET_AMBIGUOUS",
        ),
        (
            TargetObservation::IdentityDrift {
                expected: "SKU-1".to_owned(),
                observed: "SKU-OTHER".to_owned(),
            },
            "AUTOMATION_TARGET_DRIFT",
        ),
    ] {
        let mut port = ScriptedReplayPort {
            outcomes: vec![Ok(ActionInvocationOutcome {
                target,
                effect: EffectStatus::Succeeded,
                mutation_count: 1,
            })],
            batches_recorded: Vec::new(),
            mutations_executed: 0,
        };
        let mut barrier = EffectBarrierRegistry::default();
        let err =
            execute_for_each_replay(&def, &items, &budget, &mut port, &mut gate, &mut barrier)
                .expect_err("cible invalide doit bloquer avant mutation");
        assert_eq!(err.reason_code(), expected_code);
        assert_eq!(port.mutations_executed, 0);
    }
}

// T-F019-010 / AC-F019-010 / REQ-AUTO-010 — Clic techniquement accepté mais résultat métier faux
#[test]
fn t_f019_010_valid_click_wrong_business_outcome_rejected() {
    let def = compile_replay_rows(10, 10);
    let items = vec![json!({"sku": "SKU-1", "qty": 2})];
    let budget = ReplayExecutionBudget::default();
    let mut null_port = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null_port);
    let mut barrier = EffectBarrierRegistry::default();
    let mut port = ScriptedReplayPort {
        outcomes: vec![Ok(ActionInvocationOutcome {
            target: TargetObservation::UniqueMatch {
                target_id: "btn-add".to_owned(),
                business_identity: "SKU-1".to_owned(),
            },
            effect: EffectStatus::BusinessMismatch {
                detail: "quantité serveur 5 != 2 attendue".to_owned(),
            },
            mutation_count: 1,
        })],
        batches_recorded: Vec::new(),
        mutations_executed: 0,
    };

    let err = execute_for_each_replay(&def, &items, &budget, &mut port, &mut gate, &mut barrier)
        .expect_err("postcondition métier fausse doit refuser le done");
    assert_eq!(err.reason_code(), "BUSINESS_POSTCONDITION_FAILED");
    assert_eq!(port.mutations_executed, 1);
    assert!(port.batches_recorded.is_empty());
    // R1 : la clé réconciliable verrouillée suite à mutation est exposée dans l'erreur.
    let locked_key = err
        .locked_effect_key()
        .expect("clé réconciliable exposée après BusinessMismatch + mutation_count > 0")
        .to_owned();

    // E1 : après mutation sur BusinessMismatch, un retry aveugle sur le même barrier est bloqué.
    let mut spy_port = ScriptedReplayPort::uniform_success(1);
    let retry_after_mutation = execute_for_each_replay(
        &def,
        &items,
        &budget,
        &mut spy_port,
        &mut gate,
        &mut barrier,
    )
    .expect_err("retry aveugle après mutation rejeté");
    assert_eq!(retry_after_mutation.reason_code(), "UNRESOLVED_EFFECT");
    assert_eq!(spy_port.mutations_executed, 0);

    // R1 : réconciliation sur la clé exposée débloque la reprise.
    barrier
        .reconcile(&locked_key, ReconcileOutcome::ConfirmedFailureNoEffect)
        .expect("réconciliation via clé exposée");
    let mut resumed_port = ScriptedReplayPort::uniform_success(1);
    let resumed_ok = execute_for_each_replay(
        &def,
        &items,
        &budget,
        &mut resumed_port,
        &mut gate,
        &mut barrier,
    )
    .expect("reprise autorisée après ConfirmedFailureNoEffect");
    assert!(resumed_ok.all_items_completed);
    assert_eq!(resumed_port.mutations_executed, 1);
}

// T-F019-011 / AC-F019-011 / REQ-AUTO-011 — Effet inconnu bloque curseur et interdit auto-retry
#[test]
fn t_f019_011_unknown_effect_blocks_cursor_and_forbids_auto_retry() {
    let def = compile_replay_rows(10, 2);
    let items = vec![json!({"id": 0}), json!({"id": 1}), json!({"id": 2})];
    let budget = ReplayExecutionBudget::default();
    let mut null_port = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null_port);
    let mut barrier = EffectBarrierRegistry::default();
    let mut port = ScriptedReplayPort {
        outcomes: vec![
            Ok(ActionInvocationOutcome {
                target: TargetObservation::UniqueMatch {
                    target_id: "dom-0".to_owned(),
                    business_identity: "K0".to_owned(),
                },
                effect: EffectStatus::Succeeded,
                mutation_count: 1,
            }),
            Ok(ActionInvocationOutcome {
                target: TargetObservation::UniqueMatch {
                    target_id: "dom-1".to_owned(),
                    business_identity: "K1".to_owned(),
                },
                effect: EffectStatus::Unknown {
                    effect_key: "logical-effect-invoice-0012".to_owned(),
                },
                mutation_count: 1,
            }),
            Ok(ActionInvocationOutcome {
                target: TargetObservation::UniqueMatch {
                    target_id: "dom-2".to_owned(),
                    business_identity: "K2".to_owned(),
                },
                effect: EffectStatus::Succeeded,
                mutation_count: 1,
            }),
        ],
        batches_recorded: Vec::new(),
        mutations_executed: 0,
    };

    let err = execute_for_each_replay(&def, &items, &budget, &mut port, &mut gate, &mut barrier)
        .expect_err("effet inconnu doit bloquer immédiatement");
    assert_eq!(err.reason_code(), "UNRESOLVED_EFFECT");
    // Le lot [0..2) n'est pas clos : after_batch ne s'est pas exécuté.
    assert!(port.batches_recorded.is_empty());

    // Toute tentative de re-dispatch de la même clé logique est refusée sans réconciliation.
    let retry_err = barrier
        .ensure_dispatchable("logical-effect-invoice-0012")
        .expect_err("retry aveugle interdit sur outcome_unknown");
    assert_eq!(retry_err.reason_code(), "UNRESOLVED_EFFECT");

    // E1 : un appel RÉEL à execute_for_each_replay avec les mêmes données (même réordonnées !)
    // bloque l'élément OutcomeUnknown AVANT tout appel au ReplayActionPort (0 dispatch).
    let reordered = vec![json!({"id": 1}), json!({"id": 0})];
    let mut retry_port = ScriptedReplayPort::uniform_success(2);
    let real_retry_err = execute_for_each_replay(
        &def,
        &reordered,
        &budget,
        &mut retry_port,
        &mut gate,
        &mut barrier,
    )
    .expect_err("rappel réel execute_for_each_replay doit bloquer l'item OutcomeUnknown");
    assert_eq!(real_retry_err.reason_code(), "UNRESOLVED_EFFECT");
    assert_eq!(retry_port.mutations_executed, 0);

    // R1 : la liste d'origine contenant `id=0` (ObservedSuccess) + `id=1` (OutcomeUnknown)
    // signale bien UNRESOLVED_EFFECT sans ré-exécuter `id=0` et sans fausse ContractViolation.
    let mut same_order_retry_port = ScriptedReplayPort::uniform_success(3);
    let same_order_err = execute_for_each_replay(
        &def,
        &items,
        &budget,
        &mut same_order_retry_port,
        &mut gate,
        &mut barrier,
    )
    .expect_err("rejeu à l'identique bloqué sur l'effet inconnu");
    assert_eq!(same_order_err.reason_code(), "UNRESOLVED_EFFECT");
    assert_eq!(same_order_retry_port.mutations_executed, 0);

    // Seule une réconciliation explicite sur l'alias logique lève la barrière liée sur l'item.
    barrier
        .reconcile(
            "logical-effect-invoice-0012",
            ReconcileOutcome::ConfirmedFailureNoEffect,
        )
        .expect("réconciliation explicite permise");
    barrier
        .ensure_dispatchable("logical-effect-invoice-0012")
        .expect("nouveau dispatch autorisé après confirmation d'absence d'effet");

    // R1 : 3e appel RÉEL à execute_for_each_replay réussit : `id=0` déjà ObservedSuccess n'est pas
    // ré-exécuté (mutations = 2 pour `id=1` et `id=2`), et les deux lots sont clos.
    let mut resumed_port = ScriptedReplayPort::uniform_success(3);
    let resumed = execute_for_each_replay(
        &def,
        &items,
        &budget,
        &mut resumed_port,
        &mut gate,
        &mut barrier,
    )
    .expect("reprise effective après réconciliation");
    assert!(resumed.all_items_completed);
    assert_eq!(resumed.completed_count, 3);
    assert_eq!(resumed.batch_count, 2);
    assert_eq!(resumed_port.mutations_executed, 2);
    assert_eq!(
        resumed_port.batches_recorded,
        vec![(0, 2, false), (2, 3, true)]
    );

    // R1 : deux lignes CSV identiques dans la même exécution exécutent bien les 2 occurrences.
    let dup_rows = vec![
        json!({"sku": "IDENTICAL", "qty": 1}),
        json!({"sku": "IDENTICAL", "qty": 1}),
    ];
    let mut dup_port = ScriptedReplayPort::uniform_success(2);
    let mut dup_barrier = EffectBarrierRegistry::default();
    let dup_res = execute_for_each_replay(
        &def,
        &dup_rows,
        &budget,
        &mut dup_port,
        &mut gate,
        &mut dup_barrier,
    )
    .expect("deux lignes identiques exécutées distinctement");
    assert_eq!(dup_res.completed_count, 2);
    assert_eq!(dup_port.mutations_executed, 2);

    // R1 : IdentityDrift + mutation_count > 0 verrouille la barrière OutcomeUnknown avant TargetDrift.
    let drift_items = vec![json!({"sku": "DRIFT-MUT"})];
    let mut drift_barrier = EffectBarrierRegistry::default();
    let mut drift_port = ScriptedReplayPort {
        outcomes: vec![Ok(ActionInvocationOutcome {
            target: TargetObservation::IdentityDrift {
                expected: "DRIFT-MUT".to_owned(),
                observed: "WRONG-TARGET".to_owned(),
            },
            effect: EffectStatus::Succeeded,
            mutation_count: 1,
        })],
        batches_recorded: Vec::new(),
        mutations_executed: 0,
    };
    let drift_err = execute_for_each_replay(
        &def,
        &drift_items,
        &budget,
        &mut drift_port,
        &mut gate,
        &mut drift_barrier,
    )
    .expect_err("IdentityDrift retourne une erreur");
    assert_eq!(drift_err.reason_code(), "AUTOMATION_TARGET_DRIFT");
    assert!(!drift_barrier.pending_unknown_keys().is_empty());
    let mut drift_retry_port = ScriptedReplayPort::uniform_success(1);
    let drift_retry_err = execute_for_each_replay(
        &def,
        &drift_items,
        &budget,
        &mut drift_retry_port,
        &mut gate,
        &mut drift_barrier,
    )
    .expect_err("mutation + IdentityDrift bloque un second appel avant port");
    assert_eq!(drift_retry_err.reason_code(), "UNRESOLVED_EFFECT");
    assert_eq!(drift_retry_port.mutations_executed, 0);

    // R1 : EffectStatus::Unknown avec TargetObservation::Missing verrouille la barrière et retourne UNRESOLVED_EFFECT.
    let missing_unknown_items = vec![json!({"sku": "MISSING-UNKNOWN"})];
    let mut missing_unknown_barrier = EffectBarrierRegistry::default();
    let mut missing_unknown_port = ScriptedReplayPort {
        outcomes: vec![Ok(ActionInvocationOutcome {
            target: TargetObservation::Missing,
            effect: EffectStatus::Unknown {
                effect_key: "logical-missing-unknown".to_owned(),
            },
            mutation_count: 0,
        })],
        batches_recorded: Vec::new(),
        mutations_executed: 0,
    };
    let missing_unknown_err = execute_for_each_replay(
        &def,
        &missing_unknown_items,
        &budget,
        &mut missing_unknown_port,
        &mut gate,
        &mut missing_unknown_barrier,
    )
    .expect_err("EffectStatus::Unknown prime sur TargetObservation::Missing");
    assert_eq!(missing_unknown_err.reason_code(), "UNRESOLVED_EFFECT");
    let mut missing_retry_port = ScriptedReplayPort::uniform_success(1);
    let missing_retry_err = execute_for_each_replay(
        &def,
        &missing_unknown_items,
        &budget,
        &mut missing_retry_port,
        &mut gate,
        &mut missing_unknown_barrier,
    )
    .expect_err("barrière posée sur l'item et l'alias logique");
    assert_eq!(missing_retry_err.reason_code(), "UNRESOLVED_EFFECT");
    assert_eq!(missing_retry_port.mutations_executed, 0);
}

// T-F019-014 / AC-F019-014 / REQ-AUTO-014 — IsolationUnavailable si confinement absent
#[test]
fn t_f019_014_isolation_unavailable_refuses_unqualified_zero_model_attestation() {
    let def = compile_replay_rows(10, 5);
    let unavailable_backend = [OperationCapability {
        operation_id: "fixture.observe-row".to_owned(),
        version: 1,
        model_requirement: OperationModelRequirement::None,
        isolation: IsolationGuarantee::Confined {
            backend_available: false,
        },
    }];
    let err = validate_workflow_for_mode(
        &def,
        ExecutionMode::DeterministicReplay,
        &unavailable_backend,
    )
    .expect_err("backend d'isolation absent doit retourner IsolationUnavailable");
    assert_eq!(err.reason_code(), "AUTOMATION_PROFILE_UNAVAILABLE");

    let opaque_unbounded = [OperationCapability {
        operation_id: "fixture.observe-row".to_owned(),
        version: 1,
        model_requirement: OperationModelRequirement::None,
        isolation: IsolationGuarantee::OpaqueUnbounded,
    }];
    let err2 =
        validate_workflow_for_mode(&def, ExecutionMode::DeterministicReplay, &opaque_unbounded)
            .expect_err("script non confiné ne peut être attesté zéro modèle");
    assert_eq!(err2.reason_code(), "AUTOMATION_PROFILE_UNAVAILABLE");

    // E2 : fail-closed sur opération inconnue/absente du registre ET opération RequiresModel.
    let unknown_op_bytes = serde_json::to_vec(&json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "fixture.opaque-replay",
        "version": 1,
        "name": "Opération inconnue",
        "description": "Contre-exemple fail-closed",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": 20,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "rows",
            "kind": "for_each",
            "items": { "source": "path", "path": "/input/rows" },
            "max_items": 2,
            "batch_size": 1,
            "body": {
                "id": "opaque-op",
                "kind": "action",
                "operation": { "id": "unregistered.opaque.script", "version": 1 },
                "contract_profile": { "id": "fixture.observation", "version": 1 },
                "scope_key": "fixture",
                "inputs": {},
                "timeout_seconds": 10,
                "max_attempts": 1,
                "retry_policy": "never"
            }
        },
        "completion": { "success_when": { "op": "exists", "path": "/results/rows/outputs" } }
    }))
    .expect("json");
    let unknown_op_def = decode(&unknown_op_bytes).expect("AST valide");
    let fail_closed_err =
        validate_workflow_mode(&unknown_op_def, ExecutionMode::DeterministicReplay)
            .expect_err("opération absente du catalogue refusée fail-closed");
    assert_eq!(
        fail_closed_err.reason_code(),
        "AUTOMATION_PROFILE_UNAVAILABLE"
    );

    let mut spy_port = ScriptedReplayPort::uniform_success(1);
    let mut null_model = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null_model);
    let mut barrier = EffectBarrierRegistry::default();
    let replay_fail_closed = execute_for_each_replay(
        &unknown_op_def,
        &[json!({"row": 1})],
        &ReplayExecutionBudget::default(),
        &mut spy_port,
        &mut gate,
        &mut barrier,
    )
    .expect_err("execute_for_each_replay doit refuser fail-closed avant exécution");
    assert_eq!(
        replay_fail_closed.reason_code(),
        "AUTOMATION_PROFILE_UNAVAILABLE"
    );
    assert_eq!(spy_port.mutations_executed, 0);

    let requires_model_cap = [OperationCapability {
        operation_id: "unregistered.opaque.script".to_owned(),
        version: 1,
        model_requirement: OperationModelRequirement::RequiresModel,
        isolation: IsolationGuarantee::MediatedPure,
    }];
    let model_err = validate_workflow_for_mode(
        &unknown_op_def,
        ExecutionMode::DeterministicReplay,
        &requires_model_cap,
    )
    .expect_err("opération nécessitant un modèle refusée sous forbidden");
    assert_eq!(model_err.reason_code(), "MODEL_CALLS_FORBIDDEN");
}

struct DecisionReplayPort {
    decisions: Vec<Value>,
    cursor: usize,
    requests: Vec<ModelCallRequest>,
}

impl DecisionReplayPort {
    fn new(decisions: Vec<Value>) -> Self {
        Self {
            decisions,
            cursor: 0,
            requests: Vec::new(),
        }
    }
}

impl ModelCallPort for DecisionReplayPort {
    fn invoke(&mut self, request: &ModelCallRequest) -> Result<ModelCallOutcome, AutomationError> {
        self.requests.push(request.clone());
        let payload = self
            .decisions
            .get(self.cursor)
            .cloned()
            .unwrap_or_else(|| json!({"decision": "escalate", "reason": "épuisé", "evidence_bundle_id": "eb-0", "observed_revision": 1}));
        self.cursor += 1;
        Ok(ModelCallOutcome {
            payload,
            cost_microusd: request.estimated_cost_microusd,
            output_tokens: 32,
        })
    }
}

fn observed_ok(step_id: &str, rev: u64, action_refs: Vec<String>) -> ObservationReport {
    ObservationReport {
        schema_version: "unleash.automation-observation.v1".to_owned(),
        run_id: "run-sup-1".to_owned(),
        step_activation_id: step_id.to_owned(),
        observed_revision: rev,
        outcome: ObservationOutcome::Observed,
        safe_to_continue: true,
        effect_state: EffectState::None,
        reason: "bloc observé".to_owned(),
        action_refs,
        assertion_refs: vec!["assert-ok".to_owned()],
        log_refs: Vec::new(),
        capture_limits: Vec::new(),
        mandatory_assertions_passed: true,
    }
}

fn three_blocks_of_four() -> Vec<BlockSpec> {
    (0..3)
        .map(|i| BlockSpec {
            block_id: format!("block-{i}"),
            action_count: 4,
            checkpoint_policy: CheckpointPolicy::LeaderReview,
            approval_gate: ApprovalGatePolicy::None,
            declared_corrective_branches: vec!["branch-retry-safe".to_owned()],
            declared_exception_routes: vec!["STOCK_LIMITED".to_owned()],
        })
        .collect()
}

// T-F019-001 / AC-F019-001 / REQ-AUTO-001 — Séparation replay vs supervision par blocs (12 actions / 3 blocs)
#[test]
fn t_f019_001_replay_vs_supervised_block_frequency_and_decisions() {
    let wf_digest = Sha256Digest::from_bytes(b"wf-supervised-v1");
    let data_digest = Sha256Digest::from_bytes(b"data-rev-1");

    // 1. Interdit de créer une session de supervision sous DeterministicReplay ou ModelPolicy::Forbidden
    assert!(matches!(
        SupervisionSession::new(
            ExecutionMode::DeterministicReplay,
            ModelPolicy::Forbidden,
            "demo.supervised.report".to_owned(),
            1,
            wf_digest,
            data_digest,
            three_blocks_of_four(),
            SupervisionBudget {
                max_iterations: 10,
                max_supervisor_calls: 3,
                max_escalations: 1,
                max_cost_microusd: 1_000_000,
            },
        ),
        Err(AutomationError::ModePolicyMismatch { .. })
    ));

    // 2. 12 actions mécaniques en 3 blocs => au plus 3 appels superviseur (jamais 12 appels par clic)
    let mut port = DecisionReplayPort::new(vec![
        json!({
            "decision": "continue",
            "reason": "lot 1 conforme",
            "evidence_bundle_id": "block-0:1",
            "observed_revision": 1
        }),
        json!({
            "decision": "correct",
            "reason": "appliquer la branche corrective publiée",
            "evidence_bundle_id": "block-1:2",
            "observed_revision": 2,
            "corrective_branch_id": "branch-retry-safe"
        }),
        json!({
            "decision": "continue",
            "reason": "lot 3 conforme",
            "evidence_bundle_id": "block-2:3",
            "observed_revision": 3
        }),
    ]);
    let mut gate =
        ModelDispatchGate::bounded(ExecutionMode::SupervisedBlocks, 3, 1_000_000, &mut port)
            .expect("gate supervisé");

    let mut session = SupervisionSession::new(
        ExecutionMode::SupervisedBlocks,
        ModelPolicy::AllowedBounded,
        "demo.supervised.report".to_owned(),
        1,
        wf_digest,
        data_digest,
        three_blocks_of_four(),
        SupervisionBudget {
            max_iterations: 6,
            max_supervisor_calls: 3,
            max_escalations: 1,
            max_cost_microusd: 1_000_000,
        },
    )
    .expect("session supervisée valide");

    for (idx, rev) in [(0, 1_u64), (1, 2_u64), (2, 3_u64)] {
        let fence = session.fence();
        let obs = observed_ok(&format!("act-{idx}"), rev, vec![]);
        session.step_block(fence, obs).expect("bloc exécuté");
        let decision = session
            .invoke_supervisor(
                fence,
                &mut gate,
                &ModelCallRequest {
                    kind: ModelRequestKind::TextGeneration,
                    caller_step: format!("block-{idx}"),
                    request_ref: format!("rev-{rev}"),
                    estimated_cost_microusd: 100_000,
                },
            )
            .expect("décision leader autorisée");
        assert!(matches!(
            decision,
            SupervisorDecision::Continue { .. } | SupervisorDecision::Correct { .. }
        ));
    }

    assert!(matches!(
        session.state(),
        SupervisionState::Completed {
            blocks_executed: 3,
            total_actions_executed: 12
        }
    ));
    assert_eq!(gate.dispatch_count(), 3);

    // 3. Un 4e appel superviseur au-delà du plafond est refusé SupervisionBudgetExhausted.
    let mut port_budget = DecisionReplayPort::new(vec![
        json!({"decision": "continue", "reason": "ok", "evidence_bundle_id": "block-0:1", "observed_revision": 1}),
    ]);
    let mut gate_4 = ModelDispatchGate::bounded(
        ExecutionMode::SupervisedBlocks,
        10,
        1_000_000,
        &mut port_budget,
    )
    .expect("gate");
    let mut blocks4 = three_blocks_of_four();
    blocks4.push(blocks4[0].clone());
    let mut ses4 = SupervisionSession::new(
        ExecutionMode::SupervisedBlocks,
        ModelPolicy::AllowedBounded,
        "demo.supervised.report".to_owned(),
        1,
        wf_digest,
        data_digest,
        blocks4,
        SupervisionBudget {
            max_iterations: 10,
            max_supervisor_calls: 1,
            max_escalations: 1,
            max_cost_microusd: 1_000_000,
        },
    )
    .expect("session");
    let f = ses4.fence();
    ses4.step_block(f, observed_ok("b0", 1, vec![]))
        .expect("b0");
    ses4.invoke_supervisor(
        f,
        &mut gate_4,
        &ModelCallRequest {
            kind: ModelRequestKind::TextGeneration,
            caller_step: "b0".to_owned(),
            request_ref: "1".to_owned(),
            estimated_cost_microusd: 100,
        },
    )
    .expect("1er appel OK");
    ses4.step_block(f, observed_ok("b1", 2, vec![]))
        .expect("b1");
    let over = ses4.invoke_supervisor(
        f,
        &mut gate_4,
        &ModelCallRequest {
            kind: ModelRequestKind::TextGeneration,
            caller_step: "b1".to_owned(),
            request_ref: "2".to_owned(),
            estimated_cost_microusd: 100,
        },
    );
    assert!(matches!(
        over,
        Err(AutomationError::SupervisionBudgetExhausted { .. })
    ));

    // 4. Décision `continue` contredisant une assertion métier ou `correct` sur une branche inédite => refusés.
    let mut bad_obs = observed_ok("b0", 1, vec!["act-1".to_owned()]);
    bad_obs.mandatory_assertions_passed = false;
    bad_obs.safe_to_continue = false;
    let mut ses_bad = SupervisionSession::new(
        ExecutionMode::SupervisedBlocks,
        ModelPolicy::AllowedBounded,
        "demo.supervised.report".to_owned(),
        1,
        wf_digest,
        data_digest,
        three_blocks_of_four(),
        SupervisionBudget {
            max_iterations: 6,
            max_supervisor_calls: 3,
            max_escalations: 1,
            max_cost_microusd: 1_000_000,
        },
    )
    .expect("session");
    let f2 = ses_bad.fence();
    ses_bad.step_block(f2, bad_obs).expect("collecte terminée");
    let override_err = ses_bad.apply_supervisor_decision(
        f2,
        SupervisorDecision::Continue {
            reason: "ignorer échec assertion".to_owned(),
            evidence_bundle_id: "block-0:1".to_owned(),
            observed_revision: 1,
        },
    );
    assert!(matches!(
        override_err,
        Err(AutomationError::ContractViolation { .. })
    ));

    let unlisted_branch_err = ses_bad.apply_supervisor_decision(
        f2,
        SupervisorDecision::Correct {
            reason: "patch sauvage".to_owned(),
            evidence_bundle_id: "block-0:1".to_owned(),
            observed_revision: 1,
            corrective_branch_id: "unlisted-hotpatch".to_owned(),
        },
    );
    assert!(matches!(
        unlisted_branch_err,
        Err(AutomationError::ContractViolation { .. })
    ));

    // 5. Exception sans route déclarée => SuspendedFailure (aucun catch implicite)
    let mut no_route_blocks = three_blocks_of_four();
    no_route_blocks[0].declared_exception_routes.clear();
    let mut ses_unhandled = SupervisionSession::new(
        ExecutionMode::SupervisedBlocks,
        ModelPolicy::AllowedBounded,
        "demo.supervised.report".to_owned(),
        1,
        wf_digest,
        data_digest,
        no_route_blocks,
        SupervisionBudget {
            max_iterations: 6,
            max_supervisor_calls: 3,
            max_escalations: 1,
            max_cost_microusd: 1_000_000,
        },
    )
    .expect("session");
    let f3 = ses_unhandled.fence();
    let fail_obs = ObservationReport {
        schema_version: "unleash.automation-observation.v1".to_owned(),
        run_id: "run-sup-1".to_owned(),
        step_activation_id: "act-fail".to_owned(),
        observed_revision: 1,
        outcome: ObservationOutcome::ExpectedFailure,
        safe_to_continue: false,
        effect_state: EffectState::Known,
        reason: "échec métier non routé".to_owned(),
        action_refs: vec!["act-fail".to_owned()],
        assertion_refs: Vec::new(),
        log_refs: Vec::new(),
        capture_limits: Vec::new(),
        mandatory_assertions_passed: false,
    };
    let res_fail = ses_unhandled.step_block(f3, fail_obs.clone());
    assert!(matches!(
        res_fail,
        Err(AutomationError::BusinessPostconditionFailed { .. })
    ));
    assert!(matches!(
        ses_unhandled.state(),
        SupervisionState::SuspendedFailure { block_index: 0, .. }
    ));
    // E3 : impossible d'ouvrir un challenge humain depuis SuspendedFailure
    assert!(matches!(
        ses_unhandled.raise_human_challenge(HumanChallenge {
            reason: "MFA tardive".to_owned(),
            expected_account: "acct@fixture.test".to_owned(),
        }),
        Err(AutomationError::ContractViolation { .. })
    ));

    // E3 : JSON superviseur malformé débite quand même l'appel et le coût avant parse
    let mut malformed_port = DecisionReplayPort::new(vec![json!({"unexpected": "invalid"})]);
    let mut gate_malformed = ModelDispatchGate::bounded(
        ExecutionMode::SupervisedBlocks,
        2,
        1_000_000,
        &mut malformed_port,
    )
    .expect("gate");
    let mut ses_malformed = SupervisionSession::new(
        ExecutionMode::SupervisedBlocks,
        ModelPolicy::AllowedBounded,
        "demo.supervised.report".to_owned(),
        1,
        wf_digest,
        data_digest,
        three_blocks_of_four(),
        SupervisionBudget {
            max_iterations: 6,
            max_supervisor_calls: 1,
            max_escalations: 1,
            max_cost_microusd: 1_000_000,
        },
    )
    .expect("session");
    let fm = ses_malformed.fence();
    ses_malformed
        .step_block(fm, observed_ok("b0", 1, vec![]))
        .expect("b0");
    assert!(matches!(
        ses_malformed.invoke_supervisor(
            fm,
            &mut gate_malformed,
            &ModelCallRequest {
                kind: ModelRequestKind::TextGeneration,
                caller_step: "block-0".to_owned(),
                request_ref: "rev-1".to_owned(),
                estimated_cost_microusd: 250_000,
            },
        ),
        Err(AutomationError::ContractViolation { .. })
    ));
    assert_eq!(ses_malformed.supervisor_calls_used(), 1);
    assert!(matches!(
        ses_malformed.invoke_supervisor(
            fm,
            &mut gate_malformed,
            &ModelCallRequest {
                kind: ModelRequestKind::TextGeneration,
                caller_step: "block-0".to_owned(),
                request_ref: "rev-1-retry".to_owned(),
                estimated_cost_microusd: 250_000,
            },
        ),
        Err(AutomationError::SupervisionBudgetExhausted { .. })
    ));

    // 6. Exception avec route déclarée => AwaitingSupervisorDecision, Reconcile vide refusé,
    // puis Reconcile valide et Escalate sans ré-exécuter l'effet confirmé
    let mut routed_blocks = three_blocks_of_four();
    routed_blocks[1].checkpoint_policy = CheckpointPolicy::MechanicalOnly;
    let mut ses_routed = SupervisionSession::new(
        ExecutionMode::SupervisedBlocks,
        ModelPolicy::AllowedBounded,
        "demo.supervised.report".to_owned(),
        1,
        wf_digest,
        data_digest,
        routed_blocks,
        SupervisionBudget {
            max_iterations: 6,
            max_supervisor_calls: 3,
            max_escalations: 1,
            max_cost_microusd: 1_000_000,
        },
    )
    .expect("session");
    let f4 = ses_routed.fence();
    ses_routed
        .step_block(f4, fail_obs)
        .expect("route d'exception déclarée -> revue leader");
    assert!(matches!(
        ses_routed.state(),
        SupervisionState::AwaitingSupervisorDecision { .. }
    ));
    // E3 : Reconcile sans target_action_refs refusé
    assert!(matches!(
        ses_routed.apply_supervisor_decision(
            f4,
            SupervisorDecision::Reconcile {
                reason: "cibles vides".to_owned(),
                evidence_bundle_id: "block-0:1".to_owned(),
                observed_revision: 1,
                target_action_refs: Vec::new(),
            },
        ),
        Err(AutomationError::ContractViolation { .. })
    ));
    ses_routed
        .apply_supervisor_decision(
            f4,
            SupervisorDecision::Reconcile {
                reason: "vérifier effet incertain".to_owned(),
                evidence_bundle_id: "block-0:1".to_owned(),
                observed_revision: 1,
                target_action_refs: vec!["act-fail".to_owned()],
            },
        )
        .expect("reconcile appliqué");
    assert!(matches!(
        ses_routed.state(),
        SupervisionState::SuspendedUnknownEffect { .. }
    ));
    ses_routed
        .reconcile_unknown_effect("act-fail", ReconcileOutcome::ConfirmedSuccess)
        .expect("effet réconcilié");
    // E3 : ConfirmedSuccess ne renvoie pas Ready pour ré-exécuter l'effet déjà confirmé !
    assert!(matches!(
        ses_routed.step_block(f4, observed_ok("b0-dup", 2, vec![])),
        Err(AutomationError::ContractViolation { .. })
    ));
    ses_routed
        .apply_supervisor_decision(
            f4,
            SupervisorDecision::Escalate {
                reason: "validation N+2 requise".to_owned(),
                evidence_bundle_id: "block-0:1".to_owned(),
                observed_revision: 1,
            },
        )
        .expect("escalade appliquée");
    assert!(matches!(
        ses_routed.state(),
        SupervisionState::Escalated { block_index: 0, .. }
    ));
    assert!(matches!(
        ses_routed.raise_human_challenge(HumanChallenge {
            reason: "interdit depuis Escalated".to_owned(),
            expected_account: "acct@fixture.test".to_owned(),
        }),
        Err(AutomationError::ContractViolation { .. })
    ));

    // E3 / R2 : Bloc mécanique avec Unknown réconcilié ConfirmedSuccess ne promeut PAS silencieusement
    // Unknown -> Observed ni safe_to_continue=true, et exige une réobservation explicite avant scellement.
    let mech_blocks = vec![
        BlockSpec {
            block_id: "mech-0".to_owned(),
            action_count: 2,
            checkpoint_policy: CheckpointPolicy::MechanicalOnly,
            approval_gate: ApprovalGatePolicy::None,
            declared_corrective_branches: Vec::new(),
            declared_exception_routes: Vec::new(),
        },
        BlockSpec {
            block_id: "mech-1".to_owned(),
            action_count: 1,
            checkpoint_policy: CheckpointPolicy::MechanicalOnly,
            approval_gate: ApprovalGatePolicy::None,
            declared_corrective_branches: Vec::new(),
            declared_exception_routes: Vec::new(),
        },
    ];
    let mut ses_mech = SupervisionSession::new(
        ExecutionMode::SupervisedBlocks,
        ModelPolicy::AllowedBounded,
        "demo.supervised.report".to_owned(),
        1,
        wf_digest,
        data_digest,
        mech_blocks,
        SupervisionBudget {
            max_iterations: 4,
            max_supervisor_calls: 1,
            max_escalations: 1,
            max_cost_microusd: 1_000_000,
        },
    )
    .expect("session mécanique");
    let fm2 = ses_mech.fence();
    let unknown_obs = ObservationReport {
        schema_version: "unleash.automation-observation.v1".to_owned(),
        run_id: "run-mech-1".to_owned(),
        step_activation_id: "mech-act-0".to_owned(),
        observed_revision: 1,
        outcome: ObservationOutcome::Unknown,
        safe_to_continue: false,
        effect_state: EffectState::Unknown,
        reason: "coupure réseau après envoi".to_owned(),
        action_refs: vec!["pay-ref-0".to_owned()],
        assertion_refs: vec!["pre-check".to_owned()],
        log_refs: Vec::new(),
        capture_limits: Vec::new(),
        mandatory_assertions_passed: true,
    };
    assert!(matches!(
        ses_mech.step_block(fm2, unknown_obs),
        Err(AutomationError::UnresolvedEffect { .. })
    ));
    ses_mech
        .reconcile_unknown_effect("pay-ref-0", ReconcileOutcome::ConfirmedSuccess)
        .expect("ConfirmedSuccess sans échec partiel place le bloc en attente de réobservation");
    assert_eq!(ses_mech.next_block_index(), 0);
    assert!(ses_mech.completed_blocks().is_empty());
    let obs_after_reconcile = ses_mech.last_observation().expect("observation conservée");
    assert_eq!(obs_after_reconcile.outcome, ObservationOutcome::Unknown);
    assert!(!obs_after_reconcile.safe_to_continue);
    assert!(matches!(
        ses_mech.state(),
        SupervisionState::SuspendedFailure { block_index: 0, .. }
    ));

    // Réobservation explicite des postconditions scelle mech-0 sans ré-exécuter les actions
    ses_mech
        .reobserve_reconciled_block(fm2, observed_ok("mech-reobs-0", 2, vec![]))
        .expect("réobservation explicite scelle mech-0 sans rejeu");
    assert_eq!(ses_mech.next_block_index(), 1);
    assert_eq!(ses_mech.completed_blocks().len(), 1);
    ses_mech
        .step_block(fm2, observed_ok("mech-act-1", 3, vec![]))
        .expect("seul mech-1 reste à exécuter");
    assert!(matches!(
        ses_mech.state(),
        SupervisionState::Completed {
            blocks_executed: 2,
            total_actions_executed: 3
        }
    ));
}

// T-F019-002 (suite) & T-F019-015 — Évaluation dry-run pure dans unleash-harness (sans effet externe ;
// la parité client GUI/TUI/CLI relève des crates clientes dédiées).
#[test]
fn t_f019_016_harness_dry_run_evaluation_report_digest_and_contradiction_gate() {
    let valid_params = json!({
        "left_source": "exports/left.csv",
        "right_source": "exports/right.csv",
        "join_key": "invoice_id",
        "compare_columns": ["account"],
        "amount_columns": ["amount_minor"],
        "separator": "comma",
        "duplicate_policy": "block",
        "max_items": 100,
        "max_bytes": 65536
    });

    // 1. Évaluation dry-run nominale (zéro effet externe, zéro appel modèle, empreinte déterministe)
    let nominal_req = AutomationEvaluationRequest {
        draft_id: "draft-reconcile-01".to_owned(),
        draft_revision: 1,
        template_id: GuidedTemplateId::ReconcileCsv,
        parameters: valid_params.clone(),
        requested_mode: ExecutionMode::DeterministicReplay,
        requested_model_policy: ModelPolicy::Forbidden,
        expected_compiled_digest: None,
        sample_data: EvaluationSampleData::ReconcileCsv {
            left_csv: b"invoice_id,account,amount_minor\n0012,ACC-1,500\n".to_vec(),
            right_csv: b"invoice_id,account,amount_minor\n0012,ACC-1,500\n".to_vec(),
        },
        claim_check: Some(EvaluationClaimCheck {
            claimed_success: true,
            expected_all_matched: Some(true),
            evaluated_candidate_digest: None,
        }),
    };

    let rep_a = evaluate_automation_draft(&nominal_req).expect("évaluation dry-run");
    let rep_b = evaluate_automation_draft(&nominal_req).expect("évaluation idempotente");
    assert_eq!(rep_a.overall_verdict, VerdictStatus::Pass);
    assert!(rep_a.publish_eligible);
    assert!(rep_a.qualification_only);
    assert_eq!(rep_a.external_effects_count, 0);
    assert_eq!(rep_a.model_dispatch_count, 0);
    assert_eq!(rep_a.compiled_workflow_profile, "unleash.workflow.v1.2");
    assert!(rep_a.verify_digest());
    assert_eq!(rep_a.report_digest, rep_b.report_digest);

    // 2. Contradiction oracle vs claim du générateur -> publication bloquée (T-F019-002)
    let contradicted_req = AutomationEvaluationRequest {
        draft_id: "draft-reconcile-01".to_owned(),
        draft_revision: 2,
        template_id: GuidedTemplateId::ReconcileCsv,
        parameters: valid_params,
        requested_mode: ExecutionMode::DeterministicReplay,
        requested_model_policy: ModelPolicy::Forbidden,
        expected_compiled_digest: rep_a.compiled_workflow_digest,
        sample_data: EvaluationSampleData::ReconcileCsv {
            left_csv: b"invoice_id,account,amount_minor\n0012,ACC-1,500\n".to_vec(),
            right_csv: b"invoice_id,account,amount_minor\n0012,ACC-1,999\n".to_vec(),
        },
        claim_check: Some(EvaluationClaimCheck {
            claimed_success: true,
            expected_all_matched: Some(true),
            evaluated_candidate_digest: Some(Sha256Digest::from_bytes(
                b"old-digest-from-other-draft",
            )),
        }),
    };
    let contradiction_report =
        evaluate_automation_draft(&contradicted_req).expect("rapport de contradiction");
    assert_eq!(contradiction_report.overall_verdict, VerdictStatus::Fail);
    assert!(!contradiction_report.publish_eligible);
    assert_eq!(contradiction_report.external_effects_count, 0);
    assert!(!contradiction_report.contradictions.is_empty());

    // 3. Garde de non-dérive sur v1.2 : un digest attendu différent bloque l'évaluation
    let drift_req = AutomationEvaluationRequest {
        expected_compiled_digest: Some(Sha256Digest::from_bytes(b"tampered-v1.2-digest")),
        ..nominal_req
    };
    let drift_report = evaluate_automation_draft(&drift_req).expect("détection de dérive");
    assert_eq!(drift_report.overall_verdict, VerdictStatus::Fail);
    assert!(!drift_report.publish_eligible);

    // 4. Dry-run v1.2 ReplayRows sans effet externe
    let replay_eval = evaluate_automation_draft(&AutomationEvaluationRequest {
        draft_id: "draft-rows-01".to_owned(),
        draft_revision: 1,
        template_id: GuidedTemplateId::ReplayRows,
        parameters: json!({
            "procedure_id": "fixture.observe-row",
            "procedure_version": 1,
            "data_source": "exports/rows.csv",
            "target_scope": "fixture-records",
            "max_items": 100,
            "batch_size": 2
        }),
        requested_mode: ExecutionMode::DeterministicReplay,
        requested_model_policy: ModelPolicy::Forbidden,
        expected_compiled_digest: None,
        sample_data: EvaluationSampleData::ReplayRows {
            rows_csv: b"row_id,sku\nr1,A\nr2,B\nr3,C\n".to_vec(),
        },
        claim_check: None,
    })
    .expect("dry-run ReplayRows");
    assert_eq!(replay_eval.overall_verdict, VerdictStatus::Pass);
    assert!(replay_eval.publish_eligible);
    assert_eq!(replay_eval.external_effects_count, 0);
    assert_eq!(replay_eval.model_dispatch_count, 0);
    assert!(replay_eval.verify_digest());

    // 5. Paramètre invalide (.claude/) -> échec structuré avec zéro effet externe
    let bad_param_eval = evaluate_automation_draft(&AutomationEvaluationRequest {
        draft_id: "draft-bad-01".to_owned(),
        draft_revision: 1,
        template_id: GuidedTemplateId::ReconcileCsv,
        parameters: json!({
            "left_source": ".claude/brief/invariants.md",
            "right_source": "exports/right.csv",
            "join_key": "invoice_id"
        }),
        requested_mode: ExecutionMode::DeterministicReplay,
        requested_model_policy: ModelPolicy::Forbidden,
        expected_compiled_digest: None,
        sample_data: EvaluationSampleData::None,
        claim_check: None,
    })
    .expect("rapport d'échec structuré");
    assert_eq!(bad_param_eval.overall_verdict, VerdictStatus::Fail);
    assert!(!bad_param_eval.publish_eligible);
    assert_eq!(bad_param_eval.external_effects_count, 0);

    // 6. Dry-run supervisé par blocs avec MechanicalOnly + LeaderReview (0 effet externe, 0 dispatch réel)
    let supervised_blocks = vec![
        BlockSpec {
            block_id: "sup-block-0".to_owned(),
            action_count: 2,
            checkpoint_policy: CheckpointPolicy::MechanicalOnly,
            approval_gate: ApprovalGatePolicy::None,
            declared_corrective_branches: Vec::new(),
            declared_exception_routes: Vec::new(),
        },
        BlockSpec {
            block_id: "sup-block-1".to_owned(),
            action_count: 3,
            checkpoint_policy: CheckpointPolicy::LeaderReview,
            approval_gate: ApprovalGatePolicy::None,
            declared_corrective_branches: Vec::new(),
            declared_exception_routes: Vec::new(),
        },
    ];
    let sup_eval = evaluate_automation_draft(&AutomationEvaluationRequest {
        draft_id: "draft-sup-01".to_owned(),
        draft_revision: 1,
        template_id: GuidedTemplateId::SupervisedReport,
        parameters: json!({
            "data_source": "exports/ledger.csv",
            "report_title": "Rapport trimestriel dry-run",
            "checkpoint_batch_size": 50,
            "max_llm_calls": 1,
            "max_cost_microusd": 1_000_000
        }),
        requested_mode: ExecutionMode::SupervisedBlocks,
        requested_model_policy: ModelPolicy::AllowedBounded,
        expected_compiled_digest: None,
        sample_data: EvaluationSampleData::SupervisedSample {
            blocks: supervised_blocks,
            observations: vec![
                observed_ok("act-0", 1, vec![]),
                observed_ok("act-1", 2, vec![]),
            ],
            decisions: vec![SupervisorDecision::Continue {
                reason: "dry-run validé".to_owned(),
                evidence_bundle_id: "sup-block-1:2".to_owned(),
                observed_revision: 2,
            }],
            budget: SupervisionBudget {
                max_iterations: 4,
                max_supervisor_calls: 1,
                max_escalations: 1,
                max_cost_microusd: 1_000_000,
            },
        },
        claim_check: None,
    })
    .expect("dry-run SupervisedReport");
    assert_eq!(sup_eval.overall_verdict, VerdictStatus::Pass);
    assert!(sup_eval.publish_eligible);
    assert_eq!(sup_eval.external_effects_count, 0);
    assert_eq!(sup_eval.model_dispatch_count, 0);
    assert!(sup_eval.verify_digest());

    // E8 : SupervisedSample vide ou incomplet ou hors budget -> rejeté ; claimed_success:true sur échec -> contradiction
    let bad_sup_eval = evaluate_automation_draft(&AutomationEvaluationRequest {
        draft_id: "draft-sup-empty".to_owned(),
        draft_revision: 1,
        template_id: GuidedTemplateId::SupervisedReport,
        parameters: json!({
            "data_source": "exports/ledger.csv",
            "report_title": "Rapport incomplet",
            "checkpoint_batch_size": 50,
            "max_llm_calls": 1,
            "max_cost_microusd": 1_000_000
        }),
        requested_mode: ExecutionMode::SupervisedBlocks,
        requested_model_policy: ModelPolicy::AllowedBounded,
        expected_compiled_digest: None,
        sample_data: EvaluationSampleData::SupervisedSample {
            blocks: vec![BlockSpec {
                block_id: "sup-block-0".to_owned(),
                action_count: 2,
                checkpoint_policy: CheckpointPolicy::MechanicalOnly,
                approval_gate: ApprovalGatePolicy::None,
                declared_corrective_branches: Vec::new(),
                declared_exception_routes: Vec::new(),
            }],
            observations: Vec::new(),
            decisions: Vec::new(),
            budget: SupervisionBudget {
                max_iterations: 2,
                max_supervisor_calls: 2, // dépasse max_llm_calls=1 du template
                max_escalations: 1,
                max_cost_microusd: 1_000_000,
            },
        },
        claim_check: Some(EvaluationClaimCheck {
            claimed_success: true,
            expected_all_matched: None,
            evaluated_candidate_digest: None,
        }),
    })
    .expect("rapport dry-run échoué");
    assert_eq!(bad_sup_eval.overall_verdict, VerdictStatus::Fail);
    assert!(!bad_sup_eval.publish_eligible);
    assert!(!bad_sup_eval.contradictions.is_empty());

    // R3 : 3 blocs LeaderReview + 3 décisions avec budget.max_supervisor_calls = 1 -> échec
    let over_sup_calls_eval = evaluate_automation_draft(&AutomationEvaluationRequest {
        draft_id: "draft-sup-over-calls".to_owned(),
        draft_revision: 1,
        template_id: GuidedTemplateId::SupervisedReport,
        parameters: json!({
            "data_source": "exports/ledger.csv",
            "report_title": "Trop d'appels superviseur",
            "checkpoint_batch_size": 50,
            "max_llm_calls": 1,
            "max_cost_microusd": 1_000_000
        }),
        requested_mode: ExecutionMode::SupervisedBlocks,
        requested_model_policy: ModelPolicy::AllowedBounded,
        expected_compiled_digest: None,
        sample_data: EvaluationSampleData::SupervisedSample {
            blocks: three_blocks_of_four(),
            observations: vec![
                observed_ok("act-0", 1, vec![]),
                observed_ok("act-1", 2, vec![]),
                observed_ok("act-2", 3, vec![]),
            ],
            decisions: vec![
                SupervisorDecision::Continue {
                    reason: "lot 0".to_owned(),
                    evidence_bundle_id: "block-0:1".to_owned(),
                    observed_revision: 1,
                },
                SupervisorDecision::Continue {
                    reason: "lot 1".to_owned(),
                    evidence_bundle_id: "block-1:2".to_owned(),
                    observed_revision: 2,
                },
                SupervisorDecision::Continue {
                    reason: "lot 2".to_owned(),
                    evidence_bundle_id: "block-2:3".to_owned(),
                    observed_revision: 3,
                },
            ],
            budget: SupervisionBudget {
                max_iterations: 6,
                max_supervisor_calls: 1,
                max_escalations: 1,
                max_cost_microusd: 1_000_000,
            },
        },
        claim_check: None,
    })
    .expect("rapport dry-run hors plafond d'appels");
    assert_eq!(over_sup_calls_eval.overall_verdict, VerdictStatus::Fail);
    assert!(!over_sup_calls_eval.publish_eligible);
    assert!(over_sup_calls_eval.checks.iter().any(|c| {
        c.check_id == "dry_run_execution"
            && c.status == VerdictStatus::Fail
            && c.reason_code.as_deref() == Some("SUPERVISION_BUDGET_EXHAUSTED")
    }));

    // R3 : max_iterations > compiled.definition.budget().max_step_activations() (11 > 10) -> rejeté
    let over_iters_eval = evaluate_automation_draft(&AutomationEvaluationRequest {
        draft_id: "draft-sup-over-iters".to_owned(),
        draft_revision: 1,
        template_id: GuidedTemplateId::SupervisedReport,
        parameters: json!({
            "data_source": "exports/ledger.csv",
            "report_title": "Trop d'itérations",
            "checkpoint_batch_size": 50,
            "max_llm_calls": 1,
            "max_cost_microusd": 1_000_000
        }),
        requested_mode: ExecutionMode::SupervisedBlocks,
        requested_model_policy: ModelPolicy::AllowedBounded,
        expected_compiled_digest: None,
        sample_data: EvaluationSampleData::SupervisedSample {
            blocks: vec![BlockSpec {
                block_id: "block-0".to_owned(),
                action_count: 1,
                checkpoint_policy: CheckpointPolicy::LeaderReview,
                approval_gate: ApprovalGatePolicy::None,
                declared_corrective_branches: Vec::new(),
                declared_exception_routes: Vec::new(),
            }],
            observations: vec![observed_ok("act-0", 1, vec![])],
            decisions: vec![SupervisorDecision::Continue {
                reason: "ok".to_owned(),
                evidence_bundle_id: "block-0:1".to_owned(),
                observed_revision: 1,
            }],
            budget: SupervisionBudget {
                max_iterations: 11,
                max_supervisor_calls: 1,
                max_escalations: 1,
                max_cost_microusd: 1_000_000,
            },
        },
        claim_check: None,
    })
    .expect("rapport dry-run hors max_step_activations");
    assert_eq!(over_iters_eval.overall_verdict, VerdictStatus::Fail);
    assert!(!over_iters_eval.publish_eligible);

    // R6 : ExecutionMode::AgentWorkflow est utilisable pour conception interne uniquement,
    // jamais publish_eligible et explicitement refusé pour PublishAutomationVersion.
    let agent_wf_req = AutomationEvaluationRequest {
        draft_id: "draft-agent-learn".to_owned(),
        draft_revision: 1,
        template_id: GuidedTemplateId::LearnBrowser,
        parameters: json!({
            "target_origin": "https://fixture.example.test",
            "objective": "Capturer la séquence panier",
            "sample_data_source": "exports/panier.csv",
            "max_cost_microusd": 1_500_000
        }),
        requested_mode: ExecutionMode::AgentWorkflow,
        requested_model_policy: ModelPolicy::AllowedBounded,
        expected_compiled_digest: None,
        sample_data: EvaluationSampleData::None,
        claim_check: None,
    };
    let agent_eval = evaluate_automation_draft(&agent_wf_req).expect("évaluation design OK");
    assert!(!agent_eval.publish_eligible);
    assert!(
        !agent_eval
            .summary
            .next_actions
            .iter()
            .any(|act| act == "PublishAutomationVersion")
    );
    assert!(matches!(
        evaluate_automation_for_publication(&agent_wf_req),
        Err(AutomationError::ModePolicyMismatch { .. })
    ));
}

// T-F019-004 & T-F019-012 / REQ-AUTO-004, REQ-AUTO-012 — Reprise sur checkpoint sérialisable,
// non-réexécution des blocs validés, nouveau fence, refus substitution v2/CSV
#[test]
fn t_f019_012_checkpoint_resume_without_reexecuting_blocks_and_new_fence() {
    let wf_v1 = Sha256Digest::from_bytes(b"workflow-v1-pinned");
    let wf_v2 = Sha256Digest::from_bytes(b"workflow-v2-newer");
    let csv_v1 = Sha256Digest::from_bytes(b"csv-rev-1");
    let csv_v2 = Sha256Digest::from_bytes(b"csv-rev-2");

    let mut session = SupervisionSession::new(
        ExecutionMode::SupervisedBlocks,
        ModelPolicy::AllowedBounded,
        "demo.supervised.report".to_owned(),
        1,
        wf_v1,
        csv_v1,
        three_blocks_of_four(),
        SupervisionBudget {
            max_iterations: 6,
            max_supervisor_calls: 3,
            max_escalations: 1,
            max_cost_microusd: 1_000_000,
        },
    )
    .expect("session");

    let old_fence = session.fence();
    // Exécuter bloc 0 et bloc 1 puis checkpoint avant crash
    for (idx, rev) in [(0, 1_u64), (1, 2_u64)] {
        session
            .step_block(old_fence, observed_ok(&format!("act-{idx}"), rev, vec![]))
            .expect("bloc exécuté");
        session
            .apply_supervisor_decision(
                old_fence,
                SupervisorDecision::Continue {
                    reason: "ok".to_owned(),
                    evidence_bundle_id: format!("block-{idx}:{rev}"),
                    observed_revision: rev,
                },
            )
            .expect("décision appliquée");
    }

    let checkpoint = session.to_checkpoint().expect("checkpoint sérialisable");
    let serialized = serde_json::to_vec(&checkpoint).expect("sérialisation checkpoint");
    let restored_cp: SupervisionCheckpoint =
        serde_json::from_slice(&serialized).expect("désérialisation fermée checkpoint");
    assert_eq!(restored_cp.next_block_index, 2);
    assert_eq!(restored_cp.completed_blocks.len(), 2);

    // T-F019-004 : reprise avec v2 ou nouveau CSV refusée (aucune substitution en vol)
    assert!(matches!(
        SupervisionSession::resume_from_checkpoint(
            restored_cp.clone(),
            three_blocks_of_four(),
            SupervisionBudget {
                max_iterations: 6,
                max_supervisor_calls: 3,
                max_escalations: 1,
                max_cost_microusd: 1_000_000,
            },
            wf_v2,
            csv_v1,
        ),
        Err(AutomationError::StaleEvidence { .. })
    ));
    assert!(matches!(
        SupervisionSession::resume_from_checkpoint(
            restored_cp.clone(),
            three_blocks_of_four(),
            SupervisionBudget {
                max_iterations: 6,
                max_supervisor_calls: 3,
                max_escalations: 1,
                max_cost_microusd: 1_000_000,
            },
            wf_v1,
            csv_v2,
        ),
        Err(AutomationError::StaleEvidence { .. })
    ));

    // E3 : mutation des blocs ou hausse de budget à la reprise strictement refusées
    let mut mutated_blocks = three_blocks_of_four();
    mutated_blocks[2].action_count = 99;
    assert!(matches!(
        SupervisionSession::resume_from_checkpoint(
            restored_cp.clone(),
            mutated_blocks,
            SupervisionBudget {
                max_iterations: 6,
                max_supervisor_calls: 3,
                max_escalations: 1,
                max_cost_microusd: 1_000_000,
            },
            wf_v1,
            csv_v1,
        ),
        Err(AutomationError::StaleEvidence { .. })
    ));
    assert!(matches!(
        SupervisionSession::resume_from_checkpoint(
            restored_cp.clone(),
            three_blocks_of_four(),
            SupervisionBudget {
                max_iterations: 6,
                max_supervisor_calls: 99,
                max_escalations: 1,
                max_cost_microusd: 1_000_000,
            },
            wf_v1,
            csv_v1,
        ),
        Err(AutomationError::StaleEvidence { .. })
    ));
    assert_eq!(restored_cp.budget.max_supervisor_calls, 3);
    assert_ne!(restored_cp.blocks_digest, Sha256Digest::from_bytes(b""));

    // Reprise conforme sur v1/csv_v1 : nouveau fence, bloc 2 exécuté sans rejouer 0 ni 1.
    let mut resumed = SupervisionSession::resume_from_checkpoint(
        restored_cp,
        three_blocks_of_four(),
        SupervisionBudget {
            max_iterations: 6,
            max_supervisor_calls: 3,
            max_escalations: 1,
            max_cost_microusd: 1_000_000,
        },
        wf_v1,
        csv_v1,
    )
    .expect("reprise conforme");
    let new_fence = resumed.fence();
    assert!(new_fence > old_fence);

    // L'ancien worker au vieux fence est rejeté.
    assert!(matches!(
        resumed.step_block(old_fence, observed_ok("stale", 3, vec![])),
        Err(AutomationError::StaleEvidence { .. })
    ));

    resumed
        .step_block(new_fence, observed_ok("act-2", 3, vec![]))
        .expect("seul le bloc 2 est exécuté");
    resumed
        .apply_supervisor_decision(
            new_fence,
            SupervisorDecision::Continue {
                reason: "ok".to_owned(),
                evidence_bundle_id: "block-2:3".to_owned(),
                observed_revision: 3,
            },
        )
        .expect("bloc 2 clos");
    assert!(matches!(
        resumed.state(),
        SupervisionState::Completed {
            blocks_executed: 3,
            total_actions_executed: 12
        }
    ));

    // R2 : bloc MechanicalOnly avec 2 effets inconnus : 1 ConfirmedSuccess + 1 ConfirmedFailureNoEffect
    // NE DOIT PAS sceller le bloc ni promouvoir Unknown -> Observed + safe_to_continue=true.
    let mixed_block = vec![BlockSpec {
        block_id: "mech-mixed".to_owned(),
        action_count: 2,
        checkpoint_policy: CheckpointPolicy::MechanicalOnly,
        approval_gate: ApprovalGatePolicy::None,
        declared_corrective_branches: Vec::new(),
        declared_exception_routes: Vec::new(),
    }];
    let mut ses_mixed = SupervisionSession::new(
        ExecutionMode::SupervisedBlocks,
        ModelPolicy::AllowedBounded,
        "demo.supervised.report".to_owned(),
        1,
        wf_v1,
        csv_v1,
        mixed_block,
        SupervisionBudget {
            max_iterations: 4,
            max_supervisor_calls: 1,
            max_escalations: 1,
            max_cost_microusd: 1_000_000,
        },
    )
    .expect("session mixte");
    let f_mixed = ses_mixed.fence();
    let mixed_unknown_obs = ObservationReport {
        schema_version: "unleash.automation-observation.v1".to_owned(),
        run_id: "run-mixed-1".to_owned(),
        step_activation_id: "act-mixed".to_owned(),
        observed_revision: 1,
        outcome: ObservationOutcome::Unknown,
        safe_to_continue: false,
        effect_state: EffectState::Unknown,
        reason: "perte de reçu sur 2 effets".to_owned(),
        action_refs: vec!["fx-1".to_owned(), "fx-2".to_owned()],
        assertion_refs: vec!["pre-check".to_owned()],
        log_refs: Vec::new(),
        capture_limits: Vec::new(),
        mandatory_assertions_passed: true,
    };
    assert!(matches!(
        ses_mixed.step_block(f_mixed, mixed_unknown_obs),
        Err(AutomationError::UnresolvedEffect { .. })
    ));
    ses_mixed
        .reconcile_unknown_effect("fx-1", ReconcileOutcome::ConfirmedSuccess)
        .expect("premier effet réconcilié ConfirmedSuccess");
    assert!(matches!(
        ses_mixed.state(),
        SupervisionState::SuspendedUnknownEffect { .. }
    ));
    ses_mixed
        .reconcile_unknown_effect("fx-2", ReconcileOutcome::ConfirmedFailureNoEffect)
        .expect("second effet réconcilié ConfirmedFailureNoEffect");

    assert!(
        ses_mixed.completed_blocks().is_empty(),
        "aucun scellement permis sur échec partiel après réconciliation"
    );
    assert_eq!(ses_mixed.next_block_index(), 0);
    let last_obs = ses_mixed
        .last_observation()
        .expect("dernière observation conservée");
    assert_eq!(last_obs.outcome, ObservationOutcome::Unknown);
    assert!(!last_obs.safe_to_continue);
    assert!(matches!(
        ses_mixed.state(),
        SupervisionState::SuspendedFailure { block_index: 0, .. }
    ));
    let mixed_cp = ses_mixed
        .to_checkpoint()
        .expect("checkpoint mixte sérialisable");
    assert!(mixed_cp.any_confirmed_success_in_block);
    assert!(mixed_cp.any_confirmed_failure_in_block);
    assert!(mixed_cp.verify_integrity());

    // Lorsque TOUS les effets d'un bloc sont ConfirmedFailureNoEffect (0 succès), retour propre Ready.
    let mut ses_clean_fail = SupervisionSession::new(
        ExecutionMode::SupervisedBlocks,
        ModelPolicy::AllowedBounded,
        "demo.supervised.report".to_owned(),
        1,
        wf_v1,
        csv_v1,
        vec![BlockSpec {
            block_id: "mech-rollback".to_owned(),
            action_count: 1,
            checkpoint_policy: CheckpointPolicy::MechanicalOnly,
            approval_gate: ApprovalGatePolicy::None,
            declared_corrective_branches: Vec::new(),
            declared_exception_routes: Vec::new(),
        }],
        SupervisionBudget {
            max_iterations: 4,
            max_supervisor_calls: 1,
            max_escalations: 1,
            max_cost_microusd: 1_000_000,
        },
    )
    .expect("session fail clean");
    let fc = ses_clean_fail.fence();
    assert!(matches!(
        ses_clean_fail.step_block(
            fc,
            ObservationReport {
                schema_version: "unleash.automation-observation.v1".to_owned(),
                run_id: "run-clean-fail".to_owned(),
                step_activation_id: "act-clean-fail".to_owned(),
                observed_revision: 1,
                outcome: ObservationOutcome::Unknown,
                safe_to_continue: false,
                effect_state: EffectState::Unknown,
                reason: "connexion coupée avant émission".to_owned(),
                action_refs: vec!["fx-none".to_owned()],
                assertion_refs: Vec::new(),
                log_refs: Vec::new(),
                capture_limits: Vec::new(),
                mandatory_assertions_passed: true,
            },
        ),
        Err(AutomationError::UnresolvedEffect { .. })
    ));
    ses_clean_fail
        .reconcile_unknown_effect("fx-none", ReconcileOutcome::ConfirmedFailureNoEffect)
        .expect("ConfirmedFailureNoEffect ramène à Ready");
    assert_eq!(*ses_clean_fail.state(), SupervisionState::Ready);
}

// T-F019-004 (digest pinning) — Empreintes exactes et absence de substitution silencieux
#[test]
fn t_f019_004_pinned_versions_digests_and_non_drift_on_resume() {
    let wf_v1 = Sha256Digest::from_bytes(b"wf-pinned-1");
    let data_v1 = Sha256Digest::from_bytes(b"data-pinned-1");
    let session = SupervisionSession::new(
        ExecutionMode::SupervisedBlocks,
        ModelPolicy::AllowedBounded,
        "demo.supervised.report".to_owned(),
        1,
        wf_v1,
        data_v1,
        three_blocks_of_four(),
        SupervisionBudget {
            max_iterations: 6,
            max_supervisor_calls: 3,
            max_escalations: 1,
            max_cost_microusd: 1_000_000,
        },
    )
    .expect("session");

    let mut tampered = session.to_checkpoint().expect("cp");
    tampered.next_block_index = 2;
    assert!(!tampered.verify_integrity());
    assert!(matches!(
        SupervisionSession::resume_from_checkpoint(
            tampered,
            three_blocks_of_four(),
            SupervisionBudget {
                max_iterations: 6,
                max_supervisor_calls: 3,
                max_escalations: 1,
                max_cost_microusd: 1_000_000,
            },
            wf_v1,
            data_v1,
        ),
        Err(AutomationError::StaleEvidence { .. })
    ));

    // E3 : fence == u64::MAX et next_block_index != completed_blocks.len() refusés à la reprise
    let sign_cp = |cp: &mut SupervisionCheckpoint| {
        let mut obj = serde_json::to_value(&*cp)
            .expect("json")
            .as_object()
            .cloned()
            .expect("object");
        let _ = obj.remove("checkpoint_digest");
        let digest = Sha256Digest::from_bytes(&serde_jcs::to_vec(&obj).expect("jcs"));
        cp.checkpoint_digest = digest;
    };

    let mut max_fence_cp = session.to_checkpoint().expect("cp max fence");
    max_fence_cp.fence = u64::MAX;
    sign_cp(&mut max_fence_cp);
    assert!(matches!(
        SupervisionSession::resume_from_checkpoint(
            max_fence_cp,
            three_blocks_of_four(),
            SupervisionBudget {
                max_iterations: 6,
                max_supervisor_calls: 3,
                max_escalations: 1,
                max_cost_microusd: 1_000_000,
            },
            wf_v1,
            data_v1,
        ),
        Err(AutomationError::StaleEvidence { .. })
    ));

    let mut bad_idx_cp = session.to_checkpoint().expect("cp bad idx");
    bad_idx_cp.next_block_index = 2;
    sign_cp(&mut bad_idx_cp);
    assert!(matches!(
        SupervisionSession::resume_from_checkpoint(
            bad_idx_cp,
            three_blocks_of_four(),
            SupervisionBudget {
                max_iterations: 6,
                max_supervisor_calls: 3,
                max_escalations: 1,
                max_cost_microusd: 1_000_000,
            },
            wf_v1,
            data_v1,
        ),
        Err(AutomationError::ContractViolation { .. })
    ));
}

// T-F019-013 / AC-F019-013 / REQ-AUTO-013 — Réparation séparée sous mandat, v1 intact
#[test]
fn t_f019_013_repair_mandate_isolation_keeps_pinned_v1_run_immutable() {
    let v1_digest = Sha256Digest::from_bytes(b"artifact-v1");
    let no_mandate = RepairJobSpec {
        source_workflow_id: "demo.supervised.report".to_owned(),
        source_version: 1,
        source_digest: v1_digest,
        incident_ref: "inc-drift-1".to_owned(),
        repair_draft_id: "draft-repair-1".to_owned(),
        new_cost_microusd: 500_000,
        mandate: RepairMandate::None,
    };
    assert!(matches!(
        authorize_repair_job(&no_mandate),
        Err(AutomationError::PermissionDenied { .. })
    ));

    let preauthorized = RepairJobSpec {
        mandate: RepairMandate::PreauthorizedBounded {
            policy_id: "policy.repair.v1".to_owned(),
            max_cost_microusd: 1_000_000,
        },
        ..no_mandate.clone()
    };
    let plan = authorize_repair_job(&preauthorized).expect("réparation préautorisée");
    assert_eq!(plan.source_version, 1);
    assert_eq!(plan.target_draft_version, 2);
    assert_eq!(plan.source_digest, v1_digest);

    let over_budget = RepairJobSpec {
        new_cost_microusd: 2_000_000,
        ..preauthorized
    };
    assert!(matches!(
        authorize_repair_job(&over_budget),
        Err(AutomationError::SupervisionBudgetExhausted { .. })
    ));
}

// T-F019-015 / AC-F019-015 / REQ-AUTO-015 — Rapport déterministe sans rédacteur LLM
#[test]
fn t_f019_015_deterministic_report_and_evaluation_digest_without_llm_writer() {
    let mut spy = SpyModelPort::new();
    let mut gate = ModelDispatchGate::forbidden(&mut spy);
    let left = b"invoice_id,amount_minor\n0001,100\n0002,200\n";
    let right = b"invoice_id,amount_minor\n0001,100\n0002,250\n";
    let cfg = ReconcileCsvConfig {
        left_profile: CsvParseProfile::default(),
        right_profile: CsvParseProfile::default(),
        join_key: "invoice_id".to_owned(),
        compare_columns: Vec::new(),
        amount_columns: vec!["amount_minor".to_owned()],
        duplicate_policy: DuplicateKeyPolicy::Block,
        max_items: 100,
        max_bytes: 65536,
        max_steps: 1000,
    };
    let report = execute_reconcile_csv(left, right, &cfg, &mut gate).expect("rapport");
    let rebuilt = execute_reconcile_csv(left, right, &cfg, &mut gate).expect("reconstruction");
    assert_eq!(report.report_digest, rebuilt.report_digest);
    assert!(report.verify_digest());
    assert_eq!(gate.dispatch_count(), 0);
    assert!(spy.calls.is_empty());
}

// T-F019-017 / AC-F019-017 / REQ-AUTO-017 — Challenge humain, AcceptStep et réobservation identité
#[test]
fn t_f019_017_human_intervention_wait_and_identity_reobservation_before_resume() {
    let wf_digest = Sha256Digest::from_bytes(b"wf-auth");
    let data_digest = Sha256Digest::from_bytes(b"data-auth");
    let mut blocks = three_blocks_of_four();
    blocks[0].approval_gate = ApprovalGatePolicy::RequiredBeforeBlock {
        gate_id: "gate-confirm-0".to_owned(),
        reason: "confirmation initiale requise".to_owned(),
    };
    let mut session = SupervisionSession::new(
        ExecutionMode::SupervisedBlocks,
        ModelPolicy::AllowedBounded,
        "demo.supervised.report".to_owned(),
        1,
        wf_digest,
        data_digest,
        blocks,
        SupervisionBudget {
            max_iterations: 6,
            max_supervisor_calls: 3,
            max_escalations: 1,
            max_cost_microusd: 1_000_000,
        },
    )
    .expect("session");
    let fence = session.fence();

    // Garde ApprovalGate bloque avant exécution du bloc 0
    assert!(matches!(
        session.step_block(fence, observed_ok("b0", 1, vec![])),
        Err(AutomationError::HumanStepRequired { .. })
    ));
    session
        .grant_approval(ApprovalDecision {
            gate_id: "gate-confirm-0".to_owned(),
            actor_id: "user-1".to_owned(),
            approved: true,
            reason: "mandat confirmé".to_owned(),
        })
        .expect("approbation enregistrée");

    // Expiration session / MFA en cours de route -> WaitingHumanEvidence
    session
        .raise_human_challenge(HumanChallenge {
            reason: "MFA expirée".to_owned(),
            expected_account: "acct@fixture.test".to_owned(),
        })
        .expect("challenge enregistré");
    assert!(matches!(
        session.state(),
        SupervisionState::WaitingHumanEvidence {
            intervention_declared_done: false,
            ..
        }
    ));

    // AcceptStep seul déclare la fin d'intervention sans lever le blocage !
    session
        .accept_step_intervention_done()
        .expect("AcceptStep enregistré");
    assert!(matches!(
        session.state(),
        SupervisionState::WaitingHumanEvidence {
            intervention_declared_done: true,
            ..
        }
    ));
    assert!(matches!(
        session.step_block(fence, observed_ok("b0", 1, vec![])),
        Err(AutomationError::HumanStepRequired { .. })
    ));

    // Réobservation avec un autre compte => AccountMismatch, toujours bloqué
    let wrong_acct = session.complete_human_reobservation(HumanReobservation {
        observed_account: "other@fixture.test".to_owned(),
        mandate_valid: true,
        preconditions_met: true,
    });
    assert!(matches!(
        wrong_acct,
        Err(AutomationError::AccountMismatch { .. })
    ));

    // Réobservation conforme => Ready, le bloc 0 peut s'exécuter
    session
        .complete_human_reobservation(HumanReobservation {
            observed_account: "acct@fixture.test".to_owned(),
            mandate_valid: true,
            preconditions_met: true,
        })
        .expect("réobservation conforme");
    session
        .step_block(fence, observed_ok("b0", 1, vec![]))
        .expect("bloc 0 débloqué après réobservation");
}

// T-F019-018 / AC-F019-018 / REQ-AUTO-018 — Dépréciation, révocation, purge sans repli latest
#[test]
fn t_f019_018_deprecated_and_revoked_version_blocks_without_latest_fallback() {
    check_artifact_eligibility(&ArtifactRegistryStatus::Published, true).expect("publié OK");
    check_artifact_eligibility(&ArtifactRegistryStatus::Published, false)
        .expect("publié reprise OK");

    let dep = ArtifactRegistryStatus::Deprecated {
        reason: "remplacée par v2".to_owned(),
    };
    assert!(matches!(
        check_artifact_eligibility(&dep, true),
        Err(AutomationError::VersionRevokedOrDeprecated { .. })
    ));
    check_artifact_eligibility(&dep, false).expect("run épinglé continue sur version dépréciée");

    let rev = ArtifactRegistryStatus::Revoked {
        reason: "faille de sécurité".to_owned(),
    };
    assert!(matches!(
        check_artifact_eligibility(&rev, true),
        Err(AutomationError::VersionRevokedOrDeprecated { .. })
    ));
    assert!(matches!(
        check_artifact_eligibility(&rev, false),
        Err(AutomationError::VersionRevokedOrDeprecated { .. })
    ));

    let purged = ArtifactRegistryStatus::Purged {
        missing_object_ref: "sha256:0000".to_owned(),
    };
    assert!(matches!(
        check_artifact_eligibility(&purged, false),
        Err(AutomationError::BundleUnavailable { .. })
    ));
}

#[derive(Default)]
struct RecordingReplayPort {
    calls: Vec<(String, usize, String)>,
    batch_calls: Vec<(String, usize, usize, bool)>,
    batch_completions: Vec<(String, usize, usize, bool)>,
    unknown_on_step: Option<String>,
    business_mismatch_mutated_on_step: Option<String>,
    ambiguous_mutated_on_step: Option<String>,
    missing_clean_on_step: Option<String>,
    human_step_on_step: Option<String>,
    unknown_on_batch_step: Option<String>,
    fail_batch_once_unknown: bool,
}

impl ReplayActionPort for RecordingReplayPort {
    fn execute_item(
        &mut self,
        step_id: &str,
        index: usize,
        _item: &Value,
        scope_key: &str,
    ) -> Result<ActionInvocationOutcome, AutomationError> {
        self.calls
            .push((step_id.to_owned(), index, scope_key.to_owned()));
        if self.human_step_on_step.as_deref() == Some(step_id) {
            return Err(AutomationError::HumanStepRequired {
                reason: "approval required".to_owned(),
            });
        }
        if self.missing_clean_on_step.as_deref() == Some(step_id) {
            return Ok(ActionInvocationOutcome {
                target: TargetObservation::Missing,
                effect: EffectStatus::Succeeded,
                mutation_count: 0,
            });
        }
        if self.ambiguous_mutated_on_step.as_deref() == Some(step_id) {
            return Ok(ActionInvocationOutcome {
                target: TargetObservation::Ambiguous { candidate_count: 2 },
                effect: EffectStatus::Succeeded,
                mutation_count: 1,
            });
        }
        if self.business_mismatch_mutated_on_step.as_deref() == Some(step_id) {
            return Ok(ActionInvocationOutcome {
                target: TargetObservation::UniqueMatch {
                    target_id: format!("target-{step_id}-{index}"),
                    business_identity: format!("biz-{index}"),
                },
                effect: EffectStatus::BusinessMismatch {
                    detail: "post-mutation mismatch".to_owned(),
                },
                mutation_count: 1,
            });
        }
        if self.unknown_on_step.as_deref() == Some(step_id) {
            return Ok(ActionInvocationOutcome {
                target: TargetObservation::UniqueMatch {
                    target_id: format!("target-{step_id}-{index}"),
                    business_identity: format!("biz-{index}"),
                },
                effect: EffectStatus::Unknown {
                    effect_key: format!("logical-{step_id}-{index}"),
                },
                mutation_count: 1,
            });
        }
        Ok(ActionInvocationOutcome {
            target: TargetObservation::UniqueMatch {
                target_id: format!("target-{step_id}-{index}"),
                business_identity: format!("biz-{index}"),
            },
            effect: EffectStatus::Succeeded,
            mutation_count: 1,
        })
    }

    fn execute_batch_hook(
        &mut self,
        step_id: &str,
        batch: &unleash_harness::engine::automation::replay::BatchSummary,
    ) -> Result<(), AutomationError> {
        self.batch_calls.push((
            step_id.to_owned(),
            batch.start_index,
            batch.end_exclusive,
            batch.is_last,
        ));
        if self.unknown_on_batch_step.as_deref() == Some(step_id) || self.fail_batch_once_unknown {
            self.fail_batch_once_unknown = false;
            return Err(AutomationError::UnresolvedEffect {
                effect_key: format!("logical-batch-{step_id}-{}", batch.start_index),
            });
        }
        Ok(())
    }

    fn on_for_each_batch_completed(
        &mut self,
        loop_id: &str,
        batch: &unleash_harness::engine::automation::replay::BatchSummary,
    ) -> Result<(), AutomationError> {
        self.batch_completions.push((
            loop_id.to_owned(),
            batch.start_index,
            batch.end_exclusive,
            batch.is_last,
        ));
        Ok(())
    }
}

fn action_json(id: &str, op: &str, scope: &str) -> Value {
    json!({
        "id": id,
        "kind": "action",
        "operation": { "id": op, "version": 1 },
        "contract_profile": { "id": "fixture.observation", "version": 1 },
        "scope_key": scope,
        "inputs": {},
        "timeout_seconds": 30,
        "max_attempts": 1,
        "retry_policy": "never"
    })
}

fn replay_v1_2_workflow(wf_id: &str, max_steps: u64, body: &Value, completion_path: &str) -> Value {
    json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": wf_id,
        "version": 1,
        "name": "Replay composite AST",
        "description": "Tests AUTO-02/AUTO-04",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 300,
            "max_step_activations": max_steps,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": body,
        "completion": {
            "success_when": {
                "op": "exists",
                "path": completion_path
            }
        }
    })
}

// T-F019-AUTO02 — Composite ASTs inside body / after_batch and nested for_each in wrappers.
#[test]
fn t_auto02_for_each_composite_ast_and_nested_wrappers() {
    let budget = ReplayExecutionBudget::default();
    let mut null_model = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null_model);

    // 1. for_each body = sequence([first-row, second-row]), composite after_batch = sequence([hook-1, hook-2])
    let seq_doc = replay_v1_2_workflow(
        "fixture.auto02-seq",
        50,
        &json!({
            "id": "rows",
            "kind": "for_each",
            "items": { "source": "path", "path": "/input/rows" },
            "max_items": 5,
            "batch_size": 2,
            "body": {
                "id": "row-sequence",
                "kind": "sequence",
                "steps": [
                    action_json("first-row", "fixture.observe-row", "scope-first"),
                    action_json("second-row", "fixture.observe-row", "scope-second"),
                ]
            },
            "after_batch": {
                "id": "batch-seq",
                "kind": "sequence",
                "steps": [
                    action_json("hook-1", "fixture.record-batch", "scope-batch-1"),
                    action_json("hook-2", "fixture.record-batch", "scope-batch-2"),
                ]
            }
        }),
        "/results/rows/outputs/all_items_completed",
    );
    let seq_bytes = serde_json::to_vec(&seq_doc).unwrap();
    assert_valid_v1_2_schema(&seq_bytes);
    let seq_def = decode(&seq_bytes).unwrap();
    let mut port = RecordingReplayPort::default();
    let mut barrier = EffectBarrierRegistry::default();
    let items = vec![json!({"id": "r1"}), json!({"id": "r2"})];
    let res = execute_for_each_replay(
        &seq_def,
        &items,
        &budget,
        &mut port,
        &mut gate,
        &mut barrier,
    )
    .expect("composite body & after_batch sequence succeed");
    assert!(res.all_items_completed);
    assert_eq!(res.completed_count, 2);
    assert_eq!(
        port.calls,
        vec![
            ("first-row".to_owned(), 0, "scope-first".to_owned()),
            ("second-row".to_owned(), 0, "scope-second".to_owned()),
            ("first-row".to_owned(), 1, "scope-first".to_owned()),
            ("second-row".to_owned(), 1, "scope-second".to_owned()),
        ]
    );
    assert_eq!(
        port.batch_calls,
        vec![
            ("hook-1".to_owned(), 0, 2, true),
            ("hook-2".to_owned(), 0, 2, true),
        ]
    );

    // 2. Partial failure (second-row unknown) blocks item completion & skips already-confirmed first-row on resume
    let mut partial_port = RecordingReplayPort {
        unknown_on_step: Some("second-row".to_owned()),
        ..Default::default()
    };
    let mut partial_barrier = EffectBarrierRegistry::default();
    let err = execute_for_each_replay(
        &seq_def,
        &[json!({"id": "r1"})],
        &budget,
        &mut partial_port,
        &mut gate,
        &mut partial_barrier,
    )
    .expect_err("second-row unknown blocks completion");
    assert_eq!(err.reason_code(), "UNRESOLVED_EFFECT");
    assert!(partial_port.batch_calls.is_empty());

    // Without reconciling, retry is blocked BEFORE calling any leaf action again
    let mut blocked_port = RecordingReplayPort::default();
    let blocked = execute_for_each_replay(
        &seq_def,
        &[json!({"id": "r1"})],
        &budget,
        &mut blocked_port,
        &mut gate,
        &mut partial_barrier,
    )
    .expect_err("blocked before calling leaves");
    assert_eq!(blocked.reason_code(), "UNRESOLVED_EFFECT");
    assert!(blocked_port.calls.is_empty());

    // After explicit reconciliation, resume executes ONLY second-row (first-row is ObservedSuccess)
    partial_barrier
        .reconcile(
            "logical-second-row-0",
            ReconcileOutcome::ConfirmedFailureNoEffect,
        )
        .unwrap();
    let mut resumed_port = RecordingReplayPort::default();
    let resumed = execute_for_each_replay(
        &seq_def,
        &[json!({"id": "r1"})],
        &budget,
        &mut resumed_port,
        &mut gate,
        &mut partial_barrier,
    )
    .expect("resume skips confirmed first-row and finishes second-row");
    assert_eq!(resumed.completed_count, 1);
    assert_eq!(
        resumed_port.calls,
        vec![("second-row".to_owned(), 0, "scope-second".to_owned())]
    );

    // 3. choice + parallel inside body
    let choice_par_doc = replay_v1_2_workflow(
        "fixture.auto02-choice-par",
        50,
        &json!({
            "id": "rows",
            "kind": "for_each",
            "items": { "source": "path", "path": "/input/rows" },
            "max_items": 5,
            "batch_size": 5,
            "body": {
                "id": "route-choice",
                "kind": "choice",
                "cases": [
                    {
                        "when": {
                            "op": "eq",
                            "path": "/items/rows/value/kind",
                            "value": "parallel"
                        },
                        "then": {
                            "id": "fanout",
                            "kind": "parallel",
                            "join": "all",
                            "branches": [
                                action_json("par-a", "fixture.observe-row", "s-a"),
                                action_json("par-b", "fixture.observe-row", "s-b"),
                            ]
                        }
                    }
                ],
                "otherwise": action_json("fallback-leaf", "fixture.observe-row", "s-def")
            }
        }),
        "/results/rows/outputs/all_items_completed",
    );
    let cp_def = decode(&serde_json::to_vec(&choice_par_doc).unwrap()).unwrap();
    let mut cp_port = RecordingReplayPort::default();
    let mut cp_barrier = EffectBarrierRegistry::default();
    let cp_res = execute_for_each_replay(
        &cp_def,
        &[json!({"kind": "parallel"}), json!({"kind": "other"})],
        &budget,
        &mut cp_port,
        &mut gate,
        &mut cp_barrier,
    )
    .expect("choice + parallel");
    assert_eq!(cp_res.completed_count, 2);
    assert_eq!(
        cp_port.calls,
        vec![
            ("par-a".to_owned(), 0, "s-a".to_owned()),
            ("par-b".to_owned(), 0, "s-b".to_owned()),
            ("fallback-leaf".to_owned(), 1, "s-def".to_owned()),
        ]
    );

    // 4. Legal for_each nested inside an outer sequence wrapper (no longer refused!)
    let wrapped_doc = replay_v1_2_workflow(
        "fixture.auto02-wrapped",
        50,
        &json!({
            "id": "outer-seq",
            "kind": "sequence",
            "steps": [
                action_json("pre-step", "fixture.observe-row", "scope-pre"),
                {
                    "id": "inner-loop",
                    "kind": "for_each",
                    "items": { "source": "path", "path": "/input/rows" },
                    "max_items": 5,
                    "batch_size": 2,
                    "body": action_json("row-leaf", "fixture.observe-row", "scope-row")
                },
                action_json("post-step", "fixture.record-batch", "scope-post")
            ]
        }),
        "/results/outer-seq/outputs",
    );
    let wrapped_def = decode(&serde_json::to_vec(&wrapped_doc).unwrap()).unwrap();
    let mut wrapped_port = RecordingReplayPort::default();
    let mut wrapped_barrier = EffectBarrierRegistry::default();
    let wrapped_res = execute_for_each_replay(
        &wrapped_def,
        &[json!({"id": 1}), json!({"id": 2})],
        &budget,
        &mut wrapped_port,
        &mut gate,
        &mut wrapped_barrier,
    )
    .expect("for_each nested in sequence executes all leaves cleanly");
    assert_eq!(wrapped_res.completed_count, 2);
    assert_eq!(
        wrapped_port.calls,
        vec![
            ("pre-step".to_owned(), 0, "scope-pre".to_owned()),
            ("row-leaf".to_owned(), 0, "scope-row".to_owned()),
            ("row-leaf".to_owned(), 1, "scope-row".to_owned()),
            ("post-step".to_owned(), 0, "scope-post".to_owned()),
        ]
    );

    // 5. True nested for_each inside for_each
    let nested_fe_doc = replay_v1_2_workflow(
        "fixture.auto02-nested-fe",
        100,
        &json!({
            "id": "outer-loop",
            "kind": "for_each",
            "items": { "source": "path", "path": "/input/rows" },
            "max_items": 5,
            "batch_size": 5,
            "body": {
                "id": "inner-loop",
                "kind": "for_each",
                "items": { "source": "path", "path": "/items/outer-loop/value/sub" },
                "max_items": 5,
                "batch_size": 5,
                "body": action_json("sub-leaf", "fixture.observe-row", "scope-sub")
            }
        }),
        "/results/outer-loop/outputs/all_items_completed",
    );
    let nested_def = decode(&serde_json::to_vec(&nested_fe_doc).unwrap()).unwrap();
    let mut nested_port = RecordingReplayPort::default();
    let mut nested_barrier = EffectBarrierRegistry::default();
    let nested_res = execute_for_each_replay(
        &nested_def,
        &[json!({"sub": ["a", "b"]}), json!({"sub": ["c"]})],
        &budget,
        &mut nested_port,
        &mut gate,
        &mut nested_barrier,
    )
    .expect("nested for_each dispatches inner leaves");
    assert_eq!(nested_res.completed_count, 2);
    assert_eq!(nested_port.calls.len(), 3);
}

// T-F019-AUTO03 — Semicolon vs comma CSVs produce identical ReplayRows dry-run verdicts and bounds
#[test]
fn t_auto03_semicolon_and_comma_replay_rows_produce_identical_dry_run_and_bounds() {
    let base_params = json!({
        "procedure_id": "fixture.observe-row",
        "procedure_version": 1,
        "data_source": "exports/rows.csv",
        "target_scope": "fixture-records",
        "max_items": 3,
        "batch_size": 2
    });

    for (count, expect_pass) in [(2, true), (3, true), (4, false)] {
        let mut comma_csv = String::from("row_id,sku\n");
        let mut semi_csv = String::from("row_id;sku\n");
        for i in 0..count {
            let _ = writeln!(comma_csv, "r{i},SKU-{i}");
            let _ = writeln!(semi_csv, "r{i};SKU-{i}");
        }

        let comma_report = evaluate_automation_for_publication(&AutomationEvaluationRequest {
            draft_id: "draft-comma".to_owned(),
            draft_revision: 1,
            template_id: GuidedTemplateId::ReplayRows,
            parameters: base_params.clone(),
            requested_mode: ExecutionMode::DeterministicReplay,
            requested_model_policy: ModelPolicy::Forbidden,
            expected_compiled_digest: None,
            sample_data: EvaluationSampleData::ReplayRowsProfiled {
                schema: None,
                rows_csv: comma_csv.into_bytes(),
                profile: CsvParseProfile {
                    separator: CsvSeparator::Comma,
                    ..CsvParseProfile::default()
                },
            },
            claim_check: None,
        })
        .unwrap();

        let semi_report = evaluate_automation_for_publication(&AutomationEvaluationRequest {
            draft_id: "draft-semi".to_owned(),
            draft_revision: 1,
            template_id: GuidedTemplateId::ReplayRows,
            parameters: base_params.clone(),
            requested_mode: ExecutionMode::DeterministicReplay,
            requested_model_policy: ModelPolicy::Forbidden,
            expected_compiled_digest: None,
            sample_data: EvaluationSampleData::ReplayRowsProfiled {
                schema: None,
                rows_csv: semi_csv.into_bytes(),
                profile: CsvParseProfile {
                    separator: CsvSeparator::Semicolon,
                    ..CsvParseProfile::default()
                },
            },
            claim_check: None,
        })
        .unwrap();

        assert_eq!(comma_report.overall_verdict, semi_report.overall_verdict);
        assert_eq!(comma_report.publish_eligible, semi_report.publish_eligible);
        assert_eq!(comma_report.publish_eligible, expect_pass);
        assert_eq!(
            comma_report
                .checks
                .iter()
                .map(|c| (&c.check_id, c.status, &c.reason_code))
                .collect::<Vec<_>>(),
            semi_report
                .checks
                .iter()
                .map(|c| (&c.check_id, c.status, &c.reason_code))
                .collect::<Vec<_>>(),
        );
    }
}

// T-F019-AUTO04 — after_batch UnresolvedEffect barrier persists across JSON serialization
#[test]
fn t_auto04_after_batch_unknown_outcome_barrier_blocks_resume_across_serialization() {
    let def = compile_replay_rows(10, 2);
    let items = vec![json!({"id": 1})];
    let budget = ReplayExecutionBudget::default();
    let mut null_port = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null_port);
    let mut barrier = EffectBarrierRegistry::default();
    let mut port = RecordingReplayPort {
        fail_batch_once_unknown: true,
        ..Default::default()
    };

    let err = execute_for_each_replay(&def, &items, &budget, &mut port, &mut gate, &mut barrier)
        .expect_err("unknown after_batch must fail closed");
    assert_eq!(err.reason_code(), "UNRESOLVED_EFFECT");
    assert_eq!(port.calls.len(), 1);
    assert_eq!(port.batch_calls.len(), 1);
    assert!(!barrier.pending_unknown_keys().is_empty());

    // Roundtrip JSON (process crash / daemon restart simulation)
    let serialized = serde_json::to_string(&barrier).unwrap();
    let mut restored_success: EffectBarrierRegistry = serde_json::from_str(&serialized).unwrap();
    let mut restored_retry: EffectBarrierRegistry = serde_json::from_str(&serialized).unwrap();

    // Resume without reconcile -> MUST stay blocked and NEVER re-invoke after_batch!
    let mut resume_blocked_port = RecordingReplayPort::default();
    let resume_err = execute_for_each_replay(
        &def,
        &items,
        &budget,
        &mut resume_blocked_port,
        &mut gate,
        &mut restored_success,
    )
    .expect_err("unreconciled unknown after_batch stays blocked on resume");
    assert_eq!(resume_err.reason_code(), "UNRESOLVED_EFFECT");
    assert!(resume_blocked_port.calls.is_empty());
    assert!(resume_blocked_port.batch_calls.is_empty());

    // StillRunning -> remains blocked
    restored_success
        .reconcile(
            "logical-batch-record-batch-0",
            ReconcileOutcome::StillRunning,
        )
        .unwrap();
    let still_err = execute_for_each_replay(
        &def,
        &items,
        &budget,
        &mut resume_blocked_port,
        &mut gate,
        &mut restored_success,
    )
    .expect_err("StillRunning still blocks resume");
    assert_eq!(still_err.reason_code(), "UNRESOLVED_EFFECT");
    assert!(resume_blocked_port.batch_calls.is_empty());

    // ConfirmedSuccess -> completes without re-calling item or hook
    restored_success
        .reconcile(
            "logical-batch-record-batch-0",
            ReconcileOutcome::ConfirmedSuccess,
        )
        .unwrap();
    let ok_confirmed = execute_for_each_replay(
        &def,
        &items,
        &budget,
        &mut resume_blocked_port,
        &mut gate,
        &mut restored_success,
    )
    .expect("ConfirmedSuccess completes cleanly without duplicate hook");
    assert!(ok_confirmed.all_items_completed);
    assert_eq!(ok_confirmed.batch_count, 1);
    assert!(resume_blocked_port.calls.is_empty());
    assert!(resume_blocked_port.batch_calls.is_empty());

    // ConfirmedFailureNoEffect -> allows re-invoking ONLY the hook (item remains skipped!)
    restored_retry
        .reconcile(
            "logical-batch-record-batch-0",
            ReconcileOutcome::ConfirmedFailureNoEffect,
        )
        .unwrap();
    let mut retried_port = RecordingReplayPort::default();
    let ok_retried = execute_for_each_replay(
        &def,
        &items,
        &budget,
        &mut retried_port,
        &mut gate,
        &mut restored_retry,
    )
    .expect("ConfirmedFailureNoEffect permits retry of after_batch only");
    assert!(ok_retried.all_items_completed);
    assert!(retried_port.calls.is_empty());
    assert_eq!(retried_port.batch_calls.len(), 1);
}

#[test]
fn t_auto02_parallel_any_success_and_quorum_block_on_post_mutation_unknown_and_close_composite_after_batch()
 {
    let budget = ReplayExecutionBudget::default();
    let caps = builtin_replay_capabilities();
    let mut null_model = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null_model);

    for (join_mode, req_succ) in [("any_success", None), ("quorum", Some(1))] {
        let mut body = json!({
            "id": "par-root",
            "kind": "parallel",
            "join": join_mode,
            "branches": [
                action_json("branch-bad", "fixture.observe-row", "scope-bad"),
                action_json("branch-ok", "fixture.observe-row", "scope-ok"),
            ]
        });
        if let Some(n) = req_succ {
            let _ = body
                .as_object_mut()
                .unwrap()
                .insert("required_successes".to_owned(), json!(n));
        }
        let par_doc = replay_v1_2_workflow(
            "fixture.auto02-par-join",
            20,
            &body,
            "/results/par-root/outputs",
        );
        let par_bytes = serde_json::to_vec(&par_doc).unwrap();
        assert_valid_v1_2_schema(&par_bytes);
        let par_def = decode(&par_bytes).unwrap();

        // 1) OutcomeUnknown / UnresolvedEffect MUST NOT be swallowed
        let mut barrier_unk = EffectBarrierRegistry::default();
        let mut port_unk = RecordingReplayPort {
            unknown_on_step: Some("branch-bad".to_owned()),
            ..Default::default()
        };
        let err_unk = execute_mechanical_replay_with_capabilities(
            &par_def,
            &[],
            &budget,
            &mut port_unk,
            &mut gate,
            &mut barrier_unk,
            &caps,
        )
        .expect_err("parallel AnySuccess/Quorum must not swallow OutcomeUnknown");
        assert_eq!(err_unk.reason_code(), "UNRESOLVED_EFFECT");
        assert!(!barrier_unk.pending_unknown_keys().is_empty());

        // 2) BusinessMismatch post-mutation (mutation_count > 0) MUST fail & lock barrier
        let mut barrier_biz = EffectBarrierRegistry::default();
        let mut port_biz = RecordingReplayPort {
            business_mismatch_mutated_on_step: Some("branch-bad".to_owned()),
            ..Default::default()
        };
        let err_biz = execute_mechanical_replay_with_capabilities(
            &par_def,
            &[],
            &budget,
            &mut port_biz,
            &mut gate,
            &mut barrier_biz,
            &caps,
        )
        .expect_err("parallel AnySuccess/Quorum must abort on mutated BusinessMismatch");
        assert_eq!(err_biz.reason_code(), "BUSINESS_POSTCONDITION_FAILED");
        assert!(!barrier_biz.pending_unknown_keys().is_empty());

        // 3) TargetAmbiguous post-mutation (mutation_count > 0) MUST fail & lock barrier
        let mut barrier_amb = EffectBarrierRegistry::default();
        let mut port_amb = RecordingReplayPort {
            ambiguous_mutated_on_step: Some("branch-bad".to_owned()),
            ..Default::default()
        };
        let err_amb = execute_mechanical_replay_with_capabilities(
            &par_def,
            &[],
            &budget,
            &mut port_amb,
            &mut gate,
            &mut barrier_amb,
            &caps,
        )
        .expect_err("parallel AnySuccess/Quorum must abort on mutated TargetAmbiguous");
        assert_eq!(err_amb.reason_code(), "AUTOMATION_TARGET_AMBIGUOUS");
        assert!(!barrier_amb.pending_unknown_keys().is_empty());

        // 4) HumanStepRequired MUST abort immediately without pretending branch-ok joined
        let mut barrier_human = EffectBarrierRegistry::default();
        let mut port_human = RecordingReplayPort {
            human_step_on_step: Some("branch-bad".to_owned()),
            ..Default::default()
        };
        let err_human = execute_mechanical_replay_with_capabilities(
            &par_def,
            &[],
            &budget,
            &mut port_human,
            &mut gate,
            &mut barrier_human,
            &caps,
        )
        .expect_err("parallel AnySuccess/Quorum must abort on HumanStepRequired");
        assert_eq!(err_human.reason_code(), "AUTOMATION_HUMAN_STEP_REQUIRED");

        // 5) Pre-mutation failure (mutation_count == 0) CAN be tolerated by AnySuccess/Quorum(1)
        let mut barrier_clean = EffectBarrierRegistry::default();
        let mut port_clean = RecordingReplayPort {
            missing_clean_on_step: Some("branch-bad".to_owned()),
            ..Default::default()
        };
        let ok = execute_mechanical_replay_with_capabilities(
            &par_def,
            &[],
            &budget,
            &mut port_clean,
            &mut gate,
            &mut barrier_clean,
            &caps,
        )
        .expect("pre-mutation TargetMissing in 2nd branch succeeds under AnySuccess/Quorum(1)");
        assert!(barrier_clean.pending_unknown_keys().is_empty());
        assert!(ok.all_items_completed);
    }

    // Composite 2-action after_batch triggers both hook actions and invokes on_for_each_batch_completed ONCE per batch
    let batch_doc = replay_v1_2_workflow(
        "fixture.auto02-composite-batch-close",
        50,
        &json!({
            "id": "rows",
            "kind": "for_each",
            "items": { "source": "path", "path": "/input/rows" },
            "max_items": 4,
            "batch_size": 2,
            "body": action_json("row-act", "fixture.observe-row", "scope-row"),
            "after_batch": {
                "id": "after-seq",
                "kind": "sequence",
                "steps": [
                    action_json("hook-1", "fixture.record-batch", "scope-b1"),
                    action_json("hook-2", "fixture.record-batch", "scope-b2"),
                ]
            }
        }),
        "/results/rows/outputs/all_items_completed",
    );
    let batch_def = decode(&serde_json::to_vec(&batch_doc).unwrap()).unwrap();
    let mut port = RecordingReplayPort::default();
    let mut barrier = EffectBarrierRegistry::default();
    let items = vec![json!({"id": 1}), json!({"id": 2}), json!({"id": 3})];
    let res = execute_for_each_replay(
        &batch_def,
        &items,
        &budget,
        &mut port,
        &mut gate,
        &mut barrier,
    )
    .expect("composite after_batch executes cleanly");
    assert_eq!(res.batch_count, 2);
    assert_eq!(port.batch_calls.len(), 4);
    assert_eq!(
        port.batch_completions,
        vec![
            ("rows".to_owned(), 0, 2, false),
            ("rows".to_owned(), 2, 3, true),
        ]
    );
}

#[test]
fn t_func_auto_join_01_short_circuits_on_threshold_and_impossibility() {
    let budget = ReplayExecutionBudget::default();
    let caps = builtin_replay_capabilities();
    let mut null_model = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null_model);

    // 1. AnySuccess: 3 branches [b1, b2, b3], b1 succeeds -> b2 and b3 MUST NEVER run.
    let any_doc = replay_v1_2_workflow(
        "fixture.join01-any",
        20,
        &json!({
            "id": "par-any",
            "kind": "parallel",
            "join": "any_success",
            "branches": [
                action_json("b1", "fixture.observe-row", "s1"),
                action_json("b2", "fixture.observe-row", "s2"),
                action_json("b3", "fixture.observe-row", "s3"),
            ]
        }),
        "/results/par-any/outputs",
    );
    let any_def = decode(&serde_json::to_vec(&any_doc).unwrap()).unwrap();
    let mut port_any = RecordingReplayPort::default();
    let mut barrier_any = EffectBarrierRegistry::default();
    let ok_any = execute_mechanical_replay_with_capabilities(
        &any_def,
        &[],
        &budget,
        &mut port_any,
        &mut gate,
        &mut barrier_any,
        &caps,
    )
    .expect("AnySuccess satisfies on b1");
    assert!(ok_any.all_items_completed);
    let called_any: Vec<&str> = port_any.calls.iter().map(|(s, _, _)| s.as_str()).collect();
    assert_eq!(
        called_any,
        vec!["b1"],
        "no branches after AnySuccess threshold"
    );

    // 2. Quorum(2): 3 branches [b1, b2, b3], b1 and b2 succeed -> b3 MUST NEVER run.
    let q2_doc = replay_v1_2_workflow(
        "fixture.join01-q2",
        20,
        &json!({
            "id": "par-q2",
            "kind": "parallel",
            "join": "quorum",
            "required_successes": 2,
            "branches": [
                action_json("b1", "fixture.observe-row", "s1"),
                action_json("b2", "fixture.observe-row", "s2"),
                action_json("b3", "fixture.observe-row", "s3"),
            ]
        }),
        "/results/par-q2/outputs",
    );
    let q2_def = decode(&serde_json::to_vec(&q2_doc).unwrap()).unwrap();
    let mut port_q2 = RecordingReplayPort::default();
    let mut barrier_q2 = EffectBarrierRegistry::default();
    let ok_q2 = execute_mechanical_replay_with_capabilities(
        &q2_def,
        &[],
        &budget,
        &mut port_q2,
        &mut gate,
        &mut barrier_q2,
        &caps,
    )
    .expect("Quorum(2) satisfies on b1, b2");
    assert!(ok_q2.all_items_completed);
    let called_q2: Vec<&str> = port_q2.calls.iter().map(|(s, _, _)| s.as_str()).collect();
    assert_eq!(
        called_q2,
        vec!["b1", "b2"],
        "no branches after Quorum(2) threshold"
    );

    // 3. Quorum(2) early impossibility: b1 and b2 fail cleanly -> b3 MUST NEVER run (0 + 1 < 2).
    let mut port_imp = RecordingReplayPort {
        missing_clean_on_step: Some("b1".to_owned()),
        ..Default::default()
    };
    let q2_imp_doc = replay_v1_2_workflow(
        "fixture.join01-q2-imp",
        20,
        &json!({
            "id": "par-q2-imp",
            "kind": "parallel",
            "join": "quorum",
            "required_successes": 2,
            "branches": [
                action_json("b1", "fixture.observe-row", "s1"),
                action_json("b1", "fixture.observe-row", "s1"),
                action_json("b3", "fixture.observe-row", "s3"),
            ]
        }),
        "/results/par-q2-imp/outputs",
    );
    let q2_imp_def = decode(&serde_json::to_vec(&q2_imp_doc).unwrap()).unwrap();
    let mut barrier_imp = EffectBarrierRegistry::default();
    let err_imp = execute_mechanical_replay_with_capabilities(
        &q2_imp_def,
        &[],
        &budget,
        &mut port_imp,
        &mut gate,
        &mut barrier_imp,
        &caps,
    )
    .expect_err("Quorum(2) fails once threshold unreachable");
    assert_eq!(err_imp.reason_code(), "AUTOMATION_TARGET_MISSING");
    assert_eq!(
        port_imp.calls.len(),
        2,
        "b3 must not run after Quorum(2) becomes mathematically unreachable"
    );
}

#[test]
fn t_func_auto_join_01_stops_immediately_on_activation_budget_exhausted() {
    #[derive(Default)]
    struct BudgetExhaustedPort {
        calls: Vec<String>,
        exhaust_on: &'static str,
    }
    impl ReplayActionPort for BudgetExhaustedPort {
        fn execute_item(
            &mut self,
            step_id: &str,
            _index: usize,
            _item: &Value,
            _scope_key: &str,
        ) -> Result<ActionInvocationOutcome, AutomationError> {
            self.calls.push(step_id.to_owned());
            if step_id == self.exhaust_on {
                return Err(AutomationError::ActivationBudgetExhausted {
                    reason: "plafond durable atteint".to_owned(),
                });
            }
            Ok(ActionInvocationOutcome {
                target: TargetObservation::UniqueMatch {
                    target_id: format!("t-{step_id}"),
                    business_identity: format!("b-{step_id}"),
                },
                effect: EffectStatus::Succeeded,
                mutation_count: 1,
            })
        }

        fn execute_batch_hook(
            &mut self,
            _step_id: &str,
            _batch: &unleash_harness::engine::automation::replay::BatchSummary,
        ) -> Result<(), AutomationError> {
            Ok(())
        }
    }

    let budget = ReplayExecutionBudget::default();
    let caps = builtin_replay_capabilities();
    let mut null_model = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null_model);

    // 1. AnySuccess: b1 returns ActivationBudgetExhausted -> b2 MUST NOT run and error surfaces.
    let any_doc = replay_v1_2_workflow(
        "fixture.join01-any-budget",
        20,
        &json!({
            "id": "par-any",
            "kind": "parallel",
            "join": "any_success",
            "branches": [
                action_json("b1", "fixture.observe-row", "s1"),
                action_json("b2", "fixture.observe-row", "s2"),
            ]
        }),
        "/results/par-any/outputs",
    );
    let any_def = decode(&serde_json::to_vec(&any_doc).unwrap()).unwrap();
    let mut port_any = BudgetExhaustedPort {
        calls: Vec::new(),
        exhaust_on: "b1",
    };
    let mut barrier_any = EffectBarrierRegistry::default();
    let err_any = execute_mechanical_replay_with_capabilities(
        &any_def,
        &[],
        &budget,
        &mut port_any,
        &mut gate,
        &mut barrier_any,
        &caps,
    )
    .expect_err("ActivationBudgetExhausted must stop AnySuccess immediately");
    assert!(matches!(
        err_any,
        AutomationError::ActivationBudgetExhausted { .. }
    ));
    assert_eq!(port_any.calls, vec!["b1"]);

    // 2. Quorum(2): b1 succeeds, b2 returns ActivationBudgetExhausted -> b3 MUST NOT run.
    let q2_doc = replay_v1_2_workflow(
        "fixture.join01-q2-budget",
        20,
        &json!({
            "id": "par-q2",
            "kind": "parallel",
            "join": "quorum",
            "required_successes": 2,
            "branches": [
                action_json("b1", "fixture.observe-row", "s1"),
                action_json("b2", "fixture.observe-row", "s2"),
                action_json("b3", "fixture.observe-row", "s3"),
            ]
        }),
        "/results/par-q2/outputs",
    );
    let q2_def = decode(&serde_json::to_vec(&q2_doc).unwrap()).unwrap();
    let mut port_q2 = BudgetExhaustedPort {
        calls: Vec::new(),
        exhaust_on: "b2",
    };
    let mut barrier_q2 = EffectBarrierRegistry::default();
    let err_q2 = execute_mechanical_replay_with_capabilities(
        &q2_def,
        &[],
        &budget,
        &mut port_q2,
        &mut gate,
        &mut barrier_q2,
        &caps,
    )
    .expect_err("ActivationBudgetExhausted must stop Quorum immediately");
    assert!(matches!(
        err_q2,
        AutomationError::ActivationBudgetExhausted { .. }
    ));
    assert_eq!(port_q2.calls, vec!["b1", "b2"]);
}

#[test]
fn t_func_auto_done_02_evaluates_success_when_guard_at_replay_completion() {
    let budget = ReplayExecutionBudget::default();
    let caps = builtin_replay_capabilities();
    let mut null_model = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null_model);

    // 1. Sequence runs 1 mutation on a1, completion requires mutation_count == 2 -> DONE_NOT_MET.
    let done_false_doc = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "fixture.done02-false",
        "version": 1,
        "name": "Done guard false",
        "description": "Tests FUNC-AUTO-DONE-02",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 300,
            "max_step_activations": 10,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "seq",
            "kind": "sequence",
            "steps": [
                action_json("a1", "fixture.observe-row", "scope-1")
            ]
        },
        "completion": {
            "success_when": {
                "op": "eq",
                "path": "/results/a1/outputs/mutation_count",
                "value": 2
            }
        }
    });
    let done_false_def = decode(&serde_json::to_vec(&done_false_doc).unwrap()).unwrap();
    let mut port = RecordingReplayPort::default();
    let mut barrier = EffectBarrierRegistry::default();
    let err_false = execute_mechanical_replay_with_capabilities(
        &done_false_def,
        &[],
        &budget,
        &mut port,
        &mut gate,
        &mut barrier,
        &caps,
    )
    .expect_err("false done guard must never return Ok");
    assert_eq!(err_false.reason_code(), "DONE_NOT_MET");

    // 2. Empty root for_each with success_when requiring completed_count >= 1 -> DONE_NOT_MET.
    let empty_for_each_doc = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "fixture.done02-empty-fe",
        "version": 1,
        "name": "Done guard empty for_each",
        "description": "Tests FUNC-AUTO-DONE-02 on empty for_each",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 300,
            "max_step_activations": 10,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "rows",
            "kind": "for_each",
            "items": { "source": "path", "path": "/input/rows" },
            "max_items": 10,
            "batch_size": 2,
            "body": action_json("row-act", "fixture.observe-row", "scope-row")
        },
        "completion": {
            "success_when": {
                "op": "gte",
                "path": "/results/rows/outputs/completed_count",
                "value": 1
            }
        }
    });
    let empty_fe_def = decode(&serde_json::to_vec(&empty_for_each_doc).unwrap()).unwrap();
    let mut empty_port = RecordingReplayPort::default();
    let mut empty_barrier = EffectBarrierRegistry::default();
    let err_empty = execute_mechanical_replay_with_capabilities(
        &empty_fe_def,
        &[],
        &budget,
        &mut empty_port,
        &mut gate,
        &mut empty_barrier,
        &caps,
    )
    .expect_err("empty for_each with completed_count >= 1 must fail DONE_NOT_MET");
    assert_eq!(err_empty.reason_code(), "DONE_NOT_MET");

    // 3. Guard referencing /facts/... unavailable in replay -> GUARD_UNKNOWN.
    let facts_doc = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "fixture.done02-unknown",
        "version": 1,
        "name": "Done guard unknown fact",
        "description": "Tests FUNC-AUTO-DONE-02 guard unknown",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 300,
            "max_step_activations": 10,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": action_json("a1", "fixture.observe-row", "scope-1"),
        "completion": {
            "success_when": {
                "op": "exists",
                "path": "/facts/external_confirmation"
            }
        }
    });
    let facts_def = decode(&serde_json::to_vec(&facts_doc).unwrap()).unwrap();
    let mut facts_port = RecordingReplayPort::default();
    let mut facts_barrier = EffectBarrierRegistry::default();
    let err_unknown = execute_mechanical_replay_with_capabilities(
        &facts_def,
        &[],
        &budget,
        &mut facts_port,
        &mut gate,
        &mut facts_barrier,
        &caps,
    )
    .expect_err("unavailable /facts path in done guard must produce GUARD_UNKNOWN");
    assert_eq!(err_unknown.reason_code(), "GUARD_UNKNOWN");

    // 4. Positive control: matching mutation_count == 1 -> Ok.
    let done_true_doc = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "fixture.done02-true",
        "version": 1,
        "name": "Done guard true",
        "description": "Positive control",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 300,
            "max_step_activations": 10,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "seq",
            "kind": "sequence",
            "steps": [
                action_json("a1", "fixture.observe-row", "scope-1")
            ]
        },
        "completion": {
            "success_when": {
                "op": "eq",
                "path": "/results/a1/outputs/mutation_count",
                "value": 1
            }
        }
    });
    let done_true_def = decode(&serde_json::to_vec(&done_true_doc).unwrap()).unwrap();
    let mut ok_port = RecordingReplayPort::default();
    let mut ok_barrier = EffectBarrierRegistry::default();
    let ok_res = execute_mechanical_replay_with_capabilities(
        &done_true_def,
        &[],
        &budget,
        &mut ok_port,
        &mut gate,
        &mut ok_barrier,
        &caps,
    )
    .expect("matching done guard succeeds");
    assert!(ok_res.all_items_completed);
}

#[test]
fn t_a01_101_replay_rows_template_reserves_bounded_retry_margin() {
    let compiled = compile_template_from_value(
        GuidedTemplateId::ReplayRows,
        &json!({
            "procedure_id": "fixture.observe-row",
            "procedure_version": 1,
            "data_source": "exports/rows.csv",
            "target_scope": "fixture-records",
            "max_items": 40,
            "batch_size": 1
        }),
    )
    .expect("compile replay-rows 40:1");
    assert_eq!(compiled.activation_upper_bound, 81);
    assert!(
        compiled.definition.budget().max_step_activations().get() > 81,
        "template.replay-rows must include bounded recovery retry headroom above static bound 81 (got {})",
        compiled.definition.budget().max_step_activations().get()
    );
}

#[test]
fn t_f019_012_dispatched_call_is_counted_after_port_failure_and_resume() {
    struct OfflinePort;
    impl ModelCallPort for OfflinePort {
        fn invoke(&mut self, _: &ModelCallRequest) -> Result<ModelCallOutcome, AutomationError> {
            Err(AutomationError::ContractViolation {
                reason: "Réponse perdue après envoi".into(),
            })
        }
    }

    let digest = Sha256Digest::from_bytes(b"workflow");
    let data = Sha256Digest::from_bytes(b"data");
    let blocks = three_blocks_of_four();
    let budget = SupervisionBudget {
        max_iterations: 3,
        max_supervisor_calls: 1,
        max_escalations: 1,
        max_cost_microusd: 100,
    };
    let mut session = SupervisionSession::new(
        ExecutionMode::SupervisedBlocks,
        ModelPolicy::AllowedBounded,
        "demo.supervised.report".to_owned(),
        1,
        digest,
        data,
        blocks.clone(),
        budget.clone(),
    )
    .unwrap();
    let fence = session.fence();
    session
        .step_block(fence, observed_ok("b0", 1, vec![]))
        .unwrap();
    let request = ModelCallRequest {
        kind: ModelRequestKind::TextGeneration,
        caller_step: "block-0".into(),
        request_ref: "rev-1".into(),
        estimated_cost_microusd: 50,
    };
    let mut port = OfflinePort;
    let mut insufficient =
        ModelDispatchGate::bounded(ExecutionMode::SupervisedBlocks, 1, 49, &mut port).unwrap();
    assert!(matches!(
        session.invoke_supervisor(fence, &mut insufficient, &request),
        Err(AutomationError::SupervisionBudgetExhausted { .. })
    ));
    assert_eq!(session.supervisor_calls_used(), 0);

    let mut first =
        ModelDispatchGate::bounded(ExecutionMode::SupervisedBlocks, 1, 100, &mut port).unwrap();
    assert!(matches!(
        session.invoke_supervisor(fence, &mut first, &request),
        Err(AutomationError::ContractViolation { .. })
    ));
    assert_eq!(first.dispatch_count(), 1);
    let bytes = serde_json::to_vec(&session.to_checkpoint().unwrap()).unwrap();
    let mut resumed = SupervisionSession::resume_from_checkpoint(
        serde_json::from_slice(&bytes).unwrap(),
        blocks,
        budget,
        digest,
        data,
    )
    .unwrap();
    assert_eq!(resumed.supervisor_calls_used(), 1);
    let mut second =
        ModelDispatchGate::bounded(ExecutionMode::SupervisedBlocks, 1, 100, &mut port).unwrap();
    assert!(matches!(
        resumed.invoke_supervisor(resumed.fence(), &mut second, &request),
        Err(AutomationError::SupervisionBudgetExhausted { .. })
    ));
    assert_eq!(second.dispatch_count(), 0);
}

// T-F019-002. A sample meant to exhibit a difference cannot qualify identical exports.
#[test]
fn t_f019_002_checks_both_truth_values_of_the_reconciliation_claim() {
    let mut failures = Vec::new();
    for (actual, right) in [(true, "100"), (false, "101")] {
        for expected in [None, Some(true), Some(false)] {
            let req = AutomationEvaluationRequest {
                draft_id: "invoice-qa".into(),
                draft_revision: 1,
                template_id: GuidedTemplateId::ReconcileCsv,
                parameters: json!({
                    "left_source": "left.csv", "right_source": "right.csv",
                    "join_key": "id", "amount_columns": ["minor"]
                }),
                requested_mode: ExecutionMode::DeterministicReplay,
                requested_model_policy: ModelPolicy::Forbidden,
                expected_compiled_digest: None,
                sample_data: EvaluationSampleData::ReconcileCsv {
                    left_csv: b"id,minor\n01,100\n".to_vec(),
                    right_csv: format!("id,minor\n01,{right}\n").into_bytes(),
                },
                claim_check: Some(EvaluationClaimCheck {
                    claimed_success: true,
                    expected_all_matched: expected,
                    evaluated_candidate_digest: None,
                }),
            };
            let report = evaluate_automation_draft(&req).expect("evaluate fixture");
            let contradicted = expected.is_some_and(|value| value != actual);
            let mismatch = report
                .checks
                .iter()
                .any(|c| c.reason_code.as_deref() == Some("CLAIM_CONTRADICTED"));
            assert!(report.qualification_only);
            assert_eq!(report.model_dispatch_count, 0);
            if report.publish_eligible == contradicted
                || mismatch != contradicted
                || report.contradictions.is_empty() == contradicted
                || (report.overall_verdict == VerdictStatus::Pass) == contradicted
            {
                failures.push((actual, expected));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "incorrect claim verdicts: {failures:?}"
    );
}

// T-F019-012 / REQ-AUTO-001. A new port after resume does not reset the cumulative cost.
#[test]
fn t_f019_012_actual_supervision_cost_controls_the_last_block_after_resume() {
    struct Charged(u64, usize);
    impl ModelCallPort for Charged {
        fn invoke(&mut self, _: &ModelCallRequest) -> Result<ModelCallOutcome, AutomationError> {
            let revision = self.1 + 1;
            Ok(ModelCallOutcome {
                payload: json!({"decision":"continue", "reason":"observed",
                    "evidence_bundle_id":format!("block-{}:{revision}",self.1),
                    "observed_revision":revision}),
                cost_microusd: self.0,
                output_tokens: 1,
            })
        }
    }
    let wf = Sha256Digest::from_bytes(b"workflow");
    let data = Sha256Digest::from_bytes(b"rows");
    let blocks: Vec<_> = three_blocks_of_four().into_iter().take(2).collect();
    let budget = SupervisionBudget {
        max_iterations: 2,
        max_supervisor_calls: 2,
        max_escalations: 0,
        max_cost_microusd: 100,
    };
    for last_cost in [49, 50, 51] {
        let mut session = SupervisionSession::new(
            ExecutionMode::SupervisedBlocks,
            ModelPolicy::AllowedBounded,
            "fixture.cost".into(),
            1,
            wf,
            data,
            blocks.clone(),
            budget.clone(),
        )
        .unwrap();
        for (i, cost) in [50, last_cost].into_iter().enumerate() {
            let fence = session.fence();
            session
                .step_block(
                    fence,
                    observed_ok(&format!("act-{i}"), i as u64 + 1, vec![]),
                )
                .unwrap();
            let mut billed = Charged(cost, i);
            let mut gate =
                ModelDispatchGate::bounded(ExecutionMode::SupervisedBlocks, 1, 100, &mut billed)
                    .unwrap();
            let result = session.invoke_supervisor(
                fence,
                &mut gate,
                &ModelCallRequest {
                    kind: ModelRequestKind::TextGeneration,
                    caller_step: format!("block-{i}"),
                    request_ref: format!("review-{i}"),
                    estimated_cost_microusd: 40,
                },
            );
            assert_eq!(gate.dispatch_count(), 1);
            let bytes = serde_json::to_vec(&session.to_checkpoint().unwrap()).unwrap();
            session = SupervisionSession::resume_from_checkpoint(
                serde_json::from_slice(&bytes).unwrap(),
                blocks.clone(),
                budget.clone(),
                wf,
                data,
            )
            .unwrap();
            let cumulative = if i == 0 { 50 } else { 50 + last_cost };
            assert_eq!(
                session.to_checkpoint().unwrap().cost_microusd_used,
                cumulative
            );
            if cumulative > 100 {
                assert!(matches!(
                    result,
                    Err(AutomationError::SupervisionBudgetExhausted { .. })
                ));
                assert_eq!(session.completed_blocks().len(), 1);
                assert!(matches!(
                    session.state(),
                    SupervisionState::SuspendedFailure { .. }
                ));
            } else {
                result.unwrap();
                assert_eq!(session.completed_blocks().len(), i + 1);
            }
        }
        assert_eq!(session.supervisor_calls_used(), 2);
    }
}

// T-F019-015. A single-step sequence must not change the outer collection's totals.
#[test]
fn t_f019_015_nested_batches_do_not_inflate_wrapped_outer_totals() {
    let outer = json!({
        "id":"orders","kind":"for_each",
        "items":{"source":"path","path":"/input/rows"},
        "max_items":3,"batch_size":2,
        "body":{
            "id":"lines","kind":"for_each",
            "items":{"source":"path","path":"/items/orders/value/lines"},
            "max_items":4,"batch_size":2,
            "body":action_json("line","fixture.observe-row","sample")
        }
    });
    let items = [json!({"lines":["a","b","c"]}), json!({"lines":["d"]})];
    let wrapper = json!({"id":"all-orders","kind":"sequence","steps":[outer.clone()]});
    for body in [outer, wrapper] {
        let doc = replay_v1_2_workflow(
            "fixture.invoices",
            50,
            &body,
            "/results/orders/outputs/all_items_completed",
        );
        let bytes = serde_json::to_vec(&doc).unwrap();
        assert_valid_v1_2_schema(&bytes);
        let definition = decode(&bytes).unwrap();
        let mut port = RecordingReplayPort::default();
        let mut model = NullModelPort;
        let result = execute_for_each_replay(
            &definition,
            &items,
            &ReplayExecutionBudget::default(),
            &mut port,
            &mut ModelDispatchGate::forbidden(&mut model),
            &mut EffectBarrierRegistry::default(),
        )
        .unwrap();
        let reported: usize = result.batches.iter().map(|b| b.completed_count).sum();
        assert_eq!(port.calls.len(), 4);
        assert_eq!((result.item_count, result.completed_count), (2, 2));
        assert_eq!((result.batch_count, reported), (1, 2));
        assert_eq!(result.batches.len(), 1);
        assert_eq!(
            (
                result.batches[0].start_index,
                result.batches[0].end_exclusive
            ),
            (0, 2)
        );
        assert!(result.batches[0].is_last);
    }
}

// R3-R053 (reprise FIAB-167, REQ-AUTO-015): Nested imported rows must yield the same totals as pinned rows.
#[test]
fn r3_r053_nested_imported_rows_have_same_totals_as_pinned_rows() {
    use unleash_harness::engine::automation::replay::{
        ReplayExecutionContext, execute_mechanical_replay_with_context,
    };
    let body = json!({
        "id": "orders", "kind": "for_each", "items": {"source": "path", "path": "/input/rows"},
        "max_items": 3, "batch_size": 2,
        "body": {
            "id": "other", "kind": "for_each", "items": {"source": "path", "path": "/input/rows"},
            "max_items": 3, "batch_size": 2, "body": action_json("pair", "fixture.observe-row", "sample")
        }
    });
    let bytes = serde_json::to_vec(&replay_v1_2_workflow(
        "fixture.pair",
        60,
        &body,
        "/results/orders/outputs/all_items_completed",
    ))
    .unwrap();
    assert_valid_v1_2_schema(&bytes);
    let definition = decode(&bytes).unwrap();
    let items = [
        json!({"row_id": "A", "cells": {"amount": "10"}}),
        json!({"row_id": "B", "cells": {"amount": "20"}}),
    ];
    let pinned = json!({"rows": items});
    for imported in [false, true] {
        let context = ReplayExecutionContext {
            pinned_inputs: if imported { None } else { pinned.as_object() },
            has_automation_rows: imported,
            automation_data_revision_ref: imported.then_some("revision-42"),
            ..ReplayExecutionContext::default()
        };
        let mut port = RecordingReplayPort::default();
        let mut model = NullModelPort;
        let result = execute_mechanical_replay_with_context(
            &definition,
            &items,
            &context,
            &ReplayExecutionBudget::default(),
            &mut port,
            &mut ModelDispatchGate::forbidden(&mut model),
            &mut EffectBarrierRegistry::default(),
            &builtin_replay_capabilities(),
        )
        .unwrap();
        assert_eq!(port.calls.len(), 4);
        assert_eq!(
            (
                result.item_count,
                result.completed_count,
                result.batch_count
            ),
            (2, 2, 1)
        );
    }
}

#[derive(Default)]
struct BatchHookRetryFeed {
    writes: usize,
    hooks: usize,
    wrong_hook_shape: bool,
}

impl ReplayActionPort for BatchHookRetryFeed {
    fn execute_item(
        &mut self,
        _: &str,
        _: usize,
        _: &Value,
        _: &str,
    ) -> Result<ActionInvocationOutcome, AutomationError> {
        self.writes += 1;
        Ok(ActionInvocationOutcome {
            target: TargetObservation::UniqueMatch {
                target_id: "stock".into(),
                business_identity: "item-42".into(),
            },
            effect: EffectStatus::Succeeded,
            mutation_count: 1,
        })
    }

    fn execute_batch_hook(
        &mut self,
        _: &str,
        _: &unleash_harness::engine::automation::replay::BatchSummary,
    ) -> Result<(), AutomationError> {
        self.hooks += 1;
        Ok(())
    }

    fn observed_outputs(&self, key: &str) -> Option<Value> {
        if key.contains(":batch:") {
            Some(if self.wrong_hook_shape {
                json!("no structured report yet")
            } else {
                json!({"rows": 1})
            })
        } else {
            None
        }
    }
}

// FIAB-833 (REQ-WF-009): Completed batch hook is not dispatched twice after output decode error.
#[test]
fn fiab_833_completed_batch_hook_is_not_sent_twice_after_output_read_error() {
    let body = json!({
        "id": "rows", "kind": "for_each", "items": {"source": "path", "path": "/input/rows"},
        "max_items": 2, "batch_size": 1,
        "body": action_json("record", "fixture.observe-row", "sample"),
        "after_batch": action_json("publish", "fixture.record-batch", "sample")
    });
    let bytes = serde_json::to_vec(&replay_v1_2_workflow(
        "fixture.resume",
        20,
        &body,
        "/results/rows/outputs/all_items_completed",
    ))
    .unwrap();
    assert_valid_v1_2_schema(&bytes);
    let def = decode(&bytes).unwrap();
    let items = [json!({"sku": "A"})];

    let mut port = BatchHookRetryFeed {
        wrong_hook_shape: true,
        ..Default::default()
    };
    let mut registry = EffectBarrierRegistry::default();
    let mut model = NullModelPort;
    let first = execute_for_each_replay(
        &def,
        &items,
        &ReplayExecutionBudget::default(),
        &mut port,
        &mut ModelDispatchGate::forbidden(&mut model),
        &mut registry,
    );
    assert!(matches!(
        first,
        Err(AutomationError::ContractViolation { .. })
    ));
    assert_eq!((port.writes, port.hooks), (1, 1));

    let serialized = serde_json::to_vec(&registry).unwrap();
    let mut reopened: EffectBarrierRegistry = serde_json::from_slice(&serialized).unwrap();
    port.wrong_hook_shape = false;
    execute_for_each_replay(
        &def,
        &items,
        &ReplayExecutionBudget::default(),
        &mut port,
        &mut ModelDispatchGate::forbidden(&mut model),
        &mut reopened,
    )
    .unwrap();
    assert_eq!((port.writes, port.hooks), (1, 1));
}
