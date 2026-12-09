// SPDX-License-Identifier: Apache-2.0
//! Tranche TR-D — `decision::reduce` : autorité, révision, présence/digest de l'evidence bundle, epoch et budget (`REQ-ORCH-003`, `ADR-12`).

use thiserror::Error;
use unleash_domain::{AgentId, AgentLevel, Revision, Sha256Digest};

use super::hierarchy::level_rank;

/// Identité d'autorité présentant une proposition de décision leader/opérateur.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionAuthority<'a> {
    /// Opérateur humain authentifié côté daemon.
    HumanOperator {
        /// Référence du principal humain.
        principal_id: &'a str,
    },
    /// Principal mécanique du harness.
    SystemHarness {
        /// Référence du principal système.
        principal_id: &'a str,
    },
    /// Agent authentifié muni de son niveau hiérarchique et de son epoch d'affectation.
    Agent {
        /// Identifiant de l'agent.
        agent_id: AgentId,
        /// Niveau organisationnel vérifié (`N`, `N+1`, `N+2`).
        level: AgentLevel,
        /// Époque d'affectation courante présentée.
        owner_epoch: u64,
        /// Vrai si le principal agent n'est ni retiré ni suspendu.
        active: bool,
    },
}

/// État général du sujet visé par la décision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubjectLifecycle {
    /// En cours ou actif (`active`, `ready`, `proposed`).
    Active,
    /// En attente ou bloqué (`blocked`).
    Blocked,
    /// En pause (`paused`).
    Paused,
    /// État terminal irréversible (`succeeded`, `failed`, `cancelled`, `achieved`).
    Terminal,
}

/// Contrôle d'existence, de portée, de disponibilité et d'empreinte d'un evidence bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceBundleCheck<'a> {
    /// Identifiant du bundle examiné.
    pub bundle_id: Option<&'a str>,
    /// Vrai si cette décision exige la présence explicite d'un `evidence_bundle_id`.
    pub required: bool,
    /// Empreinte SHA-256 attendue par l'appelant (ou issue de l'objet).
    pub expected_digest: Option<Sha256Digest>,
    /// Empreinte SHA-256 réelle vérifiée en stockage.
    pub observed_digest: Option<Sha256Digest>,
    /// Vrai si le bundle est disponible (`availability = 'available'`).
    pub available: bool,
    /// Vrai si le bundle appartient au projet/sujet autorisé.
    pub matches_subject_scope: bool,
}

impl Default for EvidenceBundleCheck<'_> {
    fn default() -> Self {
        Self {
            bundle_id: None,
            required: false,
            expected_digest: None,
            observed_digest: None,
            available: true,
            matches_subject_scope: true,
        }
    }
}

/// Contraintes de budget d'invocation et de chaîne sans progression évaluées par le réducteur.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BudgetConstraintCheck {
    /// Vrai si la chaîne est déjà marquée `stalled`.
    pub chain_stalled: bool,
    /// Nombre courant de tours consécutifs sans progression.
    pub consecutive_turns: u32,
    /// Seuil configuré (`1..=100`, défaut 8).
    pub max_no_progress_turns: Option<u32>,
    /// Nombre de commandes déjà consommées dans l'invocation courante.
    pub commands_used_in_invocation: u32,
    /// Plafond optionnel de commandes par invocation.
    pub max_commands_per_invocation: Option<u32>,
    /// Solde budgétaire restant optionnel (micros ou unités de coût).
    pub remaining_budget_micros: Option<i64>,
}

/// Proposition complète soumise au réducteur pur [`reduce`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionProposal<'a> {
    /// Verbe canonique de la commande (`CreateAgent`, `AcceptStep`, ...).
    pub command_type: &'a str,
    /// Justification partageable obligatoire.
    pub reason: &'a str,
    /// Autorité authentifiée de l'appelant.
    pub authority: DecisionAuthority<'a>,
    /// Niveau minimal requis si l'appelant est un agent (`None` si aucun seuil agent).
    pub required_min_level: Option<AgentLevel>,
    /// Owner agent exact attendu lorsque la mutation est réservée à l'owner.
    pub expected_agent_owner: Option<AgentId>,
    /// Vrai si un opérateur humain exerce une dérogation explicite.
    pub human_override: bool,
    /// État courant du sujet.
    pub subject_state: SubjectLifecycle,
    /// Révision optimiste attendue dans l'enveloppe.
    pub expected_revision: Revision,
    /// Révision actuelle persistée du sujet.
    pub current_revision: Revision,
    /// Révision examinée éventuelle déclarée dans le payload.
    pub reviewed_revision: Option<Revision>,
    /// Époque d'owner présentée par la commande.
    pub expected_owner_epoch: Option<u64>,
    /// Époque d'owner active courante.
    pub current_owner_epoch: Option<u64>,
    /// Vrai si la politique en vigueur interdit tout appel/pilote modèle (`forbidden`).
    pub model_calls_forbidden: bool,
    /// Vrai si cette décision requiert normalement un décideur agent/modèle.
    pub requires_agent_decision: bool,
    /// Contrôle du bundle de preuves.
    pub evidence: EvidenceBundleCheck<'a>,
    /// Contrôle de budget et de chaîne sans progression.
    pub budget: BudgetConstraintCheck,
}

/// Décision validée par le réducteur pur sans effet de bord.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReducedDecision {
    /// Prochaine révision attendue si la mutation modifie l'agrégat.
    pub next_revision: Revision,
    /// Tours restants avant blocage sans progression (`None` si aucune chaîne associée).
    pub remaining_no_progress_turns: Option<u32>,
    /// Représentation normalisée de l'autorité retenue.
    pub authorized_principal: String,
}

/// Refus déterministe produit par [`reduce`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DecisionError {
    /// Champ `reason` ou objectif vide.
    #[error("motif partageable obligatoire non vide pour '{command_type}'")]
    EmptyReason {
        /// Commande rejetée.
        command_type: String,
    },
    /// Politique `model_policy=forbidden` bloquant la décision agent.
    #[error("décision agent refusée sous politique model_policy=forbidden")]
    ModelCallsForbidden,
    /// Agrégat terminal immuable.
    #[error("sujet terminal immuable")]
    TerminalSubject,
    /// Conflit de révision optimiste sur l'enveloppe.
    #[error("conflit de révision : attendue {expected}, courante {current}")]
    RevisionConflict {
        /// Révision attendue.
        expected: Revision,
        /// Révision persistée.
        current: Revision,
    },
    /// Révision examinée obsolète.
    #[error("révision examinée obsolète : examinée {reviewed}, courante {current}")]
    StaleReviewedRevision {
        /// Révision examinée.
        reviewed: Revision,
        /// Révision courante.
        current: Revision,
    },
    /// Époque d'owner obsolète (`OWNER_EPOCH_CHANGED` / `STALE_EPOCH`).
    #[error("époque d'affectation obsolète : attendue {expected}, courante {current}")]
    StaleOwnerEpoch {
        /// Époque attendue.
        expected: u64,
        /// Époque courante.
        current: u64,
    },
    /// L'appelant ne détient pas l'autorité requise.
    #[error("autorité insuffisante pour '{command_type}' : {detail}")]
    AuthorityDenied {
        /// Commande rejetée.
        command_type: String,
        /// Raison détaillée.
        detail: String,
    },
    /// `evidence_bundle_id` manquant ou vide.
    #[error("evidence_bundle_id manquant pour '{command_type}'")]
    MissingEvidenceBundle {
        /// Commande rejetée.
        command_type: String,
    },
    /// Bundle absent ou purgé (`available == false`).
    #[error("evidence bundle '{bundle_id}' indisponible")]
    EvidenceBundleUnavailable {
        /// Identifiant du bundle.
        bundle_id: String,
    },
    /// Bundle rattaché à un autre projet ou une autre mission.
    #[error("evidence bundle '{bundle_id}' hors périmètre du sujet")]
    EvidenceScopeMismatch {
        /// Identifiant du bundle.
        bundle_id: String,
    },
    /// Empreinte réelle du bundle différente de l'empreinte attendue.
    #[error("digest du bundle divergent : attendu {expected}, observé {actual}")]
    EvidenceDigestMismatch {
        /// Empreinte attendue.
        expected: Sha256Digest,
        /// Empreinte réelle.
        actual: Sha256Digest,
    },
    /// Chaîne de décision bloquée sur la borne de non-progression (`NoProgressLimit`).
    #[error("chaîne de décision bloquée sans progression ({consecutive_turns}/{max_turns} tours)")]
    ChainStalled {
        /// Compteur consécutif observé.
        consecutive_turns: u32,
        /// Seuil configuré.
        max_turns: u32,
    },
    /// Budget d'invocation ou de commandes épuisé.
    #[error("budget de décision épuisé : {detail}")]
    BudgetExceeded {
        /// Détail du plafond dépassé.
        detail: String,
    },
}

/// Valide purement une proposition de décision leader/opérateur (`REQ-ORCH-003`).
///
/// # Errors
/// Retourne [`DecisionError`] sans effet de bord dès qu'une précondition d'autorité,
/// de révision, d'epoch, de preuve ou de budget n'est pas satisfaite.
pub fn reduce(proposal: &DecisionProposal<'_>) -> Result<ReducedDecision, DecisionError> {
    if proposal.reason.trim().is_empty() {
        return Err(DecisionError::EmptyReason {
            command_type: proposal.command_type.to_owned(),
        });
    }
    if proposal.subject_state == SubjectLifecycle::Terminal {
        return Err(DecisionError::TerminalSubject);
    }
    if proposal.model_calls_forbidden
        && proposal.requires_agent_decision
        && !proposal.human_override
    {
        return Err(DecisionError::ModelCallsForbidden);
    }
    if proposal.expected_revision != proposal.current_revision {
        return Err(DecisionError::RevisionConflict {
            expected: proposal.expected_revision,
            current: proposal.current_revision,
        });
    }
    if let Some(reviewed) = proposal.reviewed_revision
        && reviewed != proposal.current_revision
    {
        return Err(DecisionError::StaleReviewedRevision {
            reviewed,
            current: proposal.current_revision,
        });
    }
    if let (Some(expected), Some(current)) =
        (proposal.expected_owner_epoch, proposal.current_owner_epoch)
        && expected != current
    {
        return Err(DecisionError::StaleOwnerEpoch { expected, current });
    }

    let authorized_principal = validate_authority(proposal)?;
    validate_evidence(proposal.command_type, &proposal.evidence)?;
    let remaining_no_progress_turns = validate_budget(&proposal.budget)?;

    Ok(ReducedDecision {
        next_revision: proposal.current_revision.next(),
        remaining_no_progress_turns,
        authorized_principal,
    })
}

fn validate_authority(proposal: &DecisionProposal<'_>) -> Result<String, DecisionError> {
    match &proposal.authority {
        DecisionAuthority::HumanOperator { principal_id } => {
            if principal_id.trim().is_empty() {
                return Err(DecisionError::AuthorityDenied {
                    command_type: proposal.command_type.to_owned(),
                    detail: "principal humain vide".to_owned(),
                });
            }
            if proposal.requires_agent_decision && !proposal.human_override {
                return Err(DecisionError::AuthorityDenied {
                    command_type: proposal.command_type.to_owned(),
                    detail: "décision réservée à l'agent owner sans human_override explicite"
                        .to_owned(),
                });
            }
            Ok((*principal_id).to_owned())
        }
        DecisionAuthority::SystemHarness { principal_id } => {
            if principal_id.trim().is_empty() {
                return Err(DecisionError::AuthorityDenied {
                    command_type: proposal.command_type.to_owned(),
                    detail: "principal système vide".to_owned(),
                });
            }
            Ok((*principal_id).to_owned())
        }
        DecisionAuthority::Agent {
            agent_id,
            level,
            owner_epoch,
            active,
        } => {
            if !*active {
                return Err(DecisionError::AuthorityDenied {
                    command_type: proposal.command_type.to_owned(),
                    detail: format!("agent {agent_id} suspendu ou retiré"),
                });
            }
            if proposal.model_calls_forbidden {
                return Err(DecisionError::ModelCallsForbidden);
            }
            if let Some(min_level) = proposal.required_min_level
                && level_rank(*level) < level_rank(min_level)
            {
                return Err(DecisionError::AuthorityDenied {
                    command_type: proposal.command_type.to_owned(),
                    detail: format!("niveau {level} inférieur au minimum requis {min_level}"),
                });
            }
            if let Some(expected_owner) = proposal.expected_agent_owner
                && *agent_id != expected_owner
            {
                return Err(DecisionError::AuthorityDenied {
                    command_type: proposal.command_type.to_owned(),
                    detail: format!(
                        "agent {agent_id} différent du propriétaire attendu {expected_owner}"
                    ),
                });
            }
            if let Some(current_epoch) = proposal.current_owner_epoch
                && *owner_epoch != current_epoch
            {
                return Err(DecisionError::StaleOwnerEpoch {
                    expected: *owner_epoch,
                    current: current_epoch,
                });
            }
            Ok(format!("agent:{agent_id}"))
        }
    }
}

fn validate_evidence(
    command_type: &str,
    evidence: &EvidenceBundleCheck<'_>,
) -> Result<(), DecisionError> {
    let Some(bundle_id) = evidence.bundle_id else {
        if evidence.required {
            return Err(DecisionError::MissingEvidenceBundle {
                command_type: command_type.to_owned(),
            });
        }
        return Ok(());
    };
    if bundle_id.trim().is_empty() {
        return Err(DecisionError::MissingEvidenceBundle {
            command_type: command_type.to_owned(),
        });
    }
    if !evidence.matches_subject_scope {
        return Err(DecisionError::EvidenceScopeMismatch {
            bundle_id: bundle_id.to_owned(),
        });
    }
    if !evidence.available {
        return Err(DecisionError::EvidenceBundleUnavailable {
            bundle_id: bundle_id.to_owned(),
        });
    }
    if evidence.required
        && (evidence.expected_digest.is_none() || evidence.observed_digest.is_none())
    {
        return Err(DecisionError::EvidenceBundleUnavailable {
            bundle_id: bundle_id.to_owned(),
        });
    }
    if let (Some(expected), Some(actual)) = (evidence.expected_digest, evidence.observed_digest)
        && expected != actual
    {
        return Err(DecisionError::EvidenceDigestMismatch { expected, actual });
    }
    Ok(())
}

fn validate_budget(budget: &BudgetConstraintCheck) -> Result<Option<u32>, DecisionError> {
    if let Some(max_turns) = budget.max_no_progress_turns {
        if budget.chain_stalled || budget.consecutive_turns >= max_turns {
            return Err(DecisionError::ChainStalled {
                consecutive_turns: budget.consecutive_turns,
                max_turns,
            });
        }
    } else if budget.chain_stalled {
        return Err(DecisionError::ChainStalled {
            consecutive_turns: budget.consecutive_turns,
            max_turns: budget.consecutive_turns,
        });
    }

    if let Some(max_cmds) = budget.max_commands_per_invocation
        && budget.commands_used_in_invocation >= max_cmds
    {
        return Err(DecisionError::BudgetExceeded {
            detail: format!(
                "plafond de commandes atteint ({}/{max_cmds})",
                budget.commands_used_in_invocation
            ),
        });
    }

    if let Some(rem) = budget.remaining_budget_micros
        && rem <= 0
    {
        return Err(DecisionError::BudgetExceeded {
            detail: format!("solde budgétaire épuisé ({rem} micros)"),
        });
    }

    Ok(budget
        .max_no_progress_turns
        .map(|max| max.saturating_sub(budget.consecutive_turns)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_proposal() -> DecisionProposal<'static> {
        let digest = Sha256Digest::from_bytes(b"bundle-v1");
        DecisionProposal {
            command_type: "CreateAgent",
            reason: "Délégation spécialisée d'intégration",
            authority: DecisionAuthority::Agent {
                agent_id: AgentId::from_u128(10),
                level: AgentLevel::NPlus2,
                owner_epoch: 2,
                active: true,
            },
            required_min_level: Some(AgentLevel::NPlus2),
            expected_agent_owner: Some(AgentId::from_u128(10)),
            human_override: false,
            subject_state: SubjectLifecycle::Active,
            expected_revision: Revision::new(1),
            current_revision: Revision::new(1),
            reviewed_revision: Some(Revision::new(1)),
            expected_owner_epoch: Some(2),
            current_owner_epoch: Some(2),
            model_calls_forbidden: false,
            requires_agent_decision: true,
            evidence: EvidenceBundleCheck {
                bundle_id: Some("ev-1"),
                required: true,
                expected_digest: Some(digest),
                observed_digest: Some(digest),
                available: true,
                matches_subject_scope: true,
            },
            budget: BudgetConstraintCheck {
                chain_stalled: false,
                consecutive_turns: 3,
                max_no_progress_turns: Some(8),
                commands_used_in_invocation: 1,
                max_commands_per_invocation: Some(10),
                remaining_budget_micros: Some(500),
            },
        }
    }

    #[test]
    fn reduce_accepts_valid_agent_decision() {
        let reduced = reduce(&valid_proposal()).unwrap();
        assert_eq!(reduced.next_revision, Revision::new(2));
        assert_eq!(reduced.remaining_no_progress_turns, Some(5));
    }

    #[test]
    fn reduce_rejects_stale_epoch_digest_mismatch_and_budget() {
        let mut stale_epoch = valid_proposal();
        stale_epoch.expected_owner_epoch = Some(1);
        assert!(matches!(
            reduce(&stale_epoch),
            Err(DecisionError::StaleOwnerEpoch {
                expected: 1,
                current: 2
            })
        ));

        let mut bad_digest = valid_proposal();
        bad_digest.evidence.observed_digest = Some(Sha256Digest::from_bytes(b"other"));
        assert!(matches!(
            reduce(&bad_digest),
            Err(DecisionError::EvidenceDigestMismatch { .. })
        ));

        let mut stalled = valid_proposal();
        stalled.budget.consecutive_turns = 8;
        assert!(matches!(
            reduce(&stalled),
            Err(DecisionError::ChainStalled {
                consecutive_turns: 8,
                max_turns: 8
            })
        ));

        let mut forbidden = valid_proposal();
        forbidden.model_calls_forbidden = true;
        assert!(matches!(
            reduce(&forbidden),
            Err(DecisionError::ModelCallsForbidden)
        ));
    }
}
