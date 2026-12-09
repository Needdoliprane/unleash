// SPDX-License-Identifier: Apache-2.0
//! Tranche TR-D — `closure::check` : clôture `mechanical`, `human` ou `owner_agent` (`REQ-ORCH-008`, `REQ-ORCH-011`, `F004/interfaces.md`).

use thiserror::Error;
use unleash_domain::{AgentId, CompletionPolicy, ModelPolicy, Revision};

use super::decision::SubjectLifecycle;

/// Sujet de la décision de clôture (`mission` ou `goal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosureSubjectKind {
    /// Clôture d'objectif (`RecordGoalDecision`).
    Goal,
    /// Clôture de mission (`RecordMissionDecision`).
    Mission,
}

/// Verdict demandé sur le sujet (`accept`, `rework`, `escalate`, `fail`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosureVerdictKind {
    /// Clôture positive finale (`succeeded` pour mission, `achieved` pour goal).
    Accept,
    /// Demande de reprise (`active` ou `blocked`).
    Rework,
    /// Escalade visible (`blocked`).
    Escalate,
    /// Clôture négative finale (`failed` pour mission, `blocked` pour goal).
    Fail,
}

/// Décideur authentifié côté serveur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosureDecider<'a> {
    /// Opérateur humain authentifié.
    Human {
        /// Identifiant du principal humain.
        principal_id: &'a str,
        /// Vrai si ce principal humain est le propriétaire courant du sujet.
        is_subject_owner: bool,
        /// Vrai si le client confirme explicitement une dérogation humaine (`confirmed_explicitly`).
        explicit_override: bool,
    },
    /// Principal interne du harness appliquant la clôture mécanique.
    HarnessSystem {
        /// Identifiant du principal système/service.
        principal_id: &'a str,
    },
    /// Agent propriétaire mandaté (`owner_agent`).
    Agent {
        /// Identifiant de principal de l'agent.
        principal_id: &'a str,
        /// Identifiant d'agent vérifié.
        agent_id: AgentId,
        /// Époque d'affectation portée par la décision.
        assignment_epoch: u64,
    },
}

/// Entrée complète évaluée par [`check`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClosureCheckInput<'a> {
    /// Nature du sujet (`Goal` ou `Mission`).
    pub subject_kind: ClosureSubjectKind,
    /// Politique de clôture active (`mechanical`, `human`, `owner_agent`).
    pub policy: CompletionPolicy,
    /// État de cycle de vie courant du sujet.
    pub subject_state: SubjectLifecycle,
    /// Révision attendue dans l'enveloppe.
    pub expected_revision: Revision,
    /// Révision exacte déclarée examinée.
    pub reviewed_revision: Revision,
    /// Révision courante persistée.
    pub current_revision: Revision,
    /// Époque d'affectation attendue par la requête.
    pub expected_owner_epoch: u64,
    /// Époque d'affectation courante en base.
    pub current_owner_epoch: u64,
    /// Propriétaire agent effectif du sujet s'il existe.
    pub subject_owner_agent_id: Option<AgentId>,
    /// Politique de modèle applicable (`forbidden` ou `allowed_bounded`).
    pub model_policy: ModelPolicy,
    /// Verdict demandé.
    pub verdict: ClosureVerdictKind,
    /// Vrai si les critères observables requis sont satisfaits.
    pub criteria_satisfied: bool,
    /// Vrai si au moins une action liée est encore dans l'état `outcome_unknown`.
    pub has_unresolved_effects: bool,
    /// Vrai si tous les travaux/runs/missions enfants pertinents sont quiescents.
    pub is_quiescent: bool,
    /// Décideur authentifié côté serveur.
    pub decider: ClosureDecider<'a>,
    /// Justification partageable non vide.
    pub reason: &'a str,
}

/// Transition de clôture autorisée par [`check`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckedClosure {
    /// Prochain état SQL canonique du sujet.
    pub resulting_state: &'static str,
    /// Vrai si un opérateur humain a exercé un override explicite sur `mechanical` ou `owner_agent`.
    pub human_override: bool,
}

/// Erreur métier pure émise par [`check`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ClosureError {
    /// Justification partageable absente.
    #[error("motif de clôture obligatoire non vide")]
    EmptyReason,
    /// Agrégat déjà terminal.
    #[error("sujet déjà terminal")]
    TerminalSubject,
    /// Conflit de révision attendue ou examinée.
    #[error("conflit de révision : attendue {expected}, examinée {reviewed}, courante {current}")]
    RevisionConflict {
        /// Révision attendue par l'enveloppe.
        expected: Revision,
        /// Révision examinée déclarée.
        reviewed: Revision,
        /// Révision actuelle persistée.
        current: Revision,
    },
    /// Époque d'owner périmée (`OWNER_EPOCH_CHANGED`).
    #[error("époque de propriétaire périmée : attendue {expected}, courante {current}")]
    OwnerEpochChanged {
        /// Époque présentée.
        expected: u64,
        /// Époque active.
        current: u64,
    },
    /// Sous `model_policy=forbidden`, la clôture `owner_agent` est refusée hors override humain.
    #[error("politique owner_agent interdite sous model_policy=forbidden")]
    ForbiddenModelPolicyRequiresNonAgentClosure,
    /// Décideur non habilité pour cette politique (`DECISION_AUTHORITY_REQUIRED`).
    #[error("décideur non habilité pour completion_policy={policy} : {detail}")]
    AuthorityDenied {
        /// Politique active.
        policy: CompletionPolicy,
        /// Détail du refus.
        detail: String,
    },
    /// Effet externe non résolu (`UNRESOLVED_EFFECT`).
    #[error("effet externe outcome_unknown bloque la clôture")]
    UnresolvedEffect,
    /// Sujet non quiescent (runs ou missions encore actifs).
    #[error("sujet non quiescent pour cette clôture finale")]
    NotQuiescent,
    /// Critères requis non satisfaits (`DONE_NOT_MET`).
    #[error("critères de fin non satisfaits")]
    DoneNotMet,
}

/// Valide purement les préconditions de clôture `mechanical`, `human` ou `owner_agent` (`F004/interfaces.md`).
///
/// # Errors
/// Retourne [`ClosureError`] si la révision, l'epoch, l'autorité, la quiescence, la résolution
/// des effets `outcome_unknown` ou les critères requis échouent.
pub fn check(input: &ClosureCheckInput<'_>) -> Result<CheckedClosure, ClosureError> {
    if input.reason.trim().is_empty() {
        return Err(ClosureError::EmptyReason);
    }
    if input.subject_state == SubjectLifecycle::Terminal {
        return Err(ClosureError::TerminalSubject);
    }
    if input.expected_revision != input.current_revision
        || input.reviewed_revision != input.current_revision
    {
        return Err(ClosureError::RevisionConflict {
            expected: input.expected_revision,
            reviewed: input.reviewed_revision,
            current: input.current_revision,
        });
    }
    if input.expected_owner_epoch != input.current_owner_epoch {
        return Err(ClosureError::OwnerEpochChanged {
            expected: input.expected_owner_epoch,
            current: input.current_owner_epoch,
        });
    }

    let human_override = validate_closure_authority(input)?;

    match input.subject_kind {
        ClosureSubjectKind::Goal => {
            if input.verdict == ClosureVerdictKind::Accept {
                if input.has_unresolved_effects {
                    return Err(ClosureError::UnresolvedEffect);
                }
                if !input.is_quiescent {
                    return Err(ClosureError::NotQuiescent);
                }
                if !input.criteria_satisfied {
                    return Err(ClosureError::DoneNotMet);
                }
            }
        }
        ClosureSubjectKind::Mission => {
            if matches!(
                input.verdict,
                ClosureVerdictKind::Accept | ClosureVerdictKind::Fail
            ) {
                if input.has_unresolved_effects {
                    return Err(ClosureError::UnresolvedEffect);
                }
                if !input.is_quiescent {
                    return Err(ClosureError::NotQuiescent);
                }
            }
            if input.verdict == ClosureVerdictKind::Accept && !input.criteria_satisfied {
                return Err(ClosureError::DoneNotMet);
            }
        }
    }

    let resulting_state = match (input.subject_kind, input.verdict) {
        (ClosureSubjectKind::Goal, ClosureVerdictKind::Accept) => "achieved",
        (ClosureSubjectKind::Goal | ClosureSubjectKind::Mission, ClosureVerdictKind::Rework) => {
            if input.subject_state == SubjectLifecycle::Blocked {
                "blocked"
            } else {
                "active"
            }
        }
        (ClosureSubjectKind::Goal, ClosureVerdictKind::Escalate | ClosureVerdictKind::Fail)
        | (ClosureSubjectKind::Mission, ClosureVerdictKind::Escalate) => "blocked",
        (ClosureSubjectKind::Mission, ClosureVerdictKind::Accept) => "succeeded",
        (ClosureSubjectKind::Mission, ClosureVerdictKind::Fail) => "failed",
    };

    Ok(CheckedClosure {
        resulting_state,
        human_override,
    })
}

fn validate_closure_authority(input: &ClosureCheckInput<'_>) -> Result<bool, ClosureError> {
    if input.model_policy == ModelPolicy::Forbidden && input.policy == CompletionPolicy::OwnerAgent
    {
        match input.decider {
            ClosureDecider::Human {
                explicit_override: true,
                ..
            } => {}
            _ => return Err(ClosureError::ForbiddenModelPolicyRequiresNonAgentClosure),
        }
    }

    match input.policy {
        CompletionPolicy::Human => match input.decider {
            ClosureDecider::Human {
                principal_id,
                is_subject_owner,
                ..
            } if !principal_id.trim().is_empty() && is_subject_owner => Ok(false),
            ClosureDecider::Human { .. } => Err(ClosureError::AuthorityDenied {
                policy: input.policy,
                detail: "seul le propriétaire humain authentifié peut clôturer sous policy=human"
                    .to_owned(),
            }),
            _ => Err(ClosureError::AuthorityDenied {
                policy: input.policy,
                detail: "principal humain requis pour policy=human".to_owned(),
            }),
        },
        CompletionPolicy::Mechanical => match input.decider {
            ClosureDecider::HarnessSystem { principal_id } if !principal_id.trim().is_empty() => {
                Ok(false)
            }
            ClosureDecider::Human {
                principal_id,
                explicit_override: true,
                ..
            } if !principal_id.trim().is_empty() => Ok(true),
            _ => Err(ClosureError::AuthorityDenied {
                policy: input.policy,
                detail:
                    "policy=mechanical requiert le principal harness ou un override humain explicite"
                        .to_owned(),
            }),
        },
        CompletionPolicy::OwnerAgent => match input.decider {
            ClosureDecider::Human {
                principal_id,
                explicit_override: true,
                ..
            } if !principal_id.trim().is_empty() => Ok(true),
            ClosureDecider::Agent {
                principal_id,
                agent_id,
                assignment_epoch,
            } if !principal_id.trim().is_empty() => {
                let Some(expected_owner) = input.subject_owner_agent_id else {
                    return Err(ClosureError::AuthorityDenied {
                        policy: input.policy,
                        detail: "aucun owner_agent_id configuré sur le sujet".to_owned(),
                    });
                };
                if agent_id != expected_owner {
                    return Err(ClosureError::AuthorityDenied {
                        policy: input.policy,
                        detail: format!(
                            "agent {agent_id} différent du propriétaire courant {expected_owner}"
                        ),
                    });
                }
                if assignment_epoch != input.current_owner_epoch {
                    return Err(ClosureError::OwnerEpochChanged {
                        expected: assignment_epoch,
                        current: input.current_owner_epoch,
                    });
                }
                Ok(false)
            }
            _ => Err(ClosureError::AuthorityDenied {
                policy: input.policy,
                detail:
                    "policy=owner_agent requiert l'owner_agent mandaté ou un override humain explicite"
                        .to_owned(),
            }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_mission_input() -> ClosureCheckInput<'static> {
        ClosureCheckInput {
            subject_kind: ClosureSubjectKind::Mission,
            policy: CompletionPolicy::OwnerAgent,
            subject_state: SubjectLifecycle::Active,
            expected_revision: Revision::new(2),
            reviewed_revision: Revision::new(2),
            current_revision: Revision::new(2),
            expected_owner_epoch: 1,
            current_owner_epoch: 1,
            subject_owner_agent_id: Some(AgentId::from_u128(11)),
            model_policy: ModelPolicy::AllowedBounded,
            verdict: ClosureVerdictKind::Accept,
            criteria_satisfied: true,
            has_unresolved_effects: false,
            is_quiescent: true,
            decider: ClosureDecider::Agent {
                principal_id: "agent:00000000-0000-0000-0000-00000000000b",
                agent_id: AgentId::from_u128(11),
                assignment_epoch: 1,
            },
            reason: "Critères vérifiés et runs quiescents",
        }
    }

    #[test]
    fn owner_agent_mechanical_and_human_closures_work_and_guard_criteria() {
        let ok = check(&base_mission_input()).unwrap();
        assert_eq!(ok.resulting_state, "succeeded");
        assert!(!ok.human_override);

        let mut mechanical = base_mission_input();
        mechanical.policy = CompletionPolicy::Mechanical;
        mechanical.decider = ClosureDecider::HarnessSystem {
            principal_id: "system:harness",
        };
        mechanical.model_policy = ModelPolicy::Forbidden;
        assert_eq!(check(&mechanical).unwrap().resulting_state, "succeeded");

        // Human override cannot declare mechanical false criteria to be true!
        let mut override_false_criteria = mechanical;
        override_false_criteria.decider = ClosureDecider::Human {
            principal_id: "uid:1000",
            is_subject_owner: true,
            explicit_override: true,
        };
        override_false_criteria.criteria_satisfied = false;
        assert!(matches!(
            check(&override_false_criteria),
            Err(ClosureError::DoneNotMet)
        ));

        let mut human_only = base_mission_input();
        human_only.policy = CompletionPolicy::Human;
        assert!(matches!(
            check(&human_only),
            Err(ClosureError::AuthorityDenied { .. })
        ));
    }

    #[test]
    fn rejects_unresolved_effects_non_quiescent_and_forbidden_owner_agent() {
        let mut unresolved = base_mission_input();
        unresolved.has_unresolved_effects = true;
        assert!(matches!(
            check(&unresolved),
            Err(ClosureError::UnresolvedEffect)
        ));

        let mut not_quiescent = base_mission_input();
        not_quiescent.is_quiescent = false;
        assert!(matches!(
            check(&not_quiescent),
            Err(ClosureError::NotQuiescent)
        ));

        let mut forbidden = base_mission_input();
        forbidden.model_policy = ModelPolicy::Forbidden;
        assert!(matches!(
            check(&forbidden),
            Err(ClosureError::ForbiddenModelPolicyRequiresNonAgentClosure)
        ));
    }
}
