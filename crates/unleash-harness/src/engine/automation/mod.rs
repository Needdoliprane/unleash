// SPDX-License-Identifier: Apache-2.0
//! Moteur pur d'automatisations réutilisables F019 : politiques de mode, interdiction transitive
//! des appels modèle (`INV-059`), itération bornée CSV/replay, supervision par blocs (`INV-060`)
//! et évaluation dry-run sans effet externe.

pub mod csv;
pub mod evaluator;
pub mod replay;
pub mod supervision;

use core::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use unleash_domain::{ModelPolicy, Sha256Digest};

use crate::ast::{Definition, ModelPolicy as AstModelPolicy, NodeKind};
use crate::profile::Profile;

/// Convertit la politique modèle de l'AST de workflow vers le type du domaine.
#[must_use]
pub const fn domain_model_policy(policy: AstModelPolicy) -> ModelPolicy {
    match policy {
        AstModelPolicy::Forbidden => ModelPolicy::Forbidden,
        AstModelPolicy::AllowedBounded => ModelPolicy::AllowedBounded,
    }
}

/// Mode d'exécution d'une automatisation publiée (`INV-060`).
///
/// Sépare explicitement le replay déterministe sans modèle (`ModelPolicy::Forbidden`)
/// de la supervision par blocs bornés avec checkpoints et `leader_decision`
/// (`ModelPolicy::AllowedBounded`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExecutionMode {
    /// Exécution purement mécanique, sans aucun appel modèle transitif (`replay`).
    #[serde(rename = "replay")]
    DeterministicReplay,
    /// Exécution par blocs mécaniques alternant avec des checkpoints `leader_decision` bornés (`supervised`).
    #[serde(rename = "supervised")]
    SupervisedBlocks,
}

impl ExecutionMode {
    /// Nom canonique du mode sur le fil (`replay` ou `supervised`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DeterministicReplay => "replay",
            Self::SupervisedBlocks => "supervised",
        }
    }

    /// Politique modèle exigée par ce mode.
    #[must_use]
    pub const fn required_model_policy(self) -> ModelPolicy {
        match self {
            Self::DeterministicReplay => ModelPolicy::Forbidden,
            Self::SupervisedBlocks => ModelPolicy::AllowedBounded,
        }
    }
}

impl fmt::Display for ExecutionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Classe d'erreur commune alignée sur l'IPC Unleash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    /// Entrée ou paramètre invalide.
    InvalidArgument,
    /// Violation de contrat ou d'état attendu.
    ContractViolation,
    /// Capacité ou appel modèle refusé.
    CapabilityDenied,
    /// Dépassement de budget de supervision ou de capacité.
    BudgetExceeded,
    /// Issue externe inconnue nécessitant réconciliation.
    OutcomeUnknown,
    /// Profil d'isolation indisponible pour certifier zéro modèle.
    IsolationUnavailable,
    /// Attente durable d'une preuve ou intervention humaine.
    NeedEvidence,
    /// Conflit de révision ou d'état publié.
    RevisionConflict,
}

/// Politique de reprise associée à une erreur d'automatisation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryClass {
    /// Aucune reprise automatique permise.
    Never,
    /// Reprise après attente bornée.
    AfterBackoff,
    /// Reprise après rafraîchissement des preuves.
    AfterRefresh,
    /// Reprise interdite avant réconciliation d'un effet inconnu.
    AfterReconciliation,
    /// Reprise uniquement après décision humaine explicite.
    AfterHumanDecision,
}

/// Erreur typée des moteurs d'automatisation F019.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum AutomationError {
    /// Mode incompatible avec le profil ou la politique modèle.
    #[error("incompatibilité mode/politique : {reason}")]
    ModePolicyMismatch {
        /// Motif détaillé de l'incompatibilité.
        reason: String,
    },
    /// Tentative d'appel modèle sous `model_policy = forbidden`.
    #[error("appel modèle refusé sous model_policy=forbidden ({kind:?} depuis `{caller}`)")]
    ModelCallsForbidden {
        /// Nature de la requête modèle refusée.
        kind: ModelRequestKind,
        /// Composant ou étape ayant tenté l'appel.
        caller: String,
    },
    /// Données CSV ou paramètres d'automatisation invalides.
    #[error("entrée d'automatisation invalide : {message}")]
    InputInvalid {
        /// Diagnostic localisé.
        message: String,
    },
    /// Dépassement d'une borne de taille, d'éléments ou d'activations.
    #[error("borne d'exécution dépassée ({resource} : observé {actual}, maximum {limit})")]
    BoundExceeded {
        /// Ressource bornée.
        resource: &'static str,
        /// Valeur observée.
        actual: u64,
        /// Plafond autorisé.
        limit: u64,
    },
    /// Budget de supervision ou d'escalade épuisé.
    #[error("budget de supervision épuisé : {reason}")]
    SupervisionBudgetExhausted {
        /// Détail du plafond atteint.
        reason: String,
    },
    /// Cible métier introuvable.
    #[error("cible introuvable : {target}")]
    TargetMissing {
        /// Identifiant ou sélecteur attendu.
        target: String,
    },
    /// Cible ambiguë (plusieurs correspondances).
    #[error("cible ambiguë ({candidate_count} candidats pour `{target}`)")]
    TargetAmbiguous {
        /// Identifiant ou sélecteur attendu.
        target: String,
        /// Nombre de candidats observés.
        candidate_count: usize,
    },
    /// Dérive d'identité métier sur la cible observée.
    #[error("dérive d'identité cible : attendu `{expected}`, observé `{observed}`")]
    TargetDrift {
        /// Identité métier attendue.
        expected: String,
        /// Identité métier observée.
        observed: String,
    },
    /// Postcondition métier en échec malgré un succès technique apparent.
    #[error("postcondition métier en échec : {detail}")]
    BusinessPostconditionFailed {
        /// Écart métier constaté.
        detail: String,
    },
    /// Effet externe potentiellement accompli au statut inconnu.
    #[error("effet externe non résolu (`outcome_unknown`) pour `{effect_key}`")]
    UnresolvedEffect {
        /// Clé logique d'effet à réconcilier.
        effect_key: String,
    },
    /// Attente d'une intervention humaine ou d'une preuve d'authentification.
    #[error("intervention humaine requise : {reason}")]
    HumanStepRequired {
        /// Cause du blocage.
        reason: String,
    },
    /// Incompatibilité d'identité de compte après intervention humaine.
    #[error("compte incohérent après réobservation : attendu `{expected}`, observé `{observed}`")]
    AccountMismatch {
        /// Compte attendu.
        expected: String,
        /// Compte observé.
        observed: String,
    },
    /// Confinement ou profil d'isolation requis indisponible.
    #[error("isolation requise indisponible : {reason}")]
    IsolationUnavailable {
        /// Détail de la garantie manquante.
        reason: String,
    },
    /// Référence de preuve ou d'artefact périmée / falsifiée.
    #[error("preuve ou référence périmée : {reason}")]
    StaleEvidence {
        /// Motif d'invalidation.
        reason: String,
    },
    /// Bundle, artefact ou dépendance épinglée indisponible ou purgé.
    #[error("bundle épinglé indisponible : {reason}")]
    BundleUnavailable {
        /// Référence manquante.
        reason: String,
    },
    /// Version révoquée ou dépréciée refusée par le registre.
    #[error("version refusée ({reason})")]
    VersionRevokedOrDeprecated {
        /// Motif du refus de cycle de vie.
        reason: String,
    },
    /// Autorisation ou mandat manquant ou refus d'élargissement de portée.
    #[error("autorisation insuffisante : {reason}")]
    PermissionDenied {
        /// Motif de sécurité.
        reason: String,
    },
    /// Pool global d'admission ou sous-plafond navigateur saturé.
    #[error("capacité d'admission saturée : {reason}")]
    PoolExhausted {
        /// Ressource saturée.
        reason: String,
    },
    /// Violation de contrat d'état ou de transition.
    #[error("violation de contrat : {reason}")]
    ContractViolation {
        /// Détail du contrat violé.
        reason: String,
    },
}

impl AutomationError {
    /// Classe d'erreur IPC correspondante.
    #[must_use]
    pub const fn error_class(&self) -> ErrorClass {
        match self {
            Self::ModePolicyMismatch { .. }
            | Self::TargetMissing { .. }
            | Self::TargetAmbiguous { .. }
            | Self::TargetDrift { .. }
            | Self::BusinessPostconditionFailed { .. }
            | Self::AccountMismatch { .. }
            | Self::StaleEvidence { .. }
            | Self::BundleUnavailable { .. }
            | Self::ContractViolation { .. } => ErrorClass::ContractViolation,
            Self::ModelCallsForbidden { .. }
            | Self::VersionRevokedOrDeprecated { .. }
            | Self::PermissionDenied { .. } => ErrorClass::CapabilityDenied,
            Self::InputInvalid { .. } | Self::BoundExceeded { .. } => ErrorClass::InvalidArgument,
            Self::SupervisionBudgetExhausted { .. } | Self::PoolExhausted { .. } => {
                ErrorClass::BudgetExceeded
            }
            Self::UnresolvedEffect { .. } => ErrorClass::OutcomeUnknown,
            Self::HumanStepRequired { .. } => ErrorClass::NeedEvidence,
            Self::IsolationUnavailable { .. } => ErrorClass::IsolationUnavailable,
        }
    }

    /// Code raison canonique (`reason_code`) de la table F019.
    #[must_use]
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::ModePolicyMismatch { .. } => "AUTOMATION_MODE_POLICY_MISMATCH",
            Self::ModelCallsForbidden { .. } => "MODEL_CALLS_FORBIDDEN",
            Self::InputInvalid { .. } | Self::BoundExceeded { .. } => "AUTOMATION_INPUT_INVALID",
            Self::SupervisionBudgetExhausted { .. } => "SUPERVISION_BUDGET_EXHAUSTED",
            Self::TargetMissing { .. } => "AUTOMATION_TARGET_MISSING",
            Self::TargetAmbiguous { .. } => "AUTOMATION_TARGET_AMBIGUOUS",
            Self::TargetDrift { .. } => "AUTOMATION_TARGET_DRIFT",
            Self::BusinessPostconditionFailed { .. } => "BUSINESS_POSTCONDITION_FAILED",
            Self::UnresolvedEffect { .. } => "UNRESOLVED_EFFECT",
            Self::HumanStepRequired { .. } => "AUTOMATION_HUMAN_STEP_REQUIRED",
            Self::AccountMismatch { .. } => "AUTOMATION_ACCOUNT_MISMATCH",
            Self::IsolationUnavailable { .. } => "AUTOMATION_PROFILE_UNAVAILABLE",
            Self::StaleEvidence { .. } => "STALE_EVIDENCE",
            Self::BundleUnavailable { .. } => "AUTOMATION_BUNDLE_UNAVAILABLE",
            Self::VersionRevokedOrDeprecated { .. } => "DEFINITION_REVOKED",
            Self::PermissionDenied { .. } => "PERMISSION_EXPANSION_DENIED",
            Self::PoolExhausted { .. } => "BUDGET_EXHAUSTED",
            Self::ContractViolation { .. } => "CONTRACT_REJECTED",
        }
    }

    /// Classe de reprise associée selon F019.
    #[must_use]
    pub const fn retry_class(&self) -> RetryClass {
        match self {
            Self::ModePolicyMismatch { .. }
            | Self::ModelCallsForbidden { .. }
            | Self::InputInvalid { .. }
            | Self::BoundExceeded { .. }
            | Self::VersionRevokedOrDeprecated { .. }
            | Self::PermissionDenied { .. }
            | Self::ContractViolation { .. } => RetryClass::Never,
            Self::UnresolvedEffect { .. } => RetryClass::AfterReconciliation,
            Self::StaleEvidence { .. } => RetryClass::AfterRefresh,
            Self::SupervisionBudgetExhausted { .. }
            | Self::TargetMissing { .. }
            | Self::TargetAmbiguous { .. }
            | Self::TargetDrift { .. }
            | Self::BusinessPostconditionFailed { .. }
            | Self::HumanStepRequired { .. }
            | Self::AccountMismatch { .. }
            | Self::IsolationUnavailable { .. }
            | Self::BundleUnavailable { .. }
            | Self::PoolExhausted { .. } => RetryClass::AfterHumanDecision,
        }
    }
}

/// Nature d'une tentative d'appel modèle interceptée par le gate (`REQ-AUTO-006`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelRequestKind {
    /// Génération de texte / complétion.
    TextGeneration,
    /// Inférence multimodale / vision.
    Vision,
    /// Calcul d'embedding vectoriel.
    Embedding,
    /// Reclassement sémantique.
    Rerank,
    /// Compaction de contexte par modèle.
    Compaction,
    /// Résumé généré par modèle.
    Summary,
    /// Appel à un serveur d'inférence local (Ollama, LM Studio, llama.cpp).
    LocalModel,
    /// Requête de sampling via protocole externe.
    Sampling,
    /// Rédaction ou reformulation de rapport final par LLM.
    ReportDrafting,
}

/// Requête d'invocation modèle soumise au gate d'autorité.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelCallRequest {
    /// Catégorie de l'appel modèle demandé.
    pub kind: ModelRequestKind,
    /// Étape, outil, manager ou descendant à l'origine de la demande.
    pub caller_step: String,
    /// Identifiant de corrélation ou résumé non sensible de l'appel.
    pub request_ref: String,
    /// Coût estimé en micro-USD.
    pub estimated_cost_microusd: u64,
}

/// Réponse retournée par un port modèle autorisé.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelCallOutcome {
    /// Charge structurée retournée par le modèle ou sa fixture.
    pub payload: Value,
    /// Coût constaté en micro-USD.
    pub cost_microusd: u64,
    /// Jetons de sortie consommés.
    pub output_tokens: u64,
}

/// Enregistrement d'une tentative d'appel modèle refusée sous politique restrictive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeniedModelAttempt {
    /// Nature de la requête bloquée.
    pub kind: ModelRequestKind,
    /// Origine causale de la tentative.
    pub caller_step: String,
    /// Raison canonique (`MODEL_CALLS_FORBIDDEN` ou `SUPERVISION_BUDGET_EXHAUSTED`).
    pub reason_code: String,
}

/// Port pur abstrait représentant le routeur modèle (ou une fixture/canari en test).
pub trait ModelCallPort {
    /// Exécute un appel modèle déjà autorisé par le gate.
    ///
    /// # Errors
    /// Retourne [`AutomationError`] si le fournisseur ou la fixture échoue.
    fn invoke(&mut self, request: &ModelCallRequest) -> Result<ModelCallOutcome, AutomationError>;
}

/// Port neutre refusant tout appel réel lorsque aucun fournisseur n'est configuré.
#[derive(Clone, Copy, Debug, Default)]
pub struct NullModelPort;

impl ModelCallPort for NullModelPort {
    fn invoke(&mut self, request: &ModelCallRequest) -> Result<ModelCallOutcome, AutomationError> {
        Err(AutomationError::ModelCallsForbidden {
            kind: request.kind,
            caller: request.caller_step.clone(),
        })
    }
}

/// Garde d'exécution appliquant transitivement `model_policy` avant tout dispatch (`REQ-AUTO-006`).
#[derive(Debug)]
pub struct ModelDispatchGate<'port, P: ModelCallPort> {
    policy: ModelPolicy,
    mode: ExecutionMode,
    remaining_calls: u64,
    remaining_cost_microusd: u64,
    dispatch_count: u64,
    denied_attempts: Vec<DeniedModelAttempt>,
    total_cost_microusd: u64,
    total_output_tokens: u64,
    port: &'port mut P,
}

impl<'port, P: ModelCallPort> ModelDispatchGate<'port, P> {
    /// Crée un gate strictement verrouillé sous `ModelPolicy::Forbidden` pour le mode replay.
    #[must_use]
    pub fn forbidden(port: &'port mut P) -> Self {
        Self {
            policy: ModelPolicy::Forbidden,
            mode: ExecutionMode::DeterministicReplay,
            remaining_calls: 0,
            remaining_cost_microusd: 0,
            dispatch_count: 0,
            denied_attempts: Vec::new(),
            total_cost_microusd: 0,
            total_output_tokens: 0,
            port,
        }
    }

    /// Crée un gate borné sous `ModelPolicy::AllowedBounded` pour la supervision par blocs.
    ///
    /// # Errors
    /// Retourne [`AutomationError::ModePolicyMismatch`] si le mode ou les bornes sont incohérents.
    pub fn bounded(
        mode: ExecutionMode,
        max_calls: u64,
        max_cost_microusd: u64,
        port: &'port mut P,
    ) -> Result<Self, AutomationError> {
        if mode == ExecutionMode::DeterministicReplay {
            return Err(AutomationError::ModePolicyMismatch {
                reason: "le mode replay interdit model_policy=allowed_bounded".to_owned(),
            });
        }
        if max_calls == 0 {
            return Err(AutomationError::ModePolicyMismatch {
                reason: "le mode supervisé requiert max_calls >= 1".to_owned(),
            });
        }
        Ok(Self {
            policy: ModelPolicy::AllowedBounded,
            mode,
            remaining_calls: max_calls,
            remaining_cost_microusd: max_cost_microusd,
            dispatch_count: 0,
            denied_attempts: Vec::new(),
            total_cost_microusd: 0,
            total_output_tokens: 0,
            port,
        })
    }

    /// Politique modèle effective.
    #[must_use]
    pub const fn policy(&self) -> ModelPolicy {
        self.policy
    }

    /// Mode d'exécution effectif.
    #[must_use]
    pub const fn mode(&self) -> ExecutionMode {
        self.mode
    }

    /// Nombre d'appels réellement envoyés au port modèle.
    #[must_use]
    pub const fn dispatch_count(&self) -> u64 {
        self.dispatch_count
    }

    /// Nombre de tentatives refusées avant dispatch.
    #[must_use]
    pub const fn denied_attempt_count(&self) -> u64 {
        self.denied_attempts.len() as u64
    }

    /// Journal des tentatives refusées.
    #[must_use]
    pub fn denied_attempts(&self) -> &[DeniedModelAttempt] {
        &self.denied_attempts
    }

    /// Coût modèle total engagé.
    #[must_use]
    pub const fn total_cost_microusd(&self) -> u64 {
        self.total_cost_microusd
    }

    /// Nombre total de jetons de sortie retournés.
    #[must_use]
    pub const fn total_output_tokens(&self) -> u64 {
        self.total_output_tokens
    }

    /// Soumet une demande d'appel modèle ; refuse avant d'atteindre le port si interdit ou hors budget.
    ///
    /// # Errors
    /// Retourne [`AutomationError::ModelCallsForbidden`] sous `forbidden` ou
    /// [`AutomationError::SupervisionBudgetExhausted`] si le plafond est atteint.
    pub fn request_call(
        &mut self,
        request: &ModelCallRequest,
    ) -> Result<ModelCallOutcome, AutomationError> {
        if self.policy == ModelPolicy::Forbidden || self.mode == ExecutionMode::DeterministicReplay
        {
            self.denied_attempts.push(DeniedModelAttempt {
                kind: request.kind,
                caller_step: request.caller_step.clone(),
                reason_code: "MODEL_CALLS_FORBIDDEN".to_owned(),
            });
            return Err(AutomationError::ModelCallsForbidden {
                kind: request.kind,
                caller: request.caller_step.clone(),
            });
        }
        if self.remaining_calls == 0 {
            self.denied_attempts.push(DeniedModelAttempt {
                kind: request.kind,
                caller_step: request.caller_step.clone(),
                reason_code: "SUPERVISION_BUDGET_EXHAUSTED".to_owned(),
            });
            return Err(AutomationError::SupervisionBudgetExhausted {
                reason: "nombre maximal d'appels de supervision atteint".to_owned(),
            });
        }
        if request.estimated_cost_microusd > self.remaining_cost_microusd {
            self.denied_attempts.push(DeniedModelAttempt {
                kind: request.kind,
                caller_step: request.caller_step.clone(),
                reason_code: "SUPERVISION_BUDGET_EXHAUSTED".to_owned(),
            });
            return Err(AutomationError::SupervisionBudgetExhausted {
                reason: "plafond monétaire de supervision insuffisant".to_owned(),
            });
        }

        self.remaining_calls -= 1;
        self.dispatch_count += 1;
        let outcome = self.port.invoke(request)?;
        self.remaining_cost_microusd = self
            .remaining_cost_microusd
            .saturating_sub(outcome.cost_microusd);
        self.total_cost_microusd = self
            .total_cost_microusd
            .saturating_add(outcome.cost_microusd);
        self.total_output_tokens = self
            .total_output_tokens
            .saturating_add(outcome.output_tokens);
        Ok(outcome)
    }
}

/// Exigence modèle déclarée par une opération du catalogue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationModelRequirement {
    /// Opération purement mécanique, sans dépendance modèle.
    None,
    /// Opération invoquant un modèle (LLM, vision, embedding, résumé).
    RequiresModel,
    /// Dépendance opaque non qualifiée comme exempte de modèle.
    UnqualifiedOpaque,
}

/// Garantie d'isolation disponible sur la plateforme ou le profil d'exécution (`REQ-AUTO-014`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationGuarantee {
    /// Opération médiée purement en Rust sans sous-processus ni réseau libre.
    MediatedPure,
    /// Exécution confinée par le backend OS et proxy d'egress.
    Confined {
        /// Indique si le backend d'isolation requis est effectivement disponible.
        backend_available: bool,
    },
    /// Exécution non confinée (réseau ou descendants libres).
    OpaqueUnbounded,
}

/// Capacités qualifiées d'une opération d'action référencée dans l'AST.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationCapability {
    /// Identifiant de l'opération.
    pub operation_id: String,
    /// Version exacte de l'opération.
    pub version: u64,
    /// Exigence vis-à-vis des modèles.
    pub model_requirement: OperationModelRequirement,
    /// Niveau d'isolation réel disponible.
    pub isolation: IsolationGuarantee,
}

/// Contrôle statique de cohérence entre un AST décodé, un mode d'exécution et les capacités
/// d'opérations (`REQ-AUTO-001`, `REQ-AUTO-003`, `REQ-AUTO-006`, `REQ-AUTO-014`).
///
/// # Errors
/// Retourne [`AutomationError`] si le profil, la politique modèle, les nœuds ou le confinement
/// contredisent le mode demandé.
pub fn validate_workflow_for_mode(
    definition: &Definition,
    mode: ExecutionMode,
    capabilities: &[OperationCapability],
) -> Result<(), AutomationError> {
    if !matches!(definition.profile(), Profile::V1_1 | Profile::V1_2) {
        return Err(AutomationError::ModePolicyMismatch {
            reason: format!(
                "le profil `{}` ne supporte pas le mode d'automatisation `{}`",
                definition.schema_version(),
                mode
            ),
        });
    }

    let policy = definition
        .model_policy()
        .map(domain_model_policy)
        .ok_or_else(|| AutomationError::ModePolicyMismatch {
            reason: "model_policy obligatoire pour les profils d'automatisation".to_owned(),
        })?;

    match mode {
        ExecutionMode::DeterministicReplay => {
            if policy != ModelPolicy::Forbidden {
                return Err(AutomationError::ModePolicyMismatch {
                    reason: "le mode replay exige model_policy=forbidden".to_owned(),
                });
            }
            if definition.bindings().count() != 0 {
                return Err(AutomationError::ModePolicyMismatch {
                    reason: "le mode replay exige des bindings vides".to_owned(),
                });
            }
            let budget = definition.budget();
            if budget.max_llm_calls().get() != 0
                || budget.max_output_tokens().get() != 0
                || budget.max_cost_microusd().get() != 0
                || budget.max_agent_executions().get() != 0
            {
                return Err(AutomationError::ModePolicyMismatch {
                    reason: "le mode replay exige des budgets modèle et agents nuls".to_owned(),
                });
            }
            for node in definition.body().walk() {
                match node.kind() {
                    NodeKind::Task(_) => {
                        return Err(AutomationError::ModelCallsForbidden {
                            kind: ModelRequestKind::TextGeneration,
                            caller: node.id().as_str().to_owned(),
                        });
                    }
                    NodeKind::Action(action) => {
                        if let Some(cap) = capabilities.iter().find(|cap| {
                            cap.operation_id == action.operation().id.as_str()
                                && cap.version == action.operation().version.get()
                        }) {
                            check_replay_capability(cap, node.id().as_str())?;
                        }
                    }
                    _ => {}
                }
            }
        }
        ExecutionMode::SupervisedBlocks => {
            if policy != ModelPolicy::AllowedBounded {
                return Err(AutomationError::ModePolicyMismatch {
                    reason: "le mode supervised exige model_policy=allowed_bounded".to_owned(),
                });
            }
            let budget = definition.budget();
            if budget.max_llm_calls().get() == 0 || budget.max_agent_executions().get() == 0 {
                return Err(AutomationError::ModePolicyMismatch {
                    reason: "le mode supervised exige des plafonds modèle et agents positifs"
                        .to_owned(),
                });
            }
        }
    }
    Ok(())
}

/// Raccourci vérifiant l'AST contre le mode demandé sans capacités externes supplémentaires.
///
/// # Errors
/// Retourne [`AutomationError`] si le mode et la définition sont incompatibles.
pub fn validate_workflow_mode(
    definition: &Definition,
    mode: ExecutionMode,
) -> Result<(), AutomationError> {
    validate_workflow_for_mode(definition, mode, &[])
}

fn check_replay_capability(
    cap: &OperationCapability,
    step_id: &str,
) -> Result<(), AutomationError> {
    match cap.model_requirement {
        OperationModelRequirement::None => {}
        OperationModelRequirement::RequiresModel => {
            return Err(AutomationError::ModelCallsForbidden {
                kind: ModelRequestKind::TextGeneration,
                caller: format!("{step_id}:{}", cap.operation_id),
            });
        }
        OperationModelRequirement::UnqualifiedOpaque => {
            return Err(AutomationError::IsolationUnavailable {
                reason: format!(
                    "opération `{}` v{} non qualifiée pour le replay sans modèle",
                    cap.operation_id, cap.version
                ),
            });
        }
    }
    match cap.isolation {
        IsolationGuarantee::MediatedPure
        | IsolationGuarantee::Confined {
            backend_available: true,
        } => Ok(()),
        IsolationGuarantee::Confined {
            backend_available: false,
        } => Err(AutomationError::IsolationUnavailable {
            reason: format!(
                "backend d'isolation indisponible pour `{}` v{}",
                cap.operation_id, cap.version
            ),
        }),
        IsolationGuarantee::OpaqueUnbounded => Err(AutomationError::IsolationUnavailable {
            reason: format!(
                "exécution non confinée incompatible avec l'attestation sans modèle (`{}` v{})",
                cap.operation_id, cap.version
            ),
        }),
    }
}

/// Calcule l'empreinte canonique RFC 8785 (JCS + SHA-256) d'une valeur sérialisable.
///
/// # Errors
/// Retourne [`AutomationError::ContractViolation`] si la sérialisation JSON canonique échoue.
pub fn canonical_jcs_digest<T: Serialize>(value: &T) -> Result<Sha256Digest, AutomationError> {
    let bytes = serde_jcs::to_vec(value).map_err(|err| AutomationError::ContractViolation {
        reason: format!("sérialisation JCS impossible : {err}"),
    })?;
    Ok(Sha256Digest::from_bytes(&bytes))
}
