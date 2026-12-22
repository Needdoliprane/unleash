// SPDX-License-Identifier: Apache-2.0
//! Évaluation dry-run et validation d'un brouillon d'automatisation (`REQ-AUTO-002`,
//! `REQ-AUTO-003`, `REQ-AUTO-004`, `REQ-AUTO-015`, `REQ-AUTO-016`) avec strictement zéro effet externe.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use unleash_domain::{ModelPolicy, Sha256Digest};

use crate::ast::{NodeKind, TaskType};
use crate::contract::{OnUnknown, RuleResult, RuleSeverity, VerdictStatus, evaluate_completion};
use crate::profile::Profile;
use crate::templates::{
    GuidedTemplateCatalog, GuidedTemplateId, GuidedTemplateParams, compile_template,
    validate_template_params,
};

use super::csv::{CsvParseProfile, CsvSchema, import_csv_revision};
use super::replay::{
    ActionInvocationOutcome, BatchSummary, EffectBarrierRegistry, EffectStatus, ReconcileCsvConfig,
    ReplayActionPort, ReplayExecutionBudget, TargetObservation, execute_for_each_replay,
    execute_reconcile_csv,
};
use super::supervision::{
    BlockSpec, CheckpointPolicy, EffectState, ObservationReport, SupervisionBudget,
    SupervisionSession, SupervisionState, SupervisorDecision,
};
use super::{
    AutomationError, ExecutionMode, ModelCallOutcome, ModelCallPort, ModelCallRequest,
    ModelDispatchGate, ModelRequestKind, NullModelPort, canonical_jcs_digest,
    validate_workflow_mode,
};

mod verdict_status_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::contract::VerdictStatus;

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "Signature &VerdictStatus imposée par #[serde(with)]"
    )]
    pub(super) fn serialize<S>(status: &VerdictStatus, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let tag = match status {
            VerdictStatus::Pass => "pass",
            VerdictStatus::Fail => "fail",
            VerdictStatus::Unknown => "unknown",
        };
        serializer.serialize_str(tag)
    }

    pub(super) fn deserialize<'de, D>(deserializer: D) -> Result<VerdictStatus, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        match raw.as_str() {
            "pass" => Ok(VerdictStatus::Pass),
            "fail" => Ok(VerdictStatus::Fail),
            "unknown" => Ok(VerdictStatus::Unknown),
            other => Err(serde::de::Error::unknown_variant(
                other,
                &["pass", "fail", "unknown"],
            )),
        }
    }
}

/// Jeu d'échantillons fourni pour exécuter le dry-run déterministe sans effet externe.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EvaluationSampleData {
    /// Validation structurelle, compilation v1.2 et contrôle des bornes sans jeu de lignes.
    None,
    /// Exécution dry-run du rapprochement sur deux CSV d'échantillon.
    ReconcileCsv {
        /// Octets CSV de référence (gauche).
        left_csv: Vec<u8>,
        /// Octets CSV comparés (droite).
        right_csv: Vec<u8>,
    },
    /// Exécution dry-run du parcours borné `for_each` sur un CSV d'échantillon.
    ReplayRows {
        /// Octets CSV d'échantillon.
        rows_csv: Vec<u8>,
    },
    /// Exécution dry-run du parcours borné `for_each` avec profil explicite (`CSV` `,` ou `;`).
    ReplayRowsProfiled {
        /// Octets CSV d'échantillon.
        rows_csv: Vec<u8>,
        /// Profil de parsing explicite (sans auto-détection).
        profile: CsvParseProfile,
        /// Schéma de la révision utilisée par le replay mécanique.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        schema: Option<CsvSchema>,
    },
    /// Simulation dry-run d'une séquence de blocs supervisés avec observations/décisions de fixture.
    SupervisedSample {
        /// Spécification des blocs mécaniques.
        blocks: Vec<BlockSpec>,
        /// Observations collectées par bloc.
        observations: Vec<ObservationReport>,
        /// Décisions attendues pour les blocs `LeaderReview`.
        decisions: Vec<SupervisorDecision>,
        /// Budget de supervision déclaré.
        budget: SupervisionBudget,
    },
}

/// Assertions optionnelles du générateur ou d'une évaluation antérieure pour détecter les contradictions (`REQ-AUTO-002`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluationClaimCheck {
    /// Indique si le générateur ou la trace prétend avoir réussi.
    pub claimed_success: bool,
    /// Résultat métier attendu par le claim sur le jeu d'échantillons.
    pub expected_all_matched: Option<bool>,
    /// Empreinte de candidat rattachée à une évaluation antérieure (détecte les preuves périmées).
    pub evaluated_candidate_digest: Option<Sha256Digest>,
}

/// Requête fermée d'évaluation dry-run d'un brouillon d'automatisation (`EvaluateAutomationDraft`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationEvaluationRequest {
    /// Identifiant du brouillon évalué.
    pub draft_id: String,
    /// Révision exacte du brouillon évalué.
    pub draft_revision: u64,
    /// Identifiant du template guidé Q-20.
    pub template_id: GuidedTemplateId,
    /// Paramètres bruts à valider de façon fermée.
    pub parameters: Value,
    /// Mode d'exécution visé pour cette évaluation.
    pub requested_mode: ExecutionMode,
    /// Politique modèle demandée.
    pub requested_model_policy: ModelPolicy,
    /// Empreinte `unleash.workflow.v1.2` attendue pour la garde de non-dérive.
    pub expected_compiled_digest: Option<Sha256Digest>,
    /// Échantillons synthétiques pour le dry-run sans effet externe.
    pub sample_data: EvaluationSampleData,
    /// Claims éventuels à confronter à l'oracle indépendant.
    pub claim_check: Option<EvaluationClaimCheck>,
}

/// Verdict élémentaire d'un contrôle d'évaluation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluationCheckVerdict {
    /// Identifiant stable du contrôle.
    pub check_id: String,
    /// Libellé lisible du contrôle.
    pub label: String,
    /// Statut (`pass`, `fail`, `unknown`).
    #[serde(with = "verdict_status_serde")]
    pub status: VerdictStatus,
    /// Code raison normalisé en cas d'échec ou de blocage.
    pub reason_code: Option<String>,
    /// Détail factuel du contrôle.
    pub detail: String,
}

/// Résumé des bornes calculées du workflow compilé.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluationBoundsSummary {
    /// Borne supérieure statique d'activations calculée.
    pub activation_upper_bound: u64,
    /// Plafond d'activations du budget compilé.
    pub max_step_activations: u64,
    /// Plafond d'éléments `for_each` ou CSV.
    pub max_items: u64,
    /// Plafond d'octets d'entrée.
    pub max_bytes: u64,
}

/// Résumé structuré directement exploitable par GUI, TUI et CLI (`REQ-AUTO-016`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluationHumanSummary {
    /// Phrase de synthèse.
    pub headline: String,
    /// Libellé du mode et politique modèle effective.
    pub mode_label: String,
    /// Avertissement explicite sur l'absence d'effet externe durant ce dry-run.
    pub effect_warning: String,
    /// Actions suivantes autorisées à afficher au client.
    pub next_actions: Vec<String>,
}

/// Rapport fermé et déterministe produit par `evaluate_automation_draft` (`REQ-AUTO-002`, `015`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationEvaluationReport {
    /// Version du schéma du rapport d'évaluation.
    pub schema_version: String,
    /// Identifiant du brouillon évalué.
    pub draft_id: String,
    /// Révision exacte du brouillon évalué.
    pub draft_revision: u64,
    /// Identifiant du template source.
    pub template_id: GuidedTemplateId,
    /// Empreinte du template Q-20 source.
    pub template_digest: Sha256Digest,
    /// Profil cible (`unleash.workflow.v1.2`).
    pub compiled_workflow_profile: String,
    /// Empreinte SHA-256 RFC 8785 du workflow `v1.2` compilé (si la compilation a réussi).
    pub compiled_workflow_digest: Option<Sha256Digest>,
    /// Mode d'exécution évalué.
    pub execution_mode: ExecutionMode,
    /// Politique modèle effective.
    pub model_policy: ModelPolicy,
    /// Toujours `true` : un snapshot d'évaluation n'est jamais une version publiée opérationnelle.
    pub qualification_only: bool,
    /// Nombre d'effets externes émis pendant le dry-run (garanti `0`).
    pub external_effects_count: u64,
    /// Nombre d'appels modèle réels durant le dry-run (`0` garanti sous replay/dry-run).
    pub model_dispatch_count: u64,
    /// Nombre de tentatives d'appel modèle refusées.
    pub model_denied_attempt_count: u64,
    /// Bornes calculées lors de la compilation `v1.2`.
    pub bounds_summary: Option<EvaluationBoundsSummary>,
    /// Verdicts détaillés par contrôle.
    pub checks: Vec<EvaluationCheckVerdict>,
    /// Contradictions conservées entre trace/claim et oracle indépendant.
    pub contradictions: Vec<String>,
    /// Verdict global consolidé par le moteur de contrats.
    #[serde(with = "verdict_status_serde")]
    pub overall_verdict: VerdictStatus,
    /// Indique si les gates permettent la publication atomique de ce candidat.
    pub publish_eligible: bool,
    /// Résumé exploitable par GUI/TUI/CLI sans logique métier côté client.
    pub summary: EvaluationHumanSummary,
    /// Empreinte SHA-256 RFC 8785 du rapport complet.
    pub report_digest: Sha256Digest,
}

#[derive(Serialize)]
struct EvaluationDigestBody<'a> {
    schema_version: &'a str,
    draft_id: &'a str,
    draft_revision: u64,
    template_id: GuidedTemplateId,
    template_digest: Sha256Digest,
    compiled_workflow_profile: &'a str,
    compiled_workflow_digest: Option<Sha256Digest>,
    execution_mode: ExecutionMode,
    model_policy: ModelPolicy,
    qualification_only: bool,
    external_effects_count: u64,
    model_dispatch_count: u64,
    model_denied_attempt_count: u64,
    bounds_summary: &'a Option<EvaluationBoundsSummary>,
    checks: &'a [EvaluationCheckVerdict],
    contradictions: &'a [String],
    #[serde(with = "verdict_status_serde")]
    overall_verdict: VerdictStatus,
    publish_eligible: bool,
    summary: &'a EvaluationHumanSummary,
}

impl AutomationEvaluationReport {
    /// Vérifie l'empreinte canonique RFC 8785 du rapport d'évaluation.
    #[must_use]
    pub fn verify_digest(&self) -> bool {
        let body = EvaluationDigestBody {
            schema_version: &self.schema_version,
            draft_id: &self.draft_id,
            draft_revision: self.draft_revision,
            template_id: self.template_id,
            template_digest: self.template_digest,
            compiled_workflow_profile: &self.compiled_workflow_profile,
            compiled_workflow_digest: self.compiled_workflow_digest,
            execution_mode: self.execution_mode,
            model_policy: self.model_policy,
            qualification_only: self.qualification_only,
            external_effects_count: self.external_effects_count,
            model_dispatch_count: self.model_dispatch_count,
            model_denied_attempt_count: self.model_denied_attempt_count,
            bounds_summary: &self.bounds_summary,
            checks: &self.checks,
            contradictions: &self.contradictions,
            overall_verdict: self.overall_verdict,
            publish_eligible: self.publish_eligible,
            summary: &self.summary,
        };
        canonical_jcs_digest(&body).is_ok_and(|digest| digest == self.report_digest)
    }
}

#[derive(Default)]
struct DryRunCounters {
    external_effects_count: u64,
    model_denied_attempt_count: u64,
}

#[derive(Default)]
struct DryRunReplayPort {
    mutations_executed: u64,
}

impl ReplayActionPort for DryRunReplayPort {
    fn execute_item(
        &mut self,
        step_id: &str,
        index: usize,
        _item: &Value,
        _scope_key: &str,
    ) -> Result<ActionInvocationOutcome, AutomationError> {
        let mutation_count = 0_u64;
        self.mutations_executed = self.mutations_executed.saturating_add(mutation_count);
        Ok(ActionInvocationOutcome {
            target: TargetObservation::UniqueMatch {
                target_id: format!("dry-run:{step_id}:{index}"),
                business_identity: format!("dry-run-item-{index}"),
            },
            effect: EffectStatus::Succeeded,
            mutation_count,
        })
    }

    fn execute_batch_hook(
        &mut self,
        _step_id: &str,
        _batch: &BatchSummary,
    ) -> Result<(), AutomationError> {
        Ok(())
    }
}

/// Valide un brouillon d'automatisation (template, paramètres fermés, politique modèle, bornes et
/// garde de non-dérive sur `unleash.workflow.v1.2`) puis exécute un dry-run déterministe sur
/// échantillons avec strictement zéro effet externe.
///
/// # Errors
/// Retourne [`AutomationError::InputInvalid`] uniquement si `draft_id` est vide ou si
/// `draft_revision == 0`. Les rejets de paramètres, dérive ou contradictions oracle sont consignés
/// de manière déterministe dans [`AutomationEvaluationReport`].
#[expect(
    clippy::too_many_lines,
    reason = "Orchestre de façon linéaire les 5 contrôles de qualification dry-run et son empreinte RFC 8785"
)]
pub fn evaluate_automation_draft(
    request: &AutomationEvaluationRequest,
) -> Result<AutomationEvaluationReport, AutomationError> {
    if request.draft_id.trim().is_empty() || request.draft_revision == 0 {
        return Err(AutomationError::InputInvalid {
            message: "draft_id non vide et draft_revision >= 1 requis".to_owned(),
        });
    }

    let spec = GuidedTemplateCatalog::get(request.template_id);
    let mut checks = Vec::new();
    let mut contradictions = Vec::new();
    let mut counters = DryRunCounters::default();

    // 1. Validation fermée des paramètres
    let validated_params = match validate_template_params(request.template_id, &request.parameters)
    {
        Ok(params) => {
            checks.push(check_pass(
                "template_and_parameters",
                "Paramètres et bornes du template",
                format!("Paramètres valides pour `{}`", request.template_id),
            ));
            Some(params)
        }
        Err(err) => {
            checks.push(check_fail(
                "template_and_parameters",
                "Paramètres et bornes du template",
                "AUTOMATION_INPUT_INVALID",
                err.to_string(),
            ));
            None
        }
    };

    // 2. Cohérence mode / politique modèle (+ distinction strictement interne d'AgentWorkflow)
    let mode_ok = request.requested_mode == spec.default_mode
        && request.requested_mode.required_model_policy() == request.requested_model_policy
        && spec.model_policy == request.requested_model_policy;
    if mode_ok {
        checks.push(check_pass(
            "mode_and_model_policy",
            "Cohérence mode et politique modèle",
            format!(
                "Mode `{}` aligné sur `{}`",
                request.requested_mode, request.requested_model_policy
            ),
        ));
    } else {
        checks.push(check_fail(
            "mode_and_model_policy",
            "Cohérence mode et politique modèle",
            "AUTOMATION_MODE_POLICY_MISMATCH",
            format!(
                "Incompatibilité entre mode `{}`, mode du template `{}`, politique demandée `{}` et template `{}`",
                request.requested_mode,
                spec.default_mode,
                request.requested_model_policy,
                spec.model_policy
            ),
        ));
    }

    // 3. Compilation déterministe v1.2 et garde de non-dérive
    let compiled = validated_params.as_ref().and_then(|params| {
        match compile_template(request.template_id, params) {
            Ok(compiled) => {
                if let Err(err) =
                    validate_workflow_mode(&compiled.definition, request.requested_mode)
                {
                    checks.push(check_fail(
                        "workflow_v1_2_compilation",
                        "Compilation canonique v1.2 et non-dérive",
                        err.reason_code(),
                        err.to_string(),
                    ));
                    return None;
                }
                if let Some(expected) = request.expected_compiled_digest
                    && expected != compiled.normalized_digest
                {
                    let msg = format!(
                        "dérive détectée : digest compilé {} != digest attendu {}",
                        compiled.normalized_digest, expected
                    );
                    contradictions.push(msg.clone());
                    checks.push(check_fail(
                        "workflow_v1_2_compilation",
                        "Compilation canonique v1.2 et non-dérive",
                        "STALE_EVIDENCE",
                        msg,
                    ));
                    return Some(compiled);
                }
                checks.push(check_pass(
                    "workflow_v1_2_compilation",
                    "Compilation canonique v1.2 et non-dérive",
                    format!(
                        "Profil `{}` compilé ({} activations max)",
                        Profile::V1_2.schema_version(),
                        compiled.activation_upper_bound
                    ),
                ));
                Some(compiled)
            }
            Err(err) => {
                checks.push(check_fail(
                    "workflow_v1_2_compilation",
                    "Compilation canonique v1.2 et non-dérive",
                    "CONTRACT_REJECTED",
                    err.to_string(),
                ));
                None
            }
        }
    });

    let bounds_summary = compiled.as_ref().map(|wf| {
        let (max_items, max_bytes) = match validated_params.as_ref() {
            Some(GuidedTemplateParams::ReconcileCsv(p)) => (
                u64::from(p.max_items),
                u64::try_from(p.max_bytes).unwrap_or(u64::MAX),
            ),
            Some(GuidedTemplateParams::ReplayRows(p)) => (u64::from(p.max_items), 10 * 1024 * 1024),
            _ => (0, 0),
        };
        EvaluationBoundsSummary {
            activation_upper_bound: wf.activation_upper_bound,
            max_step_activations: wf.definition.budget().max_step_activations().get(),
            max_items,
            max_bytes,
        }
    });

    let compiled_workflow_digest = compiled.as_ref().map(|wf| wf.normalized_digest);

    // 4. Contrôle d'ancien digest sur claim_check (`T-F019-002`)
    if let (Some(claim), Some(current_digest)) = (&request.claim_check, compiled_workflow_digest)
        && let Some(old_digest) = claim.evaluated_candidate_digest
        && old_digest != current_digest
    {
        contradictions.push(format!(
            "évaluation antérieure rattachée au digest {old_digest}, invalide pour le candidat {current_digest}"
        ));
    }

    // 5. Dry-run déterministe sur échantillons (compteurs réels observés sans effet externe)
    if let (Some(params), Some(wf)) = (validated_params.as_ref(), compiled.as_ref()) {
        run_dry_run_sample(
            request,
            params,
            wf,
            &mut checks,
            &mut contradictions,
            &mut counters,
        );
    }

    if counters.external_effects_count == 0 {
        checks.push(check_pass(
            "external_effect_isolation",
            "Isolation dry-run sans effet externe",
            "0 effet externe émis (qualification_only=true)".to_owned(),
        ));
    } else {
        checks.push(check_fail(
            "external_effect_isolation",
            "Isolation dry-run sans effet externe",
            "CONTRACT_REJECTED",
            format!(
                "isolation dry-run rompue : {} effet(s) externe(s) observé(s)",
                counters.external_effects_count
            ),
        ));
    }

    // 6. Vérification transverse de claim_check.claimed_success (E8)
    if let Some(claim) = &request.claim_check
        && claim.claimed_success
        && checks.iter().any(|c| c.status == VerdictStatus::Fail)
    {
        contradictions.push(
            "contradiction oracle : le générateur revendique un succès alors qu'un contrôle d'évaluation a échoué"
                .to_owned(),
        );
    }

    let rule_results: Vec<RuleResult> = checks
        .iter()
        .map(|check| RuleResult {
            severity: RuleSeverity::Required,
            on_unknown: OnUnknown::Block,
            status: check.status,
        })
        .collect();
    let verdict = evaluate_completion(&rule_results);
    let overall_verdict = if contradictions.is_empty() {
        verdict.status()
    } else {
        VerdictStatus::Fail
    };
    let publish_eligible = overall_verdict == VerdictStatus::Pass
        && contradictions.is_empty()
        && request.requested_mode.is_publishable_automation_mode()
        && spec.default_mode.is_publishable_automation_mode();

    let summary = build_human_summary(request, overall_verdict, publish_eligible);
    let schema_version = "unleash.automation-evaluation.v1".to_owned();
    let compiled_workflow_profile = Profile::V1_2.schema_version().to_owned();

    let report_digest = canonical_jcs_digest(&EvaluationDigestBody {
        schema_version: &schema_version,
        draft_id: &request.draft_id,
        draft_revision: request.draft_revision,
        template_id: request.template_id,
        template_digest: spec.spec_digest,
        compiled_workflow_profile: &compiled_workflow_profile,
        compiled_workflow_digest,
        execution_mode: request.requested_mode,
        model_policy: request.requested_model_policy,
        qualification_only: true,
        external_effects_count: counters.external_effects_count,
        model_dispatch_count: 0,
        model_denied_attempt_count: counters.model_denied_attempt_count,
        bounds_summary: &bounds_summary,
        checks: &checks,
        contradictions: &contradictions,
        overall_verdict,
        publish_eligible,
        summary: &summary,
    })?;

    Ok(AutomationEvaluationReport {
        schema_version,
        draft_id: request.draft_id.clone(),
        draft_revision: request.draft_revision,
        template_id: request.template_id,
        template_digest: spec.spec_digest,
        compiled_workflow_profile,
        compiled_workflow_digest,
        execution_mode: request.requested_mode,
        model_policy: request.requested_model_policy,
        qualification_only: true,
        external_effects_count: counters.external_effects_count,
        model_dispatch_count: 0,
        model_denied_attempt_count: counters.model_denied_attempt_count,
        bounds_summary,
        checks,
        contradictions,
        overall_verdict,
        publish_eligible,
        summary,
        report_digest,
    })
}

/// Évalue un brouillon spécifiquement en vue de `PublishAutomationVersion` /
/// `CreateRun(automation_version)` (`REQ-AUTO-001`, `REQ-AUTO-002`, `R6`).
///
/// Refuse immédiatement `ExecutionMode::AgentWorkflow` (réservé aux workflows internes et
/// de conception comme `LearnAutomation` ou les tâches `dev.*`).
///
/// # Errors
/// Retourne [`AutomationError::ModePolicyMismatch`] si le mode ou le template relève de
/// `ExecutionMode::AgentWorkflow`, ou les erreurs de [`evaluate_automation_draft`].
pub fn evaluate_automation_for_publication(
    request: &AutomationEvaluationRequest,
) -> Result<AutomationEvaluationReport, AutomationError> {
    let spec = GuidedTemplateCatalog::get(request.template_id);
    if !request.requested_mode.is_publishable_automation_mode()
        || !spec.default_mode.is_publishable_automation_mode()
    {
        return Err(AutomationError::ModePolicyMismatch {
            reason: "ExecutionMode::AgentWorkflow est réservé aux workflows internes/de conception et refusé pour PublishAutomationVersion/CreateRun(automation_version)"
                .to_owned(),
        });
    }
    evaluate_automation_draft(request)
}

fn run_dry_run_sample(
    request: &AutomationEvaluationRequest,
    params: &GuidedTemplateParams,
    compiled: &crate::templates::CompiledTemplateWorkflow,
    checks: &mut Vec<EvaluationCheckVerdict>,
    contradictions: &mut Vec<String>,
    counters: &mut DryRunCounters,
) {
    match &request.sample_data {
        EvaluationSampleData::None => {
            checks.push(check_pass(
                "dry_run_execution",
                "Simulation dry-run sur échantillons",
                "Validation statique complète (aucun échantillon fourni)".to_owned(),
            ));
        }
        EvaluationSampleData::ReconcileCsv {
            left_csv,
            right_csv,
        } => {
            run_reconcile_csv_dry_run(
                request,
                params,
                (left_csv, right_csv),
                checks,
                contradictions,
                counters,
            );
        }
        EvaluationSampleData::ReplayRows { rows_csv } => {
            run_replay_rows_dry_run(
                compiled,
                rows_csv,
                &CsvParseProfile::default(),
                None,
                checks,
                counters,
            );
        }
        EvaluationSampleData::ReplayRowsProfiled {
            rows_csv,
            profile,
            schema,
        } => {
            run_replay_rows_dry_run(
                compiled,
                rows_csv,
                profile,
                schema.as_ref(),
                checks,
                counters,
            );
        }
        EvaluationSampleData::SupervisedSample {
            blocks,
            observations,
            decisions,
            budget,
        } => {
            run_supervised_dry_run(
                request,
                params,
                compiled,
                (blocks, observations, decisions, budget),
                checks,
                counters,
            );
        }
    }
}

fn run_reconcile_csv_dry_run(
    request: &AutomationEvaluationRequest,
    params: &GuidedTemplateParams,
    sources: (&[u8], &[u8]),
    checks: &mut Vec<EvaluationCheckVerdict>,
    contradictions: &mut Vec<String>,
    counters: &mut DryRunCounters,
) {
    let (left_csv, right_csv) = sources;
    let GuidedTemplateParams::ReconcileCsv(csv_params) = params else {
        checks.push(check_fail(
            "dry_run_execution",
            "Simulation dry-run sur échantillons",
            "AUTOMATION_INPUT_INVALID",
            "échantillons ReconcileCsv incompatibles avec ce template".to_owned(),
        ));
        return;
    };
    let cfg = ReconcileCsvConfig {
        left_profile: CsvParseProfile {
            separator: csv_params.separator,
            ..CsvParseProfile::default()
        },
        right_profile: CsvParseProfile {
            separator: csv_params.separator,
            ..CsvParseProfile::default()
        },
        join_key: csv_params.join_key.clone(),
        compare_columns: csv_params.compare_columns.clone(),
        amount_columns: csv_params.amount_columns.clone(),
        duplicate_policy: csv_params.duplicate_policy,
        max_items: usize::try_from(csv_params.max_items).unwrap_or(10_000),
        max_bytes: csv_params.max_bytes,
        max_steps: 50_000,
    };
    let mut null_port = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null_port);
    let result = execute_reconcile_csv(left_csv, right_csv, &cfg, &mut gate);
    counters.model_denied_attempt_count = counters
        .model_denied_attempt_count
        .saturating_add(gate.denied_attempt_count());
    match result {
        Ok(report) => {
            if let Some(expected) = request
                .claim_check
                .as_ref()
                .and_then(|c| c.expected_all_matched)
                && expected != report.all_matched
            {
                let msg = format!(
                    "contradiction oracle : all_matched attendu {expected}, obtenu {} ({} écart(s))",
                    report.all_matched,
                    report.discrepancies.len()
                );
                contradictions.push(msg.clone());
                checks.push(check_fail(
                    "dry_run_execution",
                    "Simulation dry-run sur échantillons",
                    "CLAIM_CONTRADICTED",
                    msg,
                ));
                return;
            }
            checks.push(check_pass(
                "dry_run_execution",
                "Simulation dry-run sur échantillons",
                format!(
                    "Rapprochement dry-run terminé ({} concordantes, {} écarts)",
                    report.summary.matched_count,
                    report.discrepancies.len()
                ),
            ));
        }
        Err(err) => checks.push(check_fail(
            "dry_run_execution",
            "Simulation dry-run sur échantillons",
            err.reason_code(),
            err.to_string(),
        )),
    }
}

fn run_replay_rows_dry_run(
    compiled: &crate::templates::CompiledTemplateWorkflow,
    rows_csv: &[u8],
    profile: &CsvParseProfile,
    schema: Option<&CsvSchema>,
    checks: &mut Vec<EvaluationCheckVerdict>,
    counters: &mut DryRunCounters,
) {
    let rev = match import_csv_revision(rows_csv, profile, schema, 1, None) {
        Ok(rev) => rev,
        Err(err) => {
            checks.push(check_fail(
                "dry_run_execution",
                "Simulation dry-run sur échantillons",
                err.reason_code(),
                err.to_string(),
            ));
            return;
        }
    };
    let items: Vec<Value> = rev
        .rows
        .iter()
        .map(|r| serde_json::json!({"row_id": r.row_id, "cells": r.raw_cells}))
        .collect();
    let mut port = DryRunReplayPort::default();
    let mut null_port = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null_port);
    let mut barrier = EffectBarrierRegistry::default();
    let res = execute_for_each_replay(
        &compiled.definition,
        &items,
        &ReplayExecutionBudget::default(),
        &mut port,
        &mut gate,
        &mut barrier,
    );
    counters.external_effects_count = counters
        .external_effects_count
        .saturating_add(port.mutations_executed);
    counters.model_denied_attempt_count = counters
        .model_denied_attempt_count
        .saturating_add(gate.denied_attempt_count());
    match res {
        Ok(res) => {
            checks.push(check_pass(
                "dry_run_execution",
                "Simulation dry-run sur échantillons",
                format!(
                    "Dry-run v1.2 for_each terminé ({} lignes, {} lots, {} effet externe)",
                    res.completed_count, res.batch_count, port.mutations_executed
                ),
            ));
        }
        Err(err) => checks.push(check_fail(
            "dry_run_execution",
            "Simulation dry-run sur échantillons",
            err.reason_code(),
            err.to_string(),
        )),
    }
}

struct DryRunSupervisorPort<'a> {
    decisions: &'a [SupervisorDecision],
    cursor: usize,
}

impl ModelCallPort for DryRunSupervisorPort<'_> {
    fn invoke(&mut self, _request: &ModelCallRequest) -> Result<ModelCallOutcome, AutomationError> {
        let decision =
            self.decisions
                .get(self.cursor)
                .ok_or_else(|| AutomationError::ContractViolation {
                    reason: "décision de fixture manquante pour le checkpoint supervisé".to_owned(),
                })?;
        self.cursor += 1;
        let payload =
            serde_json::to_value(decision).map_err(|err| AutomationError::ContractViolation {
                reason: format!("sérialisation impossible de décision dry-run : {err}"),
            })?;
        Ok(ModelCallOutcome {
            payload,
            cost_microusd: 0,
            output_tokens: 0,
        })
    }
}

fn invoke_dry_run_supervisor_decision(
    session: &mut SupervisionSession,
    fence: u64,
    sup_gate: &mut ModelDispatchGate<'_, DryRunSupervisorPort<'_>>,
    params: &GuidedTemplateParams,
    dec_idx: usize,
) -> Option<EvaluationCheckVerdict> {
    let call_req = ModelCallRequest {
        kind: ModelRequestKind::TextGeneration,
        caller_step: format!("dry_run.leader_decision.{dec_idx}"),
        request_ref: format!("dry-run-dec-{dec_idx}"),
        estimated_cost_microusd: 0,
    };
    match session.invoke_supervisor(fence, sup_gate, &call_req) {
        Err(err) => Some(dry_run_fail(err.reason_code(), err.to_string())),
        Ok(SupervisorDecision::Correct { .. })
            if matches!(params, GuidedTemplateParams::SupervisedReport(_)) =>
        {
            Some(dry_run_fail(
                "SUPERVISION_REQUIRES_FOLLOWUP",
                "Le rapport supervisé requiert une nouvelle observation après correction."
                    .to_owned(),
            ))
        }
        Ok(_) => None,
    }
}

fn run_supervised_dry_run(
    request: &AutomationEvaluationRequest,
    params: &GuidedTemplateParams,
    compiled: &crate::templates::CompiledTemplateWorkflow,
    sample: (
        &[BlockSpec],
        &[ObservationReport],
        &[SupervisorDecision],
        &SupervisionBudget,
    ),
    checks: &mut Vec<EvaluationCheckVerdict>,
    counters: &mut DryRunCounters,
) {
    let (blocks, observations, decisions, budget) = sample;
    if let Some(fail_check) =
        validate_supervised_sample_inputs(params, compiled, blocks, observations, budget)
    {
        checks.push(fail_check);
        return;
    }

    let sample_data_digest = Sha256Digest::from_bytes(b"dry-run-supervised-sample");
    let mut session = match SupervisionSession::new(
        request.requested_mode,
        request.requested_model_policy,
        request.template_id.as_str().to_owned(),
        1,
        compiled.normalized_digest,
        sample_data_digest,
        blocks.to_vec(),
        budget.clone(),
    ) {
        Ok(session) => session,
        Err(err) => {
            checks.push(dry_run_fail(err.reason_code(), err.to_string()));
            return;
        }
    };

    let mut dry_sup_port = DryRunSupervisorPort {
        decisions,
        cursor: 0,
    };
    let mut sup_gate = match ModelDispatchGate::bounded(
        ExecutionMode::SupervisedBlocks,
        u64::from(budget.max_supervisor_calls),
        budget.max_cost_microusd,
        &mut dry_sup_port,
    ) {
        Ok(gate) => gate,
        Err(err) => {
            checks.push(dry_run_fail(err.reason_code(), err.to_string()));
            return;
        }
    };

    let fence = session.fence();
    let mut dec_idx = 0_usize;
    for obs in observations {
        if obs.effect_state == EffectState::Known {
            counters.external_effects_count = counters
                .external_effects_count
                .saturating_add(u64::try_from(obs.action_refs.len().max(1)).unwrap_or(1));
        }
        if let Err(err) = session.step_block(fence, obs.clone()) {
            checks.push(dry_run_fail(err.reason_code(), err.to_string()));
            return;
        }
        if matches!(
            session.state(),
            SupervisionState::AwaitingSupervisorDecision { .. }
        ) {
            let current_idx = dec_idx;
            dec_idx += 1;
            if let Some(fail) = invoke_dry_run_supervisor_decision(
                &mut session,
                fence,
                &mut sup_gate,
                params,
                current_idx,
            ) {
                checks.push(fail);
                return;
            }
        }
    }

    if !matches!(session.state(), SupervisionState::Completed { .. }) {
        checks.push(dry_run_fail(
            "CONTRACT_REJECTED",
            format!(
                "le dry-run supervisé doit atteindre l'état Completed (état observé : {:?})",
                session.state()
            ),
        ));
        return;
    }

    checks.push(check_pass(
        "dry_run_execution",
        "Simulation dry-run sur échantillons",
        format!(
            "Dry-run supervisé terminé ({} blocs simulés, {} appel(s) superviseur de fixture, {} effet externe)",
            session.completed_blocks().len(),
            session.supervisor_calls_used(),
            counters.external_effects_count
        ),
    ));
}

fn validate_supervised_sample_inputs(
    params: &GuidedTemplateParams,
    compiled: &crate::templates::CompiledTemplateWorkflow,
    blocks: &[BlockSpec],
    observations: &[ObservationReport],
    budget: &SupervisionBudget,
) -> Option<EvaluationCheckVerdict> {
    if observations.is_empty() {
        return Some(dry_run_fail(
            "CONTRACT_REJECTED",
            "au moins une observation de bloc est requise pour simuler un scénario supervisé"
                .to_owned(),
        ));
    }
    let requires_leader_decision = compiled.definition.body().walk().any(|node| {
        matches!(
            node.kind(),
            NodeKind::Task(task) if task.task_type() == TaskType::LeaderDecision
        )
    });
    if requires_leader_decision
        && !blocks
            .iter()
            .any(|b| b.checkpoint_policy == CheckpointPolicy::LeaderReview)
    {
        return Some(dry_run_fail(
            "CONTRACT_REJECTED",
            "au moins un bloc LeaderReview est requis lorsque la définition impose leader_decision"
                .to_owned(),
        ));
    }
    let max_step_activations = compiled.definition.budget().max_step_activations().get();
    if budget.max_iterations == 0 || u64::from(budget.max_iterations) > max_step_activations {
        return Some(dry_run_fail(
            "SUPERVISION_BUDGET_EXHAUSTED",
            format!(
                "budget d'itérations d'échantillon hors plafond compilé ({}/{})",
                budget.max_iterations, max_step_activations
            ),
        ));
    }
    let (max_calls, max_cost) = match params {
        GuidedTemplateParams::SupervisedReport(p) => (p.max_llm_calls, p.max_cost_microusd),
        _ => (
            u32::try_from(compiled.definition.budget().max_llm_calls().get()).unwrap_or(u32::MAX),
            compiled.definition.budget().max_cost_microusd().get(),
        ),
    };
    if budget.max_supervisor_calls == 0
        || budget.max_supervisor_calls > max_calls
        || budget.max_cost_microusd > max_cost
    {
        return Some(dry_run_fail(
            "SUPERVISION_BUDGET_EXHAUSTED",
            format!(
                "budget d'échantillon supervisé hors plafond du template ({}/{} appels, {}/{} micro-USD)",
                budget.max_supervisor_calls, max_calls, budget.max_cost_microusd, max_cost
            ),
        ));
    }
    None
}

fn dry_run_fail(reason_code: &str, detail: String) -> EvaluationCheckVerdict {
    check_fail(
        "dry_run_execution",
        "Simulation dry-run sur échantillons",
        reason_code,
        detail,
    )
}

fn check_pass(id: &str, label: &str, detail: String) -> EvaluationCheckVerdict {
    EvaluationCheckVerdict {
        check_id: id.to_owned(),
        label: label.to_owned(),
        status: VerdictStatus::Pass,
        reason_code: None,
        detail,
    }
}

fn check_fail(id: &str, label: &str, reason_code: &str, detail: String) -> EvaluationCheckVerdict {
    EvaluationCheckVerdict {
        check_id: id.to_owned(),
        label: label.to_owned(),
        status: VerdictStatus::Fail,
        reason_code: Some(reason_code.to_owned()),
        detail,
    }
}

fn build_human_summary(
    request: &AutomationEvaluationRequest,
    verdict: VerdictStatus,
    publish_eligible: bool,
) -> EvaluationHumanSummary {
    let mode_label = match request.requested_mode {
        ExecutionMode::DeterministicReplay => "Rejouer sans LLM (forbidden)".to_owned(),
        ExecutionMode::SupervisedBlocks => {
            "Superviser aux étapes prévues (allowed_bounded)".to_owned()
        }
        ExecutionMode::AgentWorkflow => {
            "Workflow agentique interne (conception uniquement, non publiable)".to_owned()
        }
    };
    let headline = match verdict {
        VerdictStatus::Pass if publish_eligible => {
            format!(
                "Évaluation dry-run réussie pour `{}` (prêt à publier)",
                request.template_id
            )
        }
        VerdictStatus::Pass | VerdictStatus::Fail => {
            format!(
                "Évaluation dry-run refusée pour `{}` (publication bloquée)",
                request.template_id
            )
        }
        VerdictStatus::Unknown => {
            format!(
                "Évaluation dry-run incomplète pour `{}` (preuves requises)",
                request.template_id
            )
        }
    };
    let next_actions = if publish_eligible {
        vec![
            "PublishAutomationVersion".to_owned(),
            "SaveAutomationDraft".to_owned(),
        ]
    } else {
        vec![
            "SaveAutomationDraft".to_owned(),
            "ValidateAutomationDraft".to_owned(),
        ]
    };
    EvaluationHumanSummary {
        headline,
        mode_label,
        effect_warning: "Simulation pure qualification_only : 0 effet externe exécuté.".to_owned(),
        next_actions,
    }
}
