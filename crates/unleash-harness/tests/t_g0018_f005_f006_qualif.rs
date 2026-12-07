// SPDX-License-Identifier: Apache-2.0
//! T-F005-007 (`REQ-WF-007`) & T-F006-005 (`REQ-COMP-005`) — plan Dev -> Merge sans étape
//! d'audit/test ajoutée, refus de sécurité distinct sur permission révoquée, et calcul/dépassement
//! exact des bornes statiques de boucles imbriquées.

#![expect(
    clippy::expect_used,
    reason = "Les fixtures contractuelles statiques sont des données de test figées"
)]

use serde_json::{Value, json};
use unleash_domain::{AgentId, CompletionPolicy, ModelPolicy, Revision};
use unleash_harness::ast::{Definition, NodeKind, NodeKindName, decode};
use unleash_harness::compiler::compile_workflow;
use unleash_harness::contract::{
    CompletionDecision, OnUnknown, RuleResult, RuleSeverity, SchemaCheck, SchemaVerdict,
    VerdictStatus, evaluate_completion, evaluate_schema_rule,
};
use unleash_harness::engine::automation::AutomationError;
use unleash_harness::engine::automation::replay::{EffectBarrierRegistry, authorize_action_grants};
use unleash_harness::engine::guard::{GuardTruth, ProjectionRead, evaluate_guard};
use unleash_harness::intent_compiler::{
    LocalWorkflowCompileError, compile_local_bindingless_workflow,
};
use unleash_harness::orchestration::closure::check as check_closure;
use unleash_harness::orchestration::decision::reduce as reduce_decision;
use unleash_harness::orchestration::{
    BudgetConstraintCheck, CheckedClosure, ClosureCheckInput, ClosureDecider, ClosureError,
    ClosureSubjectKind, ClosureVerdictKind, DecisionAuthority, DecisionError, DecisionProposal,
    EvidenceBundleCheck, SubjectLifecycle,
};
use unleash_harness::profile::Profile;
use unleash_harness::templates::{
    GuidedTemplateId, MAX_WORKFLOW_ACTIVATIONS, TemplateError, compile_template_from_value,
    compute_activation_bound,
};
use unleash_harness::values::ProjectionPath;

const MERGE_ONLY_WORKFLOW: &[u8] =
    include_bytes!("../../../.claude/examples/merge-only-workflow.json");

fn load_example(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("exemple JSON valide")
}

fn merge_only_catalogue() -> [(Value, Value); 2] {
    [
        (
            load_example(include_bytes!("../../../.claude/examples/role.json")),
            load_example(include_bytes!("../../../.claude/examples/skill.json")),
        ),
        (
            load_example(include_bytes!(
                "../../../.claude/examples/integration-role.json"
            )),
            load_example(include_bytes!(
                "../../../.claude/examples/integration-skill.json"
            )),
        ),
    ]
}

fn bindingless_v1_2_workflow(max_step_activations: u64, body: &Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "fixture.bounds.nested",
        "version": 1,
        "name": "Calcul de borne statique",
        "description": "Fixture sans liaison pour multiplication exacte de boucles et débordement.",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 3600,
            "max_step_activations": max_step_activations,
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
                "path": "/facts/done"
            }
        }
    }))
    .expect("sérialisation JSON de fixture")
}

fn local_action(id: &str, max_attempts: u64) -> Value {
    json!({
        "id": id,
        "kind": "action",
        "operation": { "id": "workflow.step.execute", "version": 1 },
        "contract_profile": { "id": "fixture.observation", "version": 1 },
        "scope_key": "workspace",
        "inputs": {
            "step": { "source": "literal", "value": id }
        },
        "timeout_seconds": 30,
        "max_attempts": max_attempts,
        "retry_policy": "never"
    })
}

fn local_repeat(id: &str, max_iterations: u64, body: &Value) -> Value {
    json!({
        "id": id,
        "kind": "repeat",
        "until": { "op": "exists", "path": "/facts/loop_done" },
        "max_iterations": max_iterations,
        "body": body
    })
}

fn local_for_each(
    id: &str,
    max_items: u64,
    batch_size: u64,
    body: &Value,
    after_batch: Option<&Value>,
) -> Value {
    let mut obj = json!({
        "id": id,
        "kind": "for_each",
        "items": { "source": "path", "path": "/input/rows" },
        "max_items": max_items,
        "batch_size": batch_size,
        "body": body
    });
    if let Some(after) = after_batch {
        obj.as_object_mut()
            .expect("objet JSON")
            .insert("after_batch".to_owned(), after.clone());
    }
    obj
}

fn assert_merge_only_plans_exclude_audit_and_test(def_v1: &Definition, def_v1_2: &Definition) {
    let v1_node_ids: Vec<&str> = def_v1.body().walk().map(|n| n.id().as_str()).collect();
    assert_eq!(v1_node_ids, vec!["delivery", "develop", "merge"]);
    for forbidden_step in ["test", "audit", "verify", "review", "lint"] {
        assert!(
            !v1_node_ids
                .iter()
                .any(|id| id.to_lowercase().contains(forbidden_step)),
            "aucune étape implicite `{forbidden_step}` ne doit être ajoutée au plan Dev -> Merge"
        );
    }

    let bindings_v1: Vec<&str> = def_v1.bindings().map(|(id, _)| id.as_str()).collect();
    assert_eq!(bindings_v1, vec!["developer", "integrator"]);

    let v1_2_node_ids: Vec<&str> = def_v1_2.body().walk().map(|n| n.id().as_str()).collect();
    assert_eq!(v1_2_node_ids, vec!["delivery", "develop", "merge"]);

    let steps = match def_v1_2.body().kind() {
        NodeKind::Sequence(seq) => seq
            .steps()
            .map(|s| (s.id().as_str(), s.kind_name()))
            .collect::<Vec<_>>(),
        other => {
            assert!(
                matches!(other, NodeKind::Sequence(_)),
                "corps inattendu : {other:?}"
            );
            Vec::new()
        }
    };
    assert_eq!(
        steps,
        vec![
            ("develop", NodeKindName::Task),
            ("merge", NodeKindName::Task),
        ]
    );
}

fn assert_merge_only_closure_allowed() {
    let granted = authorize_action_grants(
        &["git.integrate".to_owned()],
        &["git.inspect".to_owned(), "git.integrate".to_owned()],
        &["git.inspect".to_owned(), "git.integrate".to_owned()],
    )
    .expect("grant intégration actif");
    assert_eq!(granted, vec!["git.integrate".to_owned()]);

    let owner_id = AgentId::from_u128(0xF005_0007_0001);
    let closed = check_closure(&ClosureCheckInput {
        subject_kind: ClosureSubjectKind::Mission,
        policy: CompletionPolicy::OwnerAgent,
        subject_state: SubjectLifecycle::Active,
        expected_revision: Revision::new(2),
        reviewed_revision: Revision::new(2),
        current_revision: Revision::new(2),
        expected_owner_epoch: 1,
        current_owner_epoch: 1,
        subject_owner_agent_id: Some(owner_id),
        model_policy: ModelPolicy::AllowedBounded,
        verdict: ClosureVerdictKind::Accept,
        criteria_satisfied: true,
        has_unresolved_effects: false,
        is_quiescent: true,
        decider: ClosureDecider::Agent {
            principal_id: "agent:integrator",
            agent_id: owner_id,
            assignment_epoch: 1,
        },
        reason: "Dev et intégration terminés conformément au plan Dev -> Merge",
    })
    .expect("clôture owner_agent autorisée");
    assert_eq!(
        closed,
        CheckedClosure {
            resulting_state: "succeeded",
            human_override: false,
        }
    );
}

#[test]
fn t_f005_007_merge_only_plan_excludes_audit_and_test_steps_across_v1_and_v1_2() {
    let catalogue = merge_only_catalogue();
    let compiled_v1 =
        compile_workflow(MERGE_ONLY_WORKFLOW, &catalogue).expect("compile merge-only v1");
    assert_eq!(compiled_v1.profile, Profile::V1);
    assert!(compiled_v1.diagnostics.is_empty());
    let def_v1 = decode(&compiled_v1.normalized_bytes).expect("decode v1 plan");

    // Le template guidé Q-20 Dev -> Merge v1.2 produit exactement le même graphe sans test ni audit.
    let compiled_v1_2 = compile_template_from_value(
        GuidedTemplateId::DevMergeOnly,
        &json!({
            "repository_id": "repo-main",
            "change_request": "Implémenter le module puis merger sans étape d'audit",
            "base_snapshot": "refs/heads/main",
            "target_ref": "refs/heads/main"
        }),
    )
    .expect("compile DevMergeOnly v1.2");
    assert_eq!(compiled_v1_2.profile, Profile::V1_2);
    assert_merge_only_plans_exclude_audit_and_test(&def_v1, &compiled_v1_2.definition);

    // Observation attendue suffisante (`integrated == true`) -> clôture réussie sans exiger de rapport de test/audit.
    let integrated_true = json!(true);
    let read_integrated = |path: &ProjectionPath| match path.as_str() {
        "/results/delivery/outputs/integrated" => ProjectionRead::Present(&integrated_true),
        _ => ProjectionRead::Absent,
    };
    assert_eq!(
        evaluate_guard(def_v1.success_when(), &read_integrated),
        Ok(GuardTruth::True)
    );
    assert_eq!(
        evaluate_guard(compiled_v1_2.definition.success_when(), &read_integrated),
        Ok(GuardTruth::True)
    );

    let integration_schema = load_example(include_bytes!(
        "../../../.claude/examples/integration-skill.json"
    ))
    .get("output_schema")
    .expect("output_schema intégration")
    .clone();
    let observed_output = json!({
        "integrated": true,
        "target_ref": "refs/heads/main",
        "commit": "0123456789abcdef0123456789abcdef01234567",
        "observation_id": "obs-merge-001"
    });
    assert_eq!(
        evaluate_schema_rule(
            "json_schema",
            &json!({"target": "output"}),
            SchemaCheck {
                schema: &json!({"type": "object"}),
                instance: &json!({}),
            },
            SchemaCheck {
                schema: &integration_schema,
                instance: &observed_output,
            },
        ),
        Ok(SchemaVerdict::Pass)
    );
    assert_eq!(
        evaluate_completion(&[RuleResult {
            severity: RuleSeverity::Required,
            on_unknown: OnUnknown::Block,
            status: VerdictStatus::Pass,
        }])
        .completion(),
        CompletionDecision::Allowed
    );
    assert_merge_only_closure_allowed();
}

#[test]
fn t_f005_007_revoked_merge_permission_enforces_separate_security_denial() {
    // 1. La révocation du droit `git.integrate` dans le mandat courant bloque même si la
    //    procédure Dev -> Merge a déjà satisfait la forme attendue sans test ni audit.
    let learned_grants = vec!["git.inspect".to_owned(), "git.integrate".to_owned()];
    let current_mandate_after_revoke = vec!["git.inspect".to_owned()];
    let denied_grant = authorize_action_grants(
        &["git.integrate".to_owned()],
        &learned_grants,
        &current_mandate_after_revoke,
    )
    .unwrap_err();
    assert!(
        matches!(denied_grant, AutomationError::PermissionDenied { .. }),
        "révocation de `git.integrate` doit produire un refus de permission distinct : {denied_grant:?}"
    );

    // 2. La barrière d'effets interdit tout second dispatch après révocation / refus explicite.
    let mut barrier = EffectBarrierRegistry::default();
    barrier.mark_abandoned("mission:merge:git.integrate");
    let barrier_err = barrier
        .ensure_dispatchable("mission:merge:git.integrate")
        .unwrap_err();
    assert!(
        matches!(barrier_err, AutomationError::PermissionDenied { .. }),
        "la barrière d'effet doit préserver le refus de sécurité : {barrier_err:?}"
    );

    // 3. Même avec `criteria_satisfied: true`, un agent non-owner ou suspendu reçoit un refus
    //    d'autorité distinct (jamais `DoneNotMet` ni acceptation silencieuse).
    let real_owner = AgentId::from_u128(0xF005_0007_0010);
    let intruder = AgentId::from_u128(0xF005_0007_0011);
    let closure_err = check_closure(&ClosureCheckInput {
        subject_kind: ClosureSubjectKind::Mission,
        policy: CompletionPolicy::OwnerAgent,
        subject_state: SubjectLifecycle::Active,
        expected_revision: Revision::new(3),
        reviewed_revision: Revision::new(3),
        current_revision: Revision::new(3),
        expected_owner_epoch: 1,
        current_owner_epoch: 1,
        subject_owner_agent_id: Some(real_owner),
        model_policy: ModelPolicy::AllowedBounded,
        verdict: ClosureVerdictKind::Accept,
        criteria_satisfied: true,
        has_unresolved_effects: false,
        is_quiescent: true,
        decider: ClosureDecider::Agent {
            principal_id: "agent:revoked-integrator",
            agent_id: intruder,
            assignment_epoch: 1,
        },
        reason: "Tentative de merge après révocation",
    })
    .unwrap_err();
    assert!(
        matches!(closure_err, ClosureError::AuthorityDenied { .. }),
        "refus de sécurité distinct attendu sur clôture non habilitée : {closure_err:?}"
    );

    let decision_err = reduce_decision(&DecisionProposal {
        command_type: "ApproveMerge",
        reason: "Fusion demandée par principal suspendu",
        authority: DecisionAuthority::Agent {
            agent_id: real_owner,
            level: unleash_domain::AgentLevel::N,
            owner_epoch: 1,
            active: false,
        },
        required_min_level: Some(unleash_domain::AgentLevel::N),
        expected_agent_owner: Some(real_owner),
        human_override: false,
        subject_state: SubjectLifecycle::Active,
        expected_revision: Revision::new(3),
        current_revision: Revision::new(3),
        reviewed_revision: Some(Revision::new(3)),
        expected_owner_epoch: Some(1),
        current_owner_epoch: Some(1),
        model_calls_forbidden: false,
        requires_agent_decision: true,
        evidence: EvidenceBundleCheck::default(),
        budget: BudgetConstraintCheck::default(),
    })
    .unwrap_err();
    assert!(
        matches!(decision_err, DecisionError::AuthorityDenied { .. }),
        "principal suspendu doit être refusé pour autorité insuffisante : {decision_err:?}"
    );
}

#[test]
fn t_f006_005_static_bound_multiplication_exact_on_in_bounds_and_ceiling() {
    // Imbrication repeat(10) -> sequence([for_each(100, batch=25, body=3, after_batch=2), action(2)]) :
    //   B(for_each) = 1 + 100*3 + ceil(100/25)*2 = 309
    //   B(seq)      = 1 + 309 + 2 = 312
    //   B(repeat)   = 1 + 10 * 312 = 3121
    let process_body = local_action("process-item", 3);
    let flush_body = local_action("flush-batch", 2);
    let seq_body = json!({
        "id": "batch-seq",
        "kind": "sequence",
        "steps": [
            local_for_each("items-loop", 100, 25, &process_body, Some(&flush_body)),
            local_action("finalize-iteration", 2)
        ]
    });
    let nested_body = local_repeat("outer-repeat", 10, &seq_body);
    let bytes_nested = bindingless_v1_2_workflow(3121, &nested_body);
    let compiled_nested = compile_local_bindingless_workflow(&bytes_nested)
        .expect("compilation exacte avec borne imbriquée égale au budget 3121");
    assert_eq!(compiled_nested.bounds.activation_upper_bound, 3121);
    assert_eq!(compiled_nested.bounds.max_step_activations, 3121);
    let ast_nested = decode(&compiled_nested.normalized_bytes).expect("decode AST compilé");
    assert_eq!(
        compute_activation_bound(ast_nested.body()).expect("recalcul direct identique"),
        3121
    );

    // Frontière exacte au plafond global MAX_WORKFLOW_ACTIVATIONS = 100_000 :
    //   for_each(9999, batch=1000, body=action(10)) -> 1 + 9999 * 10 = 99_991
    //   sequence([for_each, tail_action(8)])         -> 1 + 99_991 + 8 = 100_000
    let work_body = local_action("work", 10);
    let ceiling_body = json!({
        "id": "ceiling-seq",
        "kind": "sequence",
        "steps": [
            local_for_each("ceiling-items", 9_999, 1_000, &work_body, None),
            local_action("tail", 8)
        ]
    });
    let bytes_ceiling = bindingless_v1_2_workflow(MAX_WORKFLOW_ACTIVATIONS, &ceiling_body);
    let compiled_ceiling = compile_local_bindingless_workflow(&bytes_ceiling)
        .expect("compilation à la borne exacte 100_000 autorisée");
    assert_eq!(
        compiled_ceiling.bounds.activation_upper_bound,
        MAX_WORKFLOW_ACTIVATIONS
    );
    assert_eq!(compiled_ceiling.bounds.max_step_activations, 100_000);
}

#[test]
fn t_f006_005_static_bound_overflow_and_ceiling_exceeded_refused() {
    // 1. Dépassement du budget déclaré (`actual = 2551 > limit = 2550`) sur boucles imbriquées
    //    `repeat(50) * repeat(50)` -> 1 + 50 * (1 + 50 * 1) = 2551 -> BoundOverflow exact.
    let leaf_action = local_action("leaf", 1);
    let inner_repeat = local_repeat("inner", 50, &leaf_action);
    let nested_repeat = local_repeat("outer", 50, &inner_repeat);
    let bytes_under_budget = bindingless_v1_2_workflow(2550, &nested_repeat);
    let overflow_err = compile_local_bindingless_workflow(&bytes_under_budget).unwrap_err();
    assert!(
        matches!(
            overflow_err,
            LocalWorkflowCompileError::BoundOverflow {
                actual: 2551,
                limit: 2550
            }
        ),
        "dépassement du budget déclaré doit retourner BoundOverflow(2551 > 2550) : {overflow_err:?}"
    );
    // Vérification symétrique avec budget exact = 2551.
    let compiled_exact =
        compile_local_bindingless_workflow(&bindingless_v1_2_workflow(2551, &nested_repeat))
            .expect("budget exact 2551 accepté");
    assert_eq!(compiled_exact.bounds.activation_upper_bound, 2551);

    // 2. Passage exact de la frontière 100_000 -> 100_001 (+1 tentative sur le tail).
    let work_action = local_action("work", 10);
    let over_ceiling_seq = json!({
        "id": "over-ceiling-seq",
        "kind": "sequence",
        "steps": [
            local_for_each("ceiling-items", 9_999, 1_000, &work_action, None),
            local_action("tail", 9)
        ]
    });
    let err_100_001 = compile_local_bindingless_workflow(&bindingless_v1_2_workflow(
        MAX_WORKFLOW_ACTIVATIONS,
        &over_ceiling_seq,
    ))
    .unwrap_err();
    assert!(
        matches!(
            err_100_001,
            LocalWorkflowCompileError::BoundLimitExceeded { .. }
        ),
        "100_001 doit dépasser le plafond statique 100_000 : {err_100_001:?}"
    );
    let def_over = decode(&bindingless_v1_2_workflow(
        MAX_WORKFLOW_ACTIVATIONS,
        &over_ceiling_seq,
    ))
    .expect("AST syntaxiquement valide avant contrôle statique");
    let template_err = compute_activation_bound(def_over.body()).unwrap_err();
    assert!(matches!(template_err, TemplateError::Compilation(_)));

    // 3. Multiplication de boucles imbriquées excédant 100_000 dans checked_bounded_mul :
    //    repeat(100) * repeat(100) * action(10) = 100_101 -> rejeté au calcul statique.
    let step_action = local_action("step", 10);
    let inner_max = local_repeat("inner-max", 100, &step_action);
    let mul_overflow = local_repeat("outer-max", 100, &inner_max);
    let err_mul = compile_local_bindingless_workflow(&bindingless_v1_2_workflow(
        MAX_WORKFLOW_ACTIVATIONS,
        &mul_overflow,
    ))
    .unwrap_err();
    assert!(
        matches!(
            err_mul,
            LocalWorkflowCompileError::BoundLimitExceeded { .. }
        ),
        "multiplication repeat(100)*repeat(100)*10 doit échouer par dépassement de borne : {err_mul:?}"
    );
}
