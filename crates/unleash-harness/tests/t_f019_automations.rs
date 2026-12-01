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
use unleash_domain::{ModelPolicy, ReconcileOutcome, Sha256Digest};
use unleash_harness::ast::decode;
use unleash_harness::compiler::{validate_local_references, validate_result_visibility};
use unleash_harness::engine::automation::csv::{
    ColumnType, CsvColumnSchema, CsvParseProfile, CsvSchema, import_csv_revision,
    neutralize_spreadsheet_cell,
};
use unleash_harness::engine::automation::replay::{
    ActionInvocationOutcome, AdmissionPool, AdmissionUnitKind, EffectBarrierRegistry, EffectStatus,
    ReplayActionPort, ReplayExecutionBudget, ReconcileCsvConfig, ReconciliationDiscrepancy,
    TargetObservation, authorize_action_grants, execute_for_each_replay, execute_reconcile_csv,
};
use unleash_harness::engine::automation::{
    AutomationError, ExecutionMode, IsolationGuarantee, ModelCallOutcome, ModelCallPort,
    ModelCallRequest, ModelDispatchGate, ModelRequestKind, NullModelPort, OperationCapability,
    OperationModelRequirement, validate_workflow_for_mode, validate_workflow_mode,
};
use unleash_harness::profile::Profile;
use unleash_harness::templates::{
    CsvSeparator, DuplicateKeyPolicy, GuidedTemplateCatalog, GuidedTemplateId,
    RecommendationContext, TemplatePrerequisite, compile_template_from_value,
    validate_template_params,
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
            "data_source": "/exports/rows.csv",
            "target_scope": "fixture-records",
            "max_items": max_items,
            "batch_size": batch_size
        }),
    )
    .expect("compilation replay-rows")
    .definition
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

    // 2. Zéros initiaux distincts (`0012` != `12`) et écarts (manquant gauche/droite, montant)
    let left_diff = b"invoice_id,account,amount_minor,currency\n0012,ACC-01,350,EUR\n0099,ACC-09,500,EUR\n";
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
    let dup_blocked = execute_reconcile_csv(left_dup, right_ok, &cfg_comma, &mut gate);
    assert!(matches!(dup_blocked, Err(AutomationError::InputInvalid { .. })));

    let mut cfg_report_dup = cfg_comma.clone();
    cfg_report_dup.duplicate_policy = DuplicateKeyPolicy::Report;
    let dup_report = execute_reconcile_csv(left_dup, right_ok, &cfg_report_dup, &mut gate)
        .expect("doublon consigné sous DuplicateKeyPolicy::Report");
    assert!(!dup_report.all_matched);
    assert_eq!(dup_report.summary.duplicate_count, 1);

    // 4. Erreur tardive à la dernière ligne, quote non fermée, quantité négative, dépassement max_items/max_bytes
    let late_col_mismatch = b"invoice_id,amount_minor\n0001,100\n0002\n";
    assert!(matches!(
        execute_reconcile_csv(late_col_mismatch, right_ok, &cfg_comma, &mut gate),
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
        import_csv_revision(
            b"id\na\nb\nc\n",
            &too_many_profile,
            None,
            1,
            None
        ),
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

    // Saturation indépendante des 2 contextes navigateur
    let mut big_pool = AdmissionPool::new(50, 2).expect("pool max 50");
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
        &mut barrier,
    )
    .expect("101 éléments");
    assert_eq!(res_101.batch_count, 2);
    assert_eq!(port_101.batches_recorded, vec![(0, 100, false), (100, 101, true)]);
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
    assert!(matches!(denied, Err(AutomationError::PermissionDenied { .. })));

    // Tentative d'élargissement de portée non présent dans le mandat (ex: texte externe malveillant) -> REFUSÉ
    let expanded = authorize_action_grants(
        &["admin.export".to_owned()],
        &learned,
        &current_mandate,
    );
    assert!(matches!(expanded, Err(AutomationError::PermissionDenied { .. })));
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
        let err = execute_for_each_replay(&def, &items, &budget, &mut port, &mut gate, &mut barrier)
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

    // Seule une réconciliation explicite lève la barrière (ou marque le succès déjà acquis).
    barrier
        .reconcile("logical-effect-invoice-0012", ReconcileOutcome::ConfirmedFailureNoEffect)
        .expect("réconciliation explicite permise");
    barrier
        .ensure_dispatchable("logical-effect-invoice-0012")
        .expect("nouveau dispatch autorisé après confirmation d'absence d'effet");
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
    let err = validate_workflow_for_mode(&def, ExecutionMode::DeterministicReplay, &unavailable_backend)
        .expect_err("backend d'isolation absent doit retourner IsolationUnavailable");
    assert_eq!(err.reason_code(), "AUTOMATION_PROFILE_UNAVAILABLE");

    let opaque_unbounded = [OperationCapability {
        operation_id: "fixture.observe-row".to_owned(),
        version: 1,
        model_requirement: OperationModelRequirement::None,
        isolation: IsolationGuarantee::OpaqueUnbounded,
    }];
    let err2 = validate_workflow_for_mode(&def, ExecutionMode::DeterministicReplay, &opaque_unbounded)
        .expect_err("script non confiné ne peut être attesté zéro modèle");
    assert_eq!(err2.reason_code(), "AUTOMATION_PROFILE_UNAVAILABLE");
}
