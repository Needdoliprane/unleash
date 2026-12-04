// SPDX-License-Identifier: Apache-2.0
//! Compilation déterministe des templates guidés Q-20 vers `unleash.workflow.v1.2` + RFC 8785.

use serde_json::{Value, json};
use unleash_domain::{ModelPolicy, Sha256Digest};

use crate::ast::{Definition, Node, NodeKind, decode};
use crate::compiler::{validate_local_references, validate_result_visibility};
use crate::engine::automation::{
    ExecutionMode, OperationCapability, builtin_replay_capabilities, domain_model_policy,
    validate_workflow_for_mode,
};
use crate::profile::Profile;

use super::params::{
    DevFeatureParams, DevMergeOnlyParams, GuidedTemplateParams, LearnBrowserParams,
    ReconcileCsvParams, ReplayRowsParams, SupervisedReportParams, validate_template_params,
};
use super::{GuidedTemplateCatalog, GuidedTemplateId, TemplateError};

/// Plafond absolu d'activations calculées pour une définition v1.2 (`workflow-data-iteration.md`).
pub const MAX_WORKFLOW_ACTIVATIONS: u64 = 100_000;

/// Définition `unleash.workflow.v1.2` compilée, canonisée (RFC 8785) et vérifiée.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledTemplateWorkflow {
    /// Identifiant du template source.
    pub template_id: GuidedTemplateId,
    /// Version du template source.
    pub template_version: u64,
    /// Empreinte de la spécification de template source.
    pub template_digest: Sha256Digest,
    /// Profil exact (`Profile::V1_2` = `unleash.workflow.v1.2`).
    pub profile: Profile,
    /// Politique modèle compilée.
    pub model_policy: ModelPolicy,
    /// Mode d'exécution associé.
    pub execution_mode: ExecutionMode,
    /// Octets JSON canoniques RFC 8785 de la définition compilée.
    pub normalized_bytes: Vec<u8>,
    /// Empreinte SHA-256 des octets canoniques.
    pub normalized_digest: Sha256Digest,
    /// Borne supérieure d'activations calculée statiquement.
    pub activation_upper_bound: u64,
    /// AST décodé et validé localement.
    pub definition: Definition,
}

/// Décode, valide et compile un objet JSON de paramètres vers `unleash.workflow.v1.2`.
///
/// # Errors
/// Retourne [`TemplateError`] en cas de paramètre invalide, d'incompatibilité ou de dépassement de borne.
pub fn compile_template_from_value(
    template_id: GuidedTemplateId,
    raw_params: &Value,
) -> Result<CompiledTemplateWorkflow, TemplateError> {
    let params = validate_template_params(template_id, raw_params)?;
    compile_template(template_id, &params)
}

/// Compile de manière purement déterministe un template Q-20 et ses paramètres validés
/// vers une définition `unleash.workflow.v1.2` canonique et son empreinte SHA-256 RFC 8785,
/// en validant les opérations contre [`builtin_replay_capabilities`] (fail-closed sous
/// `model_policy=forbidden`).
///
/// # Errors
/// Retourne [`TemplateError`] si les paramètres ne correspondent pas au template ou
/// si la définition compilée dépasse une borne ou une capacité du profil `v1.2`.
pub fn compile_template(
    template_id: GuidedTemplateId,
    params: &GuidedTemplateParams,
) -> Result<CompiledTemplateWorkflow, TemplateError> {
    let caps = builtin_replay_capabilities();
    compile_template_with_capabilities(template_id, params, &caps)
}

/// Variante de [`compile_template`] acceptant un catalogue explicite de capacités qualifiées.
///
/// # Errors
/// Retourne [`TemplateError`] si les paramètres ne correspondent pas au template, si une
/// opération requise manque sous `forbidden`, ou si une borne `v1.2` est dépassée.
pub fn compile_template_with_capabilities(
    template_id: GuidedTemplateId,
    params: &GuidedTemplateParams,
    capabilities: &[OperationCapability],
) -> Result<CompiledTemplateWorkflow, TemplateError> {
    if params.template_id() != template_id {
        return Err(TemplateError::ParameterTemplateMismatch {
            expected: template_id,
            actual: params.template_id(),
        });
    }
    params.validate()?;

    let spec = GuidedTemplateCatalog::get(template_id);
    let document = build_workflow_json(params)?;
    let normalized_bytes =
        serde_jcs::to_vec(&document).map_err(|err| TemplateError::Compilation(err.to_string()))?;
    let normalized_digest = Sha256Digest::from_bytes(&normalized_bytes);

    let definition =
        decode(&normalized_bytes).map_err(|err| TemplateError::Compilation(err.to_string()))?;
    if definition.profile() != Profile::V1_2 {
        return Err(TemplateError::Compilation(
            "le compilateur de templates exige le profil v1.2".to_owned(),
        ));
    }

    let local_diags = validate_local_references(&definition);
    if let Some(first) = local_diags.first() {
        return Err(TemplateError::Compilation(format!(
            "référence locale invalide à {} ({:?})",
            first.pointer, first.problem
        )));
    }
    let vis_diags = validate_result_visibility(&definition);
    if let Some(first) = vis_diags.first() {
        return Err(TemplateError::Compilation(format!(
            "visibilité de résultat invalide à {} ({:?})",
            first.pointer, first.problem
        )));
    }

    validate_workflow_for_mode(&definition, spec.default_mode, capabilities)
        .map_err(|err| TemplateError::Compilation(err.to_string()))?;

    let activation_upper_bound = compute_activation_bound(definition.body())?;
    let max_budget = definition.budget().max_step_activations().get();
    if activation_upper_bound > max_budget {
        return Err(TemplateError::Compilation(format!(
            "borne d'activations {activation_upper_bound} supérieure au budget {max_budget}"
        )));
    }

    let model_policy = definition
        .model_policy()
        .map(domain_model_policy)
        .ok_or_else(|| {
            TemplateError::Compilation("model_policy absente du workflow compilé".to_owned())
        })?;

    Ok(CompiledTemplateWorkflow {
        template_id,
        template_version: spec.version,
        template_digest: spec.spec_digest,
        profile: Profile::V1_2,
        model_policy,
        execution_mode: spec.default_mode,
        normalized_bytes,
        normalized_digest,
        activation_upper_bound,
        definition,
    })
}

/// Calcule la borne statique d'activations d'un nœud AST `v1.2` en arithmétique vérifiée
/// (`B(for_each) = 1 + n * B(body) + ceil(n / b) * B(after_batch)`), plafonnée à `100_000`.
///
/// # Errors
/// Retourne [`TemplateError::Compilation`] en cas de dépassement arithmétique ou au-delà de `100_000`.
pub fn compute_activation_bound(node: &Node) -> Result<u64, TemplateError> {
    let bound = match node.kind() {
        NodeKind::Action(action) => action.max_attempts().get(),
        NodeKind::Task(task) => task.max_attempts().get(),
        NodeKind::Fail(_) => 1,
        NodeKind::Sequence(seq) => {
            let mut sum = 1_u64;
            for step in seq.steps() {
                sum = checked_bounded_add(sum, compute_activation_bound(step)?)?;
            }
            sum
        }
        NodeKind::Parallel(par) => {
            let mut sum = 1_u64;
            for branch in par.branches() {
                sum = checked_bounded_add(sum, compute_activation_bound(branch)?)?;
            }
            sum
        }
        NodeKind::Choice(choice) => {
            let mut branch_max = compute_activation_bound(choice.otherwise())?;
            for case in choice.cases() {
                branch_max = branch_max.max(compute_activation_bound(case.then())?);
            }
            checked_bounded_add(1, branch_max)?
        }
        NodeKind::Repeat(repeat) => {
            let body_bound = compute_activation_bound(repeat.body())?;
            let iters = repeat.max_iterations().get();
            let total_body = checked_bounded_mul(iters, body_bound)?;
            checked_bounded_add(1, total_body)?
        }
        NodeKind::ForEach(fe) => {
            let n = fe.max_items().get();
            let b = fe.batch_size().get();
            let body_bound = compute_activation_bound(fe.body())?;
            let items_cost = checked_bounded_mul(n, body_bound)?;
            let batch_count = n.div_ceil(b);
            let after_cost = match fe.after_batch() {
                Some(after) => checked_bounded_mul(batch_count, compute_activation_bound(after)?)?,
                None => 0,
            };
            let inner = checked_bounded_add(items_cost, after_cost)?;
            checked_bounded_add(1, inner)?
        }
    };
    if bound > MAX_WORKFLOW_ACTIVATIONS {
        return Err(TemplateError::Compilation(format!(
            "borne statique {bound} supérieure au plafond {MAX_WORKFLOW_ACTIVATIONS}"
        )));
    }
    Ok(bound)
}

fn checked_bounded_add(a: u64, b: u64) -> Result<u64, TemplateError> {
    a.checked_add(b)
        .filter(|val| *val <= MAX_WORKFLOW_ACTIVATIONS)
        .ok_or_else(|| {
            TemplateError::Compilation(format!(
                "dépassement de borne d'activations (> {MAX_WORKFLOW_ACTIVATIONS})"
            ))
        })
}

fn checked_bounded_mul(a: u64, b: u64) -> Result<u64, TemplateError> {
    a.checked_mul(b)
        .filter(|val| *val <= MAX_WORKFLOW_ACTIVATIONS)
        .ok_or_else(|| {
            TemplateError::Compilation(format!(
                "dépassement de borne d'activations (> {MAX_WORKFLOW_ACTIVATIONS})"
            ))
        })
}

fn build_workflow_json(params: &GuidedTemplateParams) -> Result<Value, TemplateError> {
    match params {
        GuidedTemplateParams::ReconcileCsv(p) => Ok(build_reconcile_csv(p)),
        GuidedTemplateParams::ReplayRows(p) => build_replay_rows(p),
        GuidedTemplateParams::SupervisedReport(p) => Ok(build_supervised_report(p)),
        GuidedTemplateParams::LearnBrowser(p) => Ok(build_learn_browser(p)),
        GuidedTemplateParams::DevMergeOnly(p) => Ok(build_dev_merge_only(p)),
        GuidedTemplateParams::DevFeature(p) => Ok(build_dev_feature(p)),
    }
}

fn build_reconcile_csv(p: &ReconcileCsvParams) -> Value {
    json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "demo.reconcile.csv",
        "version": 1,
        "name": "Rapprochement de deux exports CSV",
        "description": "Procédure compilée depuis template.reconcile-csv sans appel modèle.",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 120,
            "max_step_activations": 10,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "compare",
            "kind": "action",
            "operation": { "id": "demo.data.reconcile", "version": 1 },
            "contract_profile": { "id": "demo.contract.reconciliation", "version": 1 },
            "scope_key": "selected.exports",
            "inputs": {
                "data_revision": { "source": "path", "path": "/input/data_revision_id" },
                "left_source": { "source": "literal", "value": p.left_source.as_str() },
                "right_source": { "source": "literal", "value": p.right_source.as_str() },
                "join_key": { "source": "literal", "value": p.join_key },
                "compare_columns": { "source": "literal", "value": p.compare_columns },
                "amount_columns": { "source": "literal", "value": p.amount_columns },
                "separator": { "source": "literal", "value": p.separator.as_str() },
                "amount_unit": { "source": "literal", "value": "minor_currency_unit" },
                "duplicate_policy": { "source": "literal", "value": p.duplicate_policy.as_str() },
                "max_items": { "source": "literal", "value": p.max_items },
                "max_bytes": { "source": "literal", "value": p.max_bytes }
            },
            "timeout_seconds": 90,
            "max_attempts": 1,
            "retry_policy": "never"
        },
        "completion": {
            "success_when": {
                "op": "eq",
                "path": "/results/compare/outputs/report_complete",
                "value": true
            }
        }
    })
}

fn build_replay_rows(p: &ReplayRowsParams) -> Result<Value, TemplateError> {
    let n = u64::from(p.max_items);
    let b = u64::from(p.batch_size);
    let batch_count = n.div_ceil(b);
    let base_activations = checked_bounded_add(1, checked_bounded_add(n, batch_count)?)?;
    // Marge bornée pour absorber des relances explicites autorisées (`accept_risk_retry` /
    // `confirmed_failure_no_effect`) sans condamner un run saturant `max_items`.
    let retry_margin = n.saturating_add(batch_count).div_ceil(10).clamp(2, 64);
    let max_step_activations = base_activations
        .saturating_add(retry_margin)
        .min(MAX_WORKFLOW_ACTIVATIONS);
    Ok(json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "fixture.rows-replay",
        "version": 1,
        "name": "Parcours borné des lignes",
        "description": "Procédure v1.2 for_each compilée depuis template.replay-rows sous model_policy=forbidden.",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 86400,
            "max_step_activations": max_step_activations,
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
            "max_items": p.max_items,
            "batch_size": p.batch_size,
            "body": {
                "id": "observe-row",
                "kind": "action",
                "operation": {
                    "id": p.procedure_id.as_str(),
                    "version": p.procedure_version
                },
                "contract_profile": { "id": "fixture.observation", "version": 1 },
                "scope_key": p.target_scope.as_str(),
                "inputs": {
                    "data_source": { "source": "literal", "value": p.data_source.as_str() },
                    "row": { "source": "path", "path": "/items/rows/value" },
                    "index": { "source": "path", "path": "/items/rows/index" },
                    "item_digest": { "source": "path", "path": "/items/rows/item_digest" }
                },
                "timeout_seconds": 30,
                "max_attempts": 1,
                "retry_policy": "never"
            },
            "after_batch": {
                "id": "record-batch",
                "kind": "action",
                "operation": { "id": "fixture.record-batch", "version": 1 },
                "contract_profile": { "id": "fixture.observation", "version": 1 },
                "scope_key": p.target_scope.as_str(),
                "inputs": {
                    "batch": { "source": "path", "path": "/items/rows/batch" }
                },
                "timeout_seconds": 30,
                "max_attempts": 1,
                "retry_policy": "never"
            }
        },
        "completion": {
            "success_when": {
                "op": "eq",
                "path": "/results/rows/outputs/all_items_completed",
                "value": true
            }
        }
    }))
}

fn build_supervised_report(p: &SupervisedReportParams) -> Value {
    json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "demo.supervised.report",
        "version": 1,
        "name": "Rapport avec revue de bloc",
        "description": "Procédure v1.2 supervisée par blocs avec checkpoint leader_decision borné.",
        "model_policy": "allowed_bounded",
        "bindings": {
            "supervisor": {
                "mode": "fixed",
                "role": { "id": "role.automation.supervisor", "version": 1 }
            }
        },
        "budget": {
            "max_duration_seconds": 120,
            "max_step_activations": 10,
            "max_llm_calls": p.max_llm_calls,
            "max_output_tokens": 2048,
            "max_cost_microusd": p.max_cost_microusd,
            "max_agent_executions": 1,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "supervised-report",
            "kind": "sequence",
            "steps": [
                {
                    "id": "observe",
                    "kind": "action",
                    "operation": { "id": "demo.data.observe", "version": 1 },
                    "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                    "scope_key": "selected.exports",
                    "inputs": {
                        "data_revision": { "source": "path", "path": "/input/data_revision_id" },
                        "data_source": { "source": "literal", "value": p.data_source.as_str() },
                        "checkpoint_batch_size": { "source": "literal", "value": p.checkpoint_batch_size }
                    },
                    "timeout_seconds": 30,
                    "max_attempts": 1,
                    "retry_policy": "read_only"
                },
                {
                    "id": "review",
                    "kind": "task",
                    "binding": "supervisor",
                    "task_type": "leader_decision",
                    "scope_key": "selected.exports",
                    "inputs": {
                        "review_target": "observe",
                        "report_title": p.report_title
                    },
                    "timeout_seconds": 30,
                    "max_attempts": 1
                },
                {
                    "id": "decision",
                    "kind": "choice",
                    "cases": [
                        {
                            "when": {
                                "op": "all",
                                "terms": [
                                    { "op": "eq", "path": "/results/review/outputs/decision", "value": "continue" },
                                    { "op": "eq", "path": "/results/observe/outputs/safe_to_continue", "value": true },
                                    { "op": "eq", "path": "/results/observe/outputs/effect_state", "value": "none" }
                                ]
                            },
                            "then": {
                                "id": "render",
                                "kind": "action",
                                "operation": { "id": "demo.data.render", "version": 1 },
                                "contract_profile": { "id": "demo.contract.render", "version": 1 },
                                "scope_key": "selected.exports",
                                "inputs": {
                                    "observation": { "source": "path", "path": "/results/observe/outputs" },
                                    "report_title": { "source": "literal", "value": p.report_title }
                                },
                                "timeout_seconds": 30,
                                "max_attempts": 1,
                                "retry_policy": "never"
                            }
                        }
                    ],
                    "otherwise": {
                        "id": "hold",
                        "kind": "fail",
                        "code": "SUPERVISION_REQUIRES_FOLLOWUP",
                        "message": "Le résultat ou la décision demande une réconciliation, correction ou escalade distincte autorisée."
                    }
                }
            ]
        },
        "completion": {
            "success_when": {
                "op": "eq",
                "path": "/results/supervised-report/outputs/report_complete",
                "value": true
            }
        }
    })
}

fn build_learn_browser(p: &LearnBrowserParams) -> Value {
    let sample = p
        .sample_data_source
        .as_ref()
        .map_or(Value::Null, |path| Value::String(path.as_str().to_owned()));
    json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "automation.learn-browser",
        "version": 1,
        "name": "Préparer une procédure navigateur",
        "description": "Job de conception LearnAutomation borné produisant un brouillon inspectable.",
        "model_policy": "allowed_bounded",
        "bindings": {
            "designer": {
                "mode": "fixed",
                "role": { "id": "role.automation.designer", "version": 1 }
            }
        },
        "budget": {
            "max_duration_seconds": 1800,
            "max_step_activations": 20,
            "max_llm_calls": 10,
            "max_output_tokens": 16384,
            "max_cost_microusd": p.max_cost_microusd,
            "max_agent_executions": 1,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "learn-browser",
            "kind": "sequence",
            "steps": [
                {
                    "id": "observe-target",
                    "kind": "action",
                    "operation": { "id": "browser.observe.origin", "version": 1 },
                    "contract_profile": { "id": "browser.contract.observe", "version": 1 },
                    "scope_key": "browser.target",
                    "inputs": {
                        "target_origin": { "source": "literal", "value": p.target_origin.as_str() },
                        "sample_data_source": { "source": "literal", "value": sample }
                    },
                    "timeout_seconds": 60,
                    "max_attempts": 1,
                    "retry_policy": "read_only"
                },
                {
                    "id": "synthesize-procedure",
                    "kind": "task",
                    "binding": "designer",
                    "task_type": "execute_skill",
                    "scope_key": "browser.design",
                    "inputs": {
                        "target_origin": p.target_origin.as_str(),
                        "objective": p.objective
                    },
                    "timeout_seconds": 300,
                    "max_attempts": 1
                },
                {
                    "id": "verify-candidate",
                    "kind": "action",
                    "operation": { "id": "automation.draft.validate", "version": 1 },
                    "contract_profile": { "id": "automation.contract.draft", "version": 1 },
                    "scope_key": "browser.design",
                    "inputs": {
                        "candidate": { "source": "path", "path": "/results/synthesize-procedure/outputs" }
                    },
                    "timeout_seconds": 60,
                    "max_attempts": 1,
                    "retry_policy": "read_only"
                }
            ]
        },
        "completion": {
            "success_when": {
                "op": "eq",
                "path": "/results/learn-browser/outputs/draft_ready",
                "value": true
            }
        }
    })
}

fn build_dev_merge_only(p: &DevMergeOnlyParams) -> Value {
    json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "workflow.merge-only",
        "version": 1,
        "name": "Développement puis merge",
        "description": "Workflow Dev → Merge compilé en v1.2, sans test ni audit supplémentaire imposé.",
        "model_policy": "allowed_bounded",
        "bindings": {
            "developer": {
                "mode": "fixed",
                "role": { "id": "role.repository.developer", "version": 1 }
            },
            "integrator": {
                "mode": "fixed",
                "role": { "id": "role.repository.integrator", "version": 1 }
            }
        },
        "budget": {
            "max_duration_seconds": 14400,
            "max_step_activations": 100,
            "max_llm_calls": 100,
            "max_output_tokens": 1_000_000,
            "max_cost_microusd": 20_000_000,
            "max_agent_executions": 5,
            "max_concurrent_action_executions": 0
        },
        "body": {
            "id": "delivery",
            "kind": "sequence",
            "steps": [
                {
                    "id": "develop",
                    "kind": "task",
                    "binding": "developer",
                    "task_type": "execute_skill",
                    "scope_key": "implementation",
                    "inputs": {
                        "repository_id": p.repository_id.as_str(),
                        "change_request": p.change_request,
                        "base_snapshot": p.base_snapshot
                    },
                    "timeout_seconds": 1800,
                    "max_attempts": 2
                },
                {
                    "id": "merge",
                    "kind": "task",
                    "binding": "integrator",
                    "task_type": "integrate",
                    "scope_key": "integration",
                    "inputs": {
                        "source_missions": ["fixture-mission-current"],
                        "target_ref": p.target_ref.as_str()
                    },
                    "timeout_seconds": 1800,
                    "max_attempts": 2
                }
            ]
        },
        "completion": {
            "success_when": {
                "op": "eq",
                "path": "/results/delivery/outputs/integrated",
                "value": true
            }
        }
    })
}

fn build_dev_feature_branches(p: &DevFeatureParams) -> Value {
    json!({
        "id": "build",
        "kind": "parallel",
        "join": "all",
        "branches": [
            {
                "id": "develop-api",
                "kind": "task",
                "binding": "developer",
                "task_type": "execute_skill",
                "scope_key": "api",
                "inputs": {
                    "repository_id": p.repository_id.as_str(),
                    "change_request": p.api_change_request,
                    "base_snapshot": p.base_snapshot
                },
                "timeout_seconds": 1800,
                "max_attempts": 2
            },
            {
                "id": "develop-ui",
                "kind": "task",
                "binding": "developer",
                "task_type": "execute_skill",
                "scope_key": "ui",
                "inputs": {
                    "repository_id": p.repository_id.as_str(),
                    "change_request": p.ui_change_request,
                    "base_snapshot": p.base_snapshot
                },
                "timeout_seconds": 1800,
                "max_attempts": 2
            }
        ]
    })
}

fn build_dev_feature(p: &DevFeatureParams) -> Value {
    json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "workflow.feature",
        "version": 1,
        "name": "Feature parallèle et intégration décidée",
        "description": "Développement parallèle API/UI, jugement N+1 puis intégration contrôlée.",
        "model_policy": "allowed_bounded",
        "bindings": {
            "developer": {
                "mode": "fixed",
                "role": { "id": "role.repository.developer", "version": 1 }
            },
            "leader": {
                "mode": "fixed",
                "role": { "id": "role.mission.leader", "version": 1 }
            },
            "integrator": {
                "mode": "late",
                "level": "N",
                "capability_ceiling": ["git.inspect", "git.integrate", "registry.search"],
                "contract_profile": { "id": "contract.repository.integrate", "version": 1 }
            }
        },
        "budget": {
            "max_duration_seconds": 14400,
            "max_step_activations": 100,
            "max_llm_calls": 100,
            "max_output_tokens": 1_000_000,
            "max_cost_microusd": 20_000_000,
            "max_agent_executions": 5,
            "max_concurrent_action_executions": 0
        },
        "body": {
            "id": "delivery",
            "kind": "sequence",
            "steps": [
                build_dev_feature_branches(p),
                {
                    "id": "leader-check",
                    "kind": "task",
                    "binding": "leader",
                    "task_type": "leader_decision",
                    "scope_key": "mission",
                    "inputs": {
                        "review_target": "build"
                    },
                    "timeout_seconds": 1800,
                    "max_attempts": 2
                },
                {
                    "id": "decision",
                    "kind": "choice",
                    "cases": [
                        {
                            "when": {
                                "op": "eq",
                                "path": "/results/leader-check/outputs/decision",
                                "value": "accept"
                            },
                            "then": {
                                "id": "merge",
                                "kind": "task",
                                "binding": "integrator",
                                "task_type": "integrate",
                                "scope_key": "integration",
                                "inputs": {
                                    "source_missions": ["fixture-mission-api", "fixture-mission-ui"],
                                    "target_ref": p.target_ref.as_str()
                                },
                                "timeout_seconds": 1800,
                                "max_attempts": 2
                            }
                        }
                    ],
                    "otherwise": {
                        "id": "reject",
                        "kind": "fail",
                        "code": "LEADER_REJECTED",
                        "message": "Une correction ou une escalade doit être décidée avant un autre run"
                    }
                }
            ]
        },
        "completion": {
            "success_when": {
                "op": "eq",
                "path": "/results/delivery/outputs/integrated",
                "value": true
            }
        }
    })
}
