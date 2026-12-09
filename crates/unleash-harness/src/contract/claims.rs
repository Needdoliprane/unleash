// SPDX-License-Identifier: Apache-2.0
//! Tranche TR-C2 — prédicats de claim v1 (`process.exit_code`, `test.expectation_satisfied`),
//! séparation liens structurels vs vérité observable (REQ-CONTRACT-007).

use serde_json::Value;

use super::definition::{ClosedPredicateId, PredicateRef};
use super::execution::{
    ExactRef, ExecutionMatchDisposition, ExecutionMatchReason, ExecutionValidationError,
    ExpectedTestExecution, ObservationMetadata, ProcessState, SealedExecutionBinding, SubjectRef,
    TestExecutionObservation, VerifiedActionObservation, check_exact_ref,
    evaluate_test_execution_matches, validate_subject, verify_action_observations,
};
use super::verdict::VerdictStatus;

/// Proposition typée ou qualitative portée par un [`ContractClaim`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClaimProposition {
    /// Prédicat fermé `process.exit_code` version 1.
    ProcessExitCode {
        /// Référence exacte à l'attente liée.
        expectation_ref: ExactRef,
        /// Identifiant du binding scellé lié.
        execution_binding_id: String,
        /// Valeur affirmée du code de sortie.
        asserted_value: i32,
    },
    /// Prédicat fermé `test.expectation_satisfied` version 1.
    TestExpectationSatisfied {
        /// Référence exacte à l'attente liée.
        expectation_ref: ExactRef,
        /// Identifiant du binding scellé lié.
        execution_binding_id: String,
        /// Satisfaction affirmée.
        asserted_value: bool,
    },
    /// Affirmation qualitative non vérifiable mécaniquement (`Unknown`).
    Qualitative,
}

/// Claim contractuel décodé selon `unleash.contract-claim.v1`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContractClaim {
    /// Version du schéma (`unleash.contract-claim.v1`).
    pub schema_version: String,
    /// Identifiant du claim.
    pub claim_id: String,
    /// Auteur authentifié attribué par le serveur.
    pub author_ref: String,
    /// Sujet exact visé.
    pub subject: SubjectRef,
    /// Prose informative (jamais interprétée comme prédicat).
    pub statement: String,
    /// Proposition fermée ou qualitative.
    pub proposition: ClaimProposition,
    /// Identifiants d'observations candidats invoqués (le reconciler consulte toutes les observations autorisées).
    pub observation_ids: Vec<String>,
}

/// Résultat du contrôle structurel `claim_evidence_links` (ne vaut JAMAIS preuve de vérité).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StructuralLinksEvaluation {
    /// Indique si les identifiants de liens et snapshots concordent structurellement.
    pub links_valid: bool,
    /// Toujours `false` : une attestation structurelle de liens ne prouve jamais la vérité d'un prédicat.
    pub truth_verified: bool,
}

/// Disposition détaillée de l'évaluation de vérité d'un claim contre les observations réelles.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClaimTruthDisposition {
    /// La projection déterministe vérifiée égale la valeur affirmée.
    Pass,
    /// Contradiction prouvée entre la proposition du claim et l'observation vérifiée (`ClaimContradicted`).
    Contradicted {
        /// Valeur affirmée par le claim.
        expected_asserted: String,
        /// Valeur réelle observée par le harness.
        observed_actual: String,
        /// Identifiant du claim contredit.
        claim_id: String,
        /// Identifiant de l'observation contradictoire.
        observation_id: Option<String>,
    },
    /// Divergence de lien, sujet, snapshot, binding ou commande (jamais `ClaimContradicted`).
    LinkMismatch(ExecutionMatchReason),
    /// Proposition qualitative, preuve absente, incomplète ou ambiguë (`Unknown`).
    Unknown(ExecutionMatchReason),
}

/// Verdict complet produit par `claim_predicate_matches`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaimTruthEvaluation {
    /// Verdict ternaire (`Pass`, `Fail`, `Unknown`).
    pub status: VerdictStatus,
    /// Disposition détaillée.
    pub disposition: ClaimTruthDisposition,
    /// Nom canonique de raison métier (`ClaimContradicted`, `EvidenceExecutionMismatch`, etc.).
    pub reason_code_name: &'static str,
    /// Détail explicatif factuel.
    pub detail: String,
}

/// Décode et valide un claim `unleash.contract-claim.v1` depuis une [`Value`] JSON.
///
/// # Errors
/// Retourne [`ExecutionValidationError::InvalidStructure`] si un champ requis manque,
/// si un champ inconnu est présent ou si le prédicat/version est inconnu.
pub fn parse_claim_value(value: &Value) -> Result<ContractClaim, ExecutionValidationError> {
    let obj = value.as_object().ok_or_else(|| {
        ExecutionValidationError::InvalidStructure(String::from("claim doit être un objet JSON"))
    })?;
    let expected_keys = [
        "schema_version",
        "claim_id",
        "author_ref",
        "subject",
        "statement",
        "proposition",
        "observation_ids",
    ];
    for key in expected_keys {
        if !obj.contains_key(key) {
            return Err(ExecutionValidationError::InvalidStructure(format!(
                "champ requis absent du claim : {key}"
            )));
        }
    }
    for key in obj.keys() {
        if !expected_keys.contains(&key.as_str()) {
            return Err(ExecutionValidationError::InvalidStructure(format!(
                "champ inconnu dans claim : {key}"
            )));
        }
    }
    let schema_version = required_str(obj, "schema_version")?;
    if schema_version != "unleash.contract-claim.v1" {
        return Err(ExecutionValidationError::InvalidStructure(String::from(
            "schema_version du claim doit valoir unleash.contract-claim.v1",
        )));
    }
    let claim_id = required_bounded_str(obj, "claim_id", 256)?;
    let author_ref = required_bounded_str(obj, "author_ref", 256)?;
    let statement = required_bounded_str(obj, "statement", 4096)?;
    let subject: SubjectRef =
        serde_json::from_value(obj.get("subject").cloned().unwrap_or(Value::Null))
            .map_err(|err| ExecutionValidationError::InvalidStructure(err.to_string()))?;
    validate_subject(&subject)?;

    let obs_arr = obj
        .get("observation_ids")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ExecutionValidationError::InvalidStructure(String::from(
                "observation_ids doit être un tableau",
            ))
        })?;
    if obs_arr.len() > 128 {
        return Err(ExecutionValidationError::InvalidStructure(String::from(
            "observation_ids dépasse 128 entrées",
        )));
    }
    let mut observation_ids = Vec::with_capacity(obs_arr.len());
    for item in obs_arr {
        let s = item
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 256)
            .ok_or_else(|| {
                ExecutionValidationError::InvalidStructure(String::from(
                    "chaque observation_id doit être une chaîne non vide <= 256",
                ))
            })?;
        if observation_ids.iter().any(|existing| existing == s) {
            return Err(ExecutionValidationError::InvalidStructure(format!(
                "observation_id dupliqué dans claim : {s}"
            )));
        }
        observation_ids.push(s.to_owned());
    }

    let proposition = parse_proposition(obj.get("proposition"))?;
    Ok(ContractClaim {
        schema_version: schema_version.to_owned(),
        claim_id,
        author_ref,
        subject,
        statement,
        proposition,
        observation_ids,
    })
}

fn parse_proposition(val: Option<&Value>) -> Result<ClaimProposition, ExecutionValidationError> {
    let obj = val.and_then(Value::as_object).ok_or_else(|| {
        ExecutionValidationError::InvalidStructure(String::from(
            "proposition du claim doit être un objet",
        ))
    })?;
    match required_str(obj, "kind")? {
        "qualitative" => {
            if obj.len() != 1 {
                return Err(ExecutionValidationError::InvalidStructure(String::from(
                    "proposition qualitative ne doit contenir que kind",
                )));
            }
            Ok(ClaimProposition::Qualitative)
        }
        "observable" => {
            if obj.len() != 5 {
                return Err(ExecutionValidationError::InvalidStructure(String::from(
                    "proposition observable doit contenir exactement 5 champs",
                )));
            }
            let pred_obj = obj
                .get("predicate_ref")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    ExecutionValidationError::InvalidStructure(String::from(
                        "predicate_ref doit être un objet",
                    ))
                })?;
            if pred_obj.len() != 2 {
                return Err(ExecutionValidationError::InvalidStructure(String::from(
                    "predicate_ref doit contenir exactement id et version",
                )));
            }
            let pred_id = required_str(pred_obj, "id")?;
            let pred_ver = pred_obj
                .get("version")
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    ExecutionValidationError::InvalidStructure(String::from(
                        "predicate_ref.version entier requis",
                    ))
                })?;
            let predicate_ref = PredicateRef::parse(pred_id, pred_ver)
                .map_err(|e| ExecutionValidationError::InvalidStructure(e.to_string()))?;

            let expectation_ref: ExactRef =
                serde_json::from_value(obj.get("expectation_ref").cloned().unwrap_or(Value::Null))
                    .map_err(|err| ExecutionValidationError::InvalidStructure(err.to_string()))?;
            check_exact_ref(&expectation_ref, "expectation_ref")?;
            let execution_binding_id = required_bounded_str(obj, "execution_binding_id", 256)?;
            let asserted = obj.get("asserted_value").ok_or_else(|| {
                ExecutionValidationError::InvalidStructure(String::from("asserted_value requis"))
            })?;

            match predicate_ref.id {
                ClosedPredicateId::ProcessExitCode => {
                    let raw = asserted.as_i64().ok_or_else(|| {
                        ExecutionValidationError::InvalidStructure(String::from(
                            "process.exit_code exige un entier i32",
                        ))
                    })?;
                    let code = i32::try_from(raw).map_err(|_| {
                        ExecutionValidationError::InvalidStructure(String::from(
                            "process.exit_code hors plage i32",
                        ))
                    })?;
                    Ok(ClaimProposition::ProcessExitCode {
                        expectation_ref,
                        execution_binding_id,
                        asserted_value: code,
                    })
                }
                ClosedPredicateId::TestExpectationSatisfied => {
                    let b = asserted.as_bool().ok_or_else(|| {
                        ExecutionValidationError::InvalidStructure(String::from(
                            "test.expectation_satisfied exige un booléen",
                        ))
                    })?;
                    Ok(ClaimProposition::TestExpectationSatisfied {
                        expectation_ref,
                        execution_binding_id,
                        asserted_value: b,
                    })
                }
            }
        }
        other => Err(ExecutionValidationError::InvalidStructure(format!(
            "kind de proposition inconnu : {other}"
        ))),
    }
}

/// Évalue l'intégrité structurelle des liens d'un claim (`claim_evidence_links`).
///
/// Ne vérifie JAMAIS la vérité du prédicat : `truth_verified` est toujours `false`.
#[must_use]
pub fn evaluate_claim_evidence_links(
    claim: &ContractClaim,
    observations: &[(&TestExecutionObservation, ObservationMetadata)],
    require_snapshot_match: bool,
) -> StructuralLinksEvaluation {
    if claim.observation_ids.is_empty() {
        return StructuralLinksEvaluation {
            links_valid: false,
            truth_verified: false,
        };
    }
    let all_found_and_matching = claim.observation_ids.iter().all(|cid| {
        observations.iter().any(|(obs, meta)| {
            obs.observation_id == *cid
                && meta.available
                && (!require_snapshot_match || obs.subject == claim.subject)
        })
    });
    StructuralLinksEvaluation {
        links_valid: all_found_and_matching,
        truth_verified: false,
    }
}

/// Confronte un claim fermé V1 contre l'attendu scellé et TOUTES les observations autorisées
/// de l'action liée (y compris celles omises de `claim.observation_ids`).
#[must_use]
pub fn evaluate_claim_predicate(
    required_predicate: PredicateRef,
    binding: Option<&SealedExecutionBinding>,
    expectation: Option<&ExpectedTestExecution>,
    claim: &ContractClaim,
    action_observations: &[(&TestExecutionObservation, ObservationMetadata)],
) -> ClaimTruthEvaluation {
    let (claim_pred, claim_exp_ref, claim_binding_id) = match &claim.proposition {
        ClaimProposition::Qualitative => {
            return unknown_truth(
                ExecutionMatchReason::EvidenceMissing,
                "claim qualitatif sans vérité observable calculable",
            );
        }
        ClaimProposition::ProcessExitCode {
            expectation_ref,
            execution_binding_id,
            ..
        } => (
            PredicateRef {
                id: ClosedPredicateId::ProcessExitCode,
                version: 1,
            },
            expectation_ref,
            execution_binding_id.as_str(),
        ),
        ClaimProposition::TestExpectationSatisfied {
            expectation_ref,
            execution_binding_id,
            ..
        } => (
            PredicateRef {
                id: ClosedPredicateId::TestExpectationSatisfied,
                version: 1,
            },
            expectation_ref,
            execution_binding_id.as_str(),
        ),
    };

    if claim_pred != required_predicate {
        return link_mismatch(
            ExecutionMatchReason::EvidenceExecutionMismatch,
            format!(
                "prédicat du claim ({:?}) différent du prédicat exigé ({:?})",
                claim_pred.id, required_predicate.id
            ),
        );
    }

    let (Some(binding), Some(expectation)) = (binding, expectation) else {
        return unknown_truth(
            ExecutionMatchReason::ExpectedExecutionMissing,
            "binding scellé ou attendu absent pour évaluer le claim",
        );
    };
    if let Err(reason) = binding.verify_against_expectation(expectation) {
        return link_mismatch(
            reason,
            String::from("binding scellé diverge de l'attendu autoritaire"),
        );
    }

    if claim.subject.snapshot_ref != binding.subject.snapshot_ref {
        return link_mismatch(
            ExecutionMatchReason::EvidenceSnapshotMismatch,
            String::from("snapshot du claim diverge du binding scellé"),
        );
    }
    if claim.subject != binding.subject
        || claim_binding_id != binding.binding_id
        || claim_exp_ref != &binding.expectation_ref
    {
        return link_mismatch(
            ExecutionMatchReason::EvidenceExecutionMismatch,
            String::from("sujet, binding_id ou expectation_ref du claim diverge du binding scellé"),
        );
    }

    match &claim.proposition {
        ClaimProposition::Qualitative => unknown_truth(
            ExecutionMatchReason::EvidenceMissing,
            "claim qualitatif sans vérité observable calculable",
        ),
        ClaimProposition::ProcessExitCode { asserted_value, .. } => evaluate_process_exit_claim(
            binding,
            expectation,
            claim,
            *asserted_value,
            action_observations,
        ),
        ClaimProposition::TestExpectationSatisfied { asserted_value, .. } => {
            evaluate_test_satisfied_claim(
                binding,
                expectation,
                claim,
                *asserted_value,
                action_observations,
            )
        }
    }
}

fn evaluate_process_exit_claim(
    binding: &SealedExecutionBinding,
    expectation: &ExpectedTestExecution,
    claim: &ContractClaim,
    asserted_value: i32,
    action_observations: &[(&TestExecutionObservation, ObservationMetadata)],
) -> ClaimTruthEvaluation {
    let (obs, _) = match verify_action_observations(binding, expectation, action_observations) {
        VerifiedActionObservation::Ready { observation, meta } => (observation, meta),
        VerifiedActionObservation::Unknown { reason, detail } => {
            return unknown_truth(reason, &detail);
        }
        VerifiedActionObservation::Mismatch { reason, detail, .. } => {
            return link_mismatch(reason, detail);
        }
    };
    match (obs.result.process_state, obs.result.exit_code) {
        (ProcessState::Exited, Some(observed)) if observed == asserted_value => {
            pass_truth(format!(
                "process.exit_code vérifié à {observed} sur l'observation {}",
                obs.observation_id
            ))
        }
        (ProcessState::Exited, Some(observed)) => contradicted_truth(
            asserted_value.to_string(),
            observed.to_string(),
            claim.claim_id.clone(),
            Some(obs.observation_id.clone()),
            format!(
                "claim {} affirme exit_code={asserted_value} mais l'observation {} a collecté exit_code={observed}",
                claim.claim_id, obs.observation_id
            ),
        ),
        (ProcessState::Exited, None) => link_mismatch(
            ExecutionMatchReason::EvidenceProjectionInvalid,
            String::from("processus exited sans code de sortie"),
        ),
        (ProcessState::Terminated | ProcessState::Unknown, _) => unknown_truth(
            ExecutionMatchReason::EvidenceMissing,
            "processus non exited : code de sortie non projetable en V1",
        ),
    }
}

fn evaluate_test_satisfied_claim(
    binding: &SealedExecutionBinding,
    expectation: &ExpectedTestExecution,
    claim: &ContractClaim,
    asserted_value: bool,
    action_observations: &[(&TestExecutionObservation, ObservationMetadata)],
) -> ClaimTruthEvaluation {
    let exec_eval =
        evaluate_test_execution_matches(Some(binding), Some(expectation), action_observations);
    let observed_satisfied = match exec_eval.disposition {
        ExecutionMatchDisposition::Pass => true,
        ExecutionMatchDisposition::Contradicted(
            ExecutionMatchReason::ProcessResultFailed | ExecutionMatchReason::TestCasesFailed,
        ) => false,
        ExecutionMatchDisposition::Contradicted(other_reason) => {
            return link_mismatch(other_reason, exec_eval.detail);
        }
        ExecutionMatchDisposition::Unknown(reason) => {
            return unknown_truth(reason, &exec_eval.detail);
        }
    };

    if observed_satisfied == asserted_value {
        pass_truth(format!(
            "test.expectation_satisfied vérifié à {observed_satisfied} (observation {:?})",
            exec_eval.observation_id
        ))
    } else {
        contradicted_truth(
            asserted_value.to_string(),
            observed_satisfied.to_string(),
            claim.claim_id.clone(),
            exec_eval.observation_id,
            format!(
                "claim {} affirme test.expectation_satisfied={asserted_value} alors que l'observation vaut {observed_satisfied} ({})",
                claim.claim_id, exec_eval.detail
            ),
        )
    }
}

fn pass_truth(detail: String) -> ClaimTruthEvaluation {
    ClaimTruthEvaluation {
        status: VerdictStatus::Pass,
        disposition: ClaimTruthDisposition::Pass,
        reason_code_name: "Matched",
        detail,
    }
}

fn contradicted_truth(
    expected_asserted: String,
    observed_actual: String,
    claim_id: String,
    observation_id: Option<String>,
    detail: String,
) -> ClaimTruthEvaluation {
    ClaimTruthEvaluation {
        status: VerdictStatus::Fail,
        disposition: ClaimTruthDisposition::Contradicted {
            expected_asserted,
            observed_actual,
            claim_id,
            observation_id,
        },
        reason_code_name: "ClaimContradicted",
        detail,
    }
}

fn link_mismatch(reason: ExecutionMatchReason, detail: String) -> ClaimTruthEvaluation {
    ClaimTruthEvaluation {
        status: VerdictStatus::Fail,
        disposition: ClaimTruthDisposition::LinkMismatch(reason),
        reason_code_name: reason.engine_reason_name(),
        detail,
    }
}

fn unknown_truth(reason: ExecutionMatchReason, detail: &str) -> ClaimTruthEvaluation {
    ClaimTruthEvaluation {
        status: VerdictStatus::Unknown,
        disposition: ClaimTruthDisposition::Unknown(reason),
        reason_code_name: reason.engine_reason_name(),
        detail: detail.to_owned(),
    }
}

fn required_str<'a>(
    obj: &'a serde_json::Map<String, Value>,
    field: &str,
) -> Result<&'a str, ExecutionValidationError> {
    obj.get(field).and_then(Value::as_str).ok_or_else(|| {
        ExecutionValidationError::InvalidStructure(format!("champ chaîne requis absent : {field}"))
    })
}

fn required_bounded_str(
    obj: &serde_json::Map<String, Value>,
    field: &str,
    max_len: usize,
) -> Result<String, ExecutionValidationError> {
    let raw = required_str(obj, field)?;
    if raw.is_empty() || raw.len() > max_len {
        return Err(ExecutionValidationError::InvalidStructure(format!(
            "{field} doit avoir entre 1 et {max_len} octets"
        )));
    }
    Ok(raw.to_owned())
}
