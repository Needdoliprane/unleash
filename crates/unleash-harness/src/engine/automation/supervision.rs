// SPDX-License-Identifier: Apache-2.0
//! Supervision par blocs bornés (`INV-060`, `INV-064`), distincte du replay sans modèle :
//! checkpoints durables sérialisables, curseur de reprise, garde d'approbation humaine
//! `ApprovalGate` (`REQ-AUTO-017`), plafond d'itérations et d'escalades, et mandat de réparation.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use unleash_domain::{ModelPolicy, ReconcileOutcome, Sha256Digest};

use super::{
    AutomationError, ExecutionMode, ModelCallPort, ModelCallRequest, ModelDispatchGate,
    canonical_jcs_digest,
};

/// Issue de collecte d'un bloc d'observation (`automation-observation.schema.json`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationOutcome {
    /// Collecte réussie et complète.
    Observed,
    /// Échec métier anticipé par le contrat.
    ExpectedFailure,
    /// Collecte ou issue incertaine.
    Unknown,
}

/// État agrégé des effets externes dans le bloc observé (`automation-observation.schema.json`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectState {
    /// Aucune mutation externe produite dans ce bloc.
    None,
    /// Toutes les mutations du bloc ont une issue connue.
    Known,
    /// Au moins un effet externe a une issue inconnue (`outcome_unknown`).
    Unknown,
}

/// Rapport d'observation typé d'un bloc mécanique (`automation-observation.schema.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationReport {
    /// Version de schéma (`unleash.automation-observation.v1`).
    pub schema_version: String,
    /// Identifiant du run.
    pub run_id: String,
    /// Identifiant d'activation de l'étape d'observation.
    pub step_activation_id: String,
    /// Révision observée.
    pub observed_revision: u64,
    /// Issue de la collecte.
    pub outcome: ObservationOutcome,
    /// Indique si le bloc autorise la poursuite mécanique vers la suite prévue.
    pub safe_to_continue: bool,
    /// État agrégé des effets externes du bloc.
    pub effect_state: EffectState,
    /// Explication partageable.
    pub reason: String,
    /// Références aux actions exécutées dans le bloc.
    pub action_refs: Vec<String>,
    /// Références aux assertions vérifiées.
    pub assertion_refs: Vec<String>,
    /// Références aux journaux structurés.
    pub log_refs: Vec<String>,
    /// Limites de capture ou de visibilité constatées.
    pub capture_limits: Vec<String>,
    /// Résultat consolidé des assertions métier obligatoires.
    pub mandatory_assertions_passed: bool,
}

impl ObservationReport {
    /// Vérifie les invariants structurels de `automation-observation.schema.json`.
    ///
    /// # Errors
    /// Retourne [`AutomationError::ContractViolation`] si les champs sont incohérents
    /// (par exemple `effect_state = unknown` avec `safe_to_continue = true` ou sans `action_refs`).
    pub fn validate(&self) -> Result<(), AutomationError> {
        if self.schema_version != "unleash.automation-observation.v1" {
            return Err(AutomationError::ContractViolation {
                reason: format!(
                    "schema_version d'observation inattendu : `{}`",
                    self.schema_version
                ),
            });
        }
        if self.run_id.trim().is_empty() || self.step_activation_id.trim().is_empty() {
            return Err(AutomationError::ContractViolation {
                reason: "run_id et step_activation_id obligatoires".to_owned(),
            });
        }
        if self.effect_state == EffectState::Unknown
            && (self.safe_to_continue
                || self.outcome != ObservationOutcome::Unknown
                || self.action_refs.is_empty())
        {
            return Err(AutomationError::ContractViolation {
                reason: "effect_state=unknown impose outcome=unknown, safe_to_continue=false et >=1 action_ref"
                    .to_owned(),
            });
        }
        if self.outcome != ObservationOutcome::Observed && self.safe_to_continue {
            return Err(AutomationError::ContractViolation {
                reason: "safe_to_continue ne peut valoir true hors outcome=observed".to_owned(),
            });
        }
        if self.effect_state == EffectState::Known && self.action_refs.is_empty() {
            return Err(AutomationError::ContractViolation {
                reason: "effect_state=known exige au moins un action_ref".to_owned(),
            });
        }
        if !self.mandatory_assertions_passed && self.safe_to_continue {
            return Err(AutomationError::ContractViolation {
                reason: "safe_to_continue interdit quand une assertion obligatoire échoue"
                    .to_owned(),
            });
        }
        Ok(())
    }
}

/// Politique de point de contrôle à l'issue d'un bloc mécanique.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointPolicy {
    /// Clôture purement mécanique sans appel superviseur.
    MechanicalOnly,
    /// Checkpoint nommé demandant une décision `leader_decision` bornée.
    LeaderReview,
}

/// Garde d'approbation humaine attachée à un bloc (`REQ-AUTO-017`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ApprovalGatePolicy {
    /// Aucune approbation humaine préalable requise.
    None,
    /// Approbation humaine requise avant le démarrage du bloc.
    RequiredBeforeBlock {
        /// Identifiant stable de la porte d'approbation.
        gate_id: String,
        /// Motif affiché à l'approbateur.
        reason: String,
    },
    /// Approbation requise uniquement si un challenge ou une ambiguïté survient.
    RequiredOnChallenge,
}

/// Définition d'un bloc mécanique supervisé.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockSpec {
    /// Identifiant du bloc dans la procédure publiée.
    pub block_id: String,
    /// Nombre d'actions mécaniques élémentaires comprises dans le bloc.
    pub action_count: u32,
    /// Politique de checkpoint en fin de bloc.
    pub checkpoint_policy: CheckpointPolicy,
    /// Garde d'approbation humaine du bloc.
    pub approval_gate: ApprovalGatePolicy,
    /// Branches correctives prépubliées autorisées pour `SupervisorDecision::Correct`.
    pub declared_corrective_branches: Vec<String>,
    /// Routes d'exceptions métier explicitement déclarées dans le graphe publié.
    pub declared_exception_routes: Vec<String>,
}

/// Plafonds bornés de la supervision par blocs (`REQ-AUTO-001`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupervisionBudget {
    /// Nombre maximal d'itérations / activations de blocs.
    pub max_iterations: u32,
    /// Plafond d'appels au superviseur LLM sur l'ensemble du run.
    pub max_supervisor_calls: u32,
    /// Plafond d'escalades vers l'autorité humaine.
    pub max_escalations: u32,
    /// Budget monétaire maximal en micro-USD.
    pub max_cost_microusd: u64,
}

/// Contrat de sortie fermé d'une tâche `leader_decision` (`automation-supervisor-skill.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
pub enum SupervisorDecision {
    /// Poursuivre vers le bloc suivant si les assertions et préconditions sont satisfaites.
    Continue {
        /// Justification partageable.
        reason: String,
        /// Identifiant exact du bundle examiné.
        evidence_bundle_id: String,
        /// Révision exacte examinée.
        observed_revision: u64,
    },
    /// Demander l'observation ou la réconciliation d'un effet incertain.
    Reconcile {
        /// Justification partageable.
        reason: String,
        /// Identifiant exact du bundle examiné.
        evidence_bundle_id: String,
        /// Révision exacte examinée.
        observed_revision: u64,
        /// Actions cibles à réconcilier.
        target_action_refs: Vec<String>,
    },
    /// Sélectionner une branche corrective déjà publiée dans le graphe.
    Correct {
        /// Justification partageable.
        reason: String,
        /// Identifiant exact du bundle examiné.
        evidence_bundle_id: String,
        /// Révision exacte examinée.
        observed_revision: u64,
        /// Identifiant de la branche corrective déclarée.
        corrective_branch_id: String,
    },
    /// Escalader vers l'autorité humaine ou le propriétaire N+2.
    Escalate {
        /// Justification partageable.
        reason: String,
        /// Identifiant exact du bundle examiné.
        evidence_bundle_id: String,
        /// Révision exacte examinée.
        observed_revision: u64,
    },
}

impl SupervisorDecision {
    fn evidence_coords(&self) -> (&str, u64) {
        match self {
            Self::Continue {
                evidence_bundle_id,
                observed_revision,
                ..
            }
            | Self::Reconcile {
                evidence_bundle_id,
                observed_revision,
                ..
            }
            | Self::Correct {
                evidence_bundle_id,
                observed_revision,
                ..
            }
            | Self::Escalate {
                evidence_bundle_id,
                observed_revision,
                ..
            } => (evidence_bundle_id.as_str(), *observed_revision),
        }
    }
}

/// Décision humaine répondant à un `ApprovalGate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalDecision {
    /// Identifiant de la porte ciblée.
    pub gate_id: String,
    /// Acteur humain ayant rendu la décision.
    pub actor_id: String,
    /// `true` pour autoriser le bloc, `false` pour refuser.
    pub approved: bool,
    /// Justification traçable.
    pub reason: String,
}

/// Signalement d'un défi humain (MFA, CAPTCHA, session expirée) (`REQ-AUTO-017`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanChallenge {
    /// Cause du blocage humain.
    pub reason: String,
    /// Identité de compte attendue après réauthentification.
    pub expected_account: String,
}

/// Résultat d'une réobservation mécanique après `AcceptStep` (`REQ-AUTO-017`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanReobservation {
    /// Compte effectivement observé après intervention humaine.
    pub observed_account: String,
    /// Indique si le mandat reste valide.
    pub mandate_valid: bool,
    /// Indique si les préconditions du bloc sont rétablies.
    pub preconditions_met: bool,
}

/// Trace durable d'un bloc achevé dans le checkpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompletedBlockRecord {
    /// Identifiant du bloc achevé.
    pub block_id: String,
    /// Nombre d'actions mécaniques du bloc.
    pub action_count: u32,
    /// Empreinte du rapport d'observation du bloc.
    pub observation_digest: Sha256Digest,
    /// Décision appliquée à la clôture (le cas échéant).
    pub decision: Option<SupervisorDecision>,
    /// Fence sous lequel le bloc a été validé.
    pub fence: u64,
}

/// État exact de la machine à états de supervision par blocs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum SupervisionState {
    /// Prêt à exécuter le bloc à `next_block_index`.
    Ready,
    /// Bloqué en attente d'approbation humaine sur un `ApprovalGate`.
    AwaitingApproval {
        /// Identifiant de la porte.
        gate_id: String,
        /// Index du bloc en attente.
        block_index: usize,
        /// Motif affiché.
        reason: String,
    },
    /// Bloc collecté, en attente de la décision bornée du superviseur.
    AwaitingSupervisorDecision {
        /// Index du bloc examiné.
        block_index: usize,
        /// Identifiant de bundle attendu dans la réponse.
        evidence_bundle_id: String,
        /// Révision attendue dans la réponse.
        observed_revision: u64,
    },
    /// Bloqué sur intervention humaine (`AUTOMATION_HUMAN_STEP_REQUIRED`).
    WaitingHumanEvidence {
        /// Index du bloc suspendu.
        block_index: usize,
        /// Cause du blocage.
        reason: String,
        /// Compte attendu lors de la réobservation.
        expected_account: String,
        /// `true` une fois `AcceptStep` reçu (la réobservation reste requise).
        intervention_declared_done: bool,
    },
    /// Suspendu sur au moins un effet externe inconnu (`UNRESOLVED_EFFECT`).
    SuspendedUnknownEffect {
        /// Index du bloc suspendu.
        block_index: usize,
        /// Références d'actions restant à réconcilier.
        unresolved_action_refs: Vec<String>,
        /// Motif de suspension.
        reason: String,
    },
    /// Suspendu sur échec non routé sans auto-retry aveugle.
    SuspendedFailure {
        /// Index du bloc en échec.
        block_index: usize,
        /// Code d'échec.
        code: String,
        /// Détail de l'échec.
        reason: String,
    },
    /// Escaladé vers l'autorité humaine.
    Escalated {
        /// Index du bloc escaladé.
        block_index: usize,
        /// Justification.
        reason: String,
    },
    /// Tous les blocs prévus ont abouti (état terminal).
    Completed {
        /// Nombre de blocs terminés.
        blocks_executed: usize,
        /// Total cumulé d'actions mécaniques exécutées.
        total_actions_executed: u64,
    },
}

/// Checkpoint durable sérialisable permettant la reprise exacte au bloc suivant (`REQ-AUTO-012`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupervisionCheckpoint {
    /// Version de schéma du checkpoint.
    pub schema_version: String,
    /// Identifiant du workflow épinglé.
    pub workflow_id: String,
    /// Version du workflow épinglée.
    pub workflow_version: u64,
    /// Empreinte exacte du workflow engagé (`REQ-AUTO-004`).
    pub workflow_digest: Sha256Digest,
    /// Empreinte exacte des données CSV engagées.
    pub data_revision_digest: Sha256Digest,
    /// Empreinte canonique des blocs épinglés (`REQ-AUTO-004`, `REQ-AUTO-012`).
    pub blocks_digest: Sha256Digest,
    /// Budget épinglé à respecter sur toute reprise (`REQ-AUTO-004`).
    pub budget: SupervisionBudget,
    /// Mode d'exécution engagé.
    pub mode: ExecutionMode,
    /// Politique modèle engagée.
    pub model_policy: ModelPolicy,
    /// Index du prochain bloc à exécuter (curseur de reprise).
    pub next_block_index: usize,
    /// Blocs déjà validés à ne jamais ré-exécuter lors d'une reprise.
    pub completed_blocks: Vec<CompletedBlockRecord>,
    /// Total cumulé d'actions mécaniques exécutées.
    pub total_actions_executed: u64,
    /// Itérations consommées (préservées entre reprises).
    pub iterations_used: u32,
    /// Appels superviseur consommés (préservés entre reprises).
    pub supervisor_calls_used: u32,
    /// Escalades consommées.
    pub escalations_used: u32,
    /// Coût modèle cumulé en micro-USD.
    pub cost_microusd_used: u64,
    /// Fence d'autorité courant.
    pub fence: u64,
    /// État courant de la machine.
    pub state: SupervisionState,
    /// Dernière observation enregistrée en attente de décision ou réconciliation.
    pub last_observation: Option<ObservationReport>,
    /// Portes d'approbation déjà validées.
    pub approved_gates: Vec<String>,
    /// Effets externes restant à réconcilier.
    pub unresolved_effects: Vec<String>,
    /// Indique si au moins un effet réconcilié du bloc courant a été confirmé réussi.
    pub any_confirmed_success_in_block: bool,
    /// Indique si au moins un effet réconcilié du bloc courant a été confirmé en échec (`ConfirmedFailureNoEffect`).
    pub any_confirmed_failure_in_block: bool,
    /// Empreinte SHA-256 RFC 8785 d'intégrité du checkpoint.
    pub checkpoint_digest: Sha256Digest,
}

#[derive(Serialize)]
struct CheckpointDigestPayload<'a> {
    schema_version: &'a str,
    workflow_id: &'a str,
    workflow_version: u64,
    workflow_digest: Sha256Digest,
    data_revision_digest: Sha256Digest,
    blocks_digest: Sha256Digest,
    budget: &'a SupervisionBudget,
    mode: ExecutionMode,
    model_policy: ModelPolicy,
    next_block_index: usize,
    completed_blocks: &'a [CompletedBlockRecord],
    total_actions_executed: u64,
    iterations_used: u32,
    supervisor_calls_used: u32,
    escalations_used: u32,
    cost_microusd_used: u64,
    fence: u64,
    state: &'a SupervisionState,
    last_observation: &'a Option<ObservationReport>,
    approved_gates: &'a [String],
    unresolved_effects: &'a [String],
    any_confirmed_success_in_block: bool,
    any_confirmed_failure_in_block: bool,
}

impl SupervisionCheckpoint {
    /// Vérifie l'empreinte d'intégrité RFC 8785 du checkpoint.
    #[must_use]
    pub fn verify_integrity(&self) -> bool {
        let payload = CheckpointDigestPayload {
            schema_version: &self.schema_version,
            workflow_id: &self.workflow_id,
            workflow_version: self.workflow_version,
            workflow_digest: self.workflow_digest,
            data_revision_digest: self.data_revision_digest,
            blocks_digest: self.blocks_digest,
            budget: &self.budget,
            mode: self.mode,
            model_policy: self.model_policy,
            next_block_index: self.next_block_index,
            completed_blocks: &self.completed_blocks,
            total_actions_executed: self.total_actions_executed,
            iterations_used: self.iterations_used,
            supervisor_calls_used: self.supervisor_calls_used,
            escalations_used: self.escalations_used,
            cost_microusd_used: self.cost_microusd_used,
            fence: self.fence,
            state: &self.state,
            last_observation: &self.last_observation,
            approved_gates: &self.approved_gates,
            unresolved_effects: &self.unresolved_effects,
            any_confirmed_success_in_block: self.any_confirmed_success_in_block,
            any_confirmed_failure_in_block: self.any_confirmed_failure_in_block,
        };
        canonical_jcs_digest(&payload).is_ok_and(|digest| digest == self.checkpoint_digest)
    }
}

/// Machine à états pure orchestrant la supervision par blocs bornés (`INV-060`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SupervisionSession {
    workflow_id: String,
    workflow_version: u64,
    workflow_digest: Sha256Digest,
    data_revision_digest: Sha256Digest,
    blocks_digest: Sha256Digest,
    mode: ExecutionMode,
    model_policy: ModelPolicy,
    blocks: Vec<BlockSpec>,
    budget: SupervisionBudget,
    next_block_index: usize,
    completed_blocks: Vec<CompletedBlockRecord>,
    total_actions_executed: u64,
    iterations_used: u32,
    supervisor_calls_used: u32,
    escalations_used: u32,
    cost_microusd_used: u64,
    fence: u64,
    state: SupervisionState,
    last_observation: Option<ObservationReport>,
    approved_gates: BTreeSet<String>,
    unresolved_effects: BTreeSet<String>,
    any_confirmed_success_in_block: bool,
    any_confirmed_failure_in_block: bool,
}

impl SupervisionSession {
    /// Démarre une session de supervision par blocs sous `ExecutionMode::SupervisedBlocks` et
    /// `ModelPolicy::AllowedBounded`.
    ///
    /// # Errors
    /// Retourne [`AutomationError::ModePolicyMismatch`] si le mode ou la politique relèvent du replay,
    /// ou [`AutomationError::ContractViolation`] si la liste de blocs ou le budget d'itérations est vide.
    #[expect(
        clippy::too_many_arguments,
        reason = "Constructeur complet épinglant mode, politique, digests, blocs et budgets de supervision"
    )]
    pub fn new(
        mode: ExecutionMode,
        model_policy: ModelPolicy,
        workflow_id: String,
        workflow_version: u64,
        workflow_digest: Sha256Digest,
        data_revision_digest: Sha256Digest,
        blocks: Vec<BlockSpec>,
        budget: SupervisionBudget,
    ) -> Result<Self, AutomationError> {
        if mode != ExecutionMode::SupervisedBlocks || model_policy != ModelPolicy::AllowedBounded {
            return Err(AutomationError::ModePolicyMismatch {
                reason:
                    "la supervision par blocs exige mode=supervised et model_policy=allowed_bounded"
                        .to_owned(),
            });
        }
        if blocks.is_empty() {
            return Err(AutomationError::ContractViolation {
                reason: "au moins un bloc requis pour la supervision".to_owned(),
            });
        }
        if budget.max_iterations == 0 {
            return Err(AutomationError::ContractViolation {
                reason: "max_iterations doit être >= 1".to_owned(),
            });
        }
        let blocks_digest = canonical_jcs_digest(&blocks)?;
        Ok(Self {
            workflow_id,
            workflow_version,
            workflow_digest,
            data_revision_digest,
            blocks_digest,
            mode,
            model_policy,
            blocks,
            budget,
            next_block_index: 0,
            completed_blocks: Vec::new(),
            total_actions_executed: 0,
            iterations_used: 0,
            supervisor_calls_used: 0,
            escalations_used: 0,
            cost_microusd_used: 0,
            fence: 1,
            state: SupervisionState::Ready,
            last_observation: None,
            approved_gates: BTreeSet::new(),
            unresolved_effects: BTreeSet::new(),
            any_confirmed_success_in_block: false,
            any_confirmed_failure_in_block: false,
        })
    }

    /// Fence courant du worker autorisé.
    #[must_use]
    pub const fn fence(&self) -> u64 {
        self.fence
    }

    /// État courant de la session.
    #[must_use]
    pub const fn state(&self) -> &SupervisionState {
        &self.state
    }

    /// Index du prochain bloc à exécuter.
    #[must_use]
    pub const fn next_block_index(&self) -> usize {
        self.next_block_index
    }

    /// Blocs déjà achevés et scellés par checkpoint.
    #[must_use]
    pub fn completed_blocks(&self) -> &[CompletedBlockRecord] {
        &self.completed_blocks
    }

    /// Nombre d'appels superviseur déjà consommés.
    #[must_use]
    pub const fn supervisor_calls_used(&self) -> u32 {
        self.supervisor_calls_used
    }

    /// Dernière observation enregistrée sur le bloc courant ou précédent.
    #[must_use]
    pub const fn last_observation(&self) -> Option<&ObservationReport> {
        self.last_observation.as_ref()
    }

    /// Exécute et observe le bloc courant sous `fence`.
    ///
    /// # Errors
    /// Retourne [`AutomationError`] si le fence est périmé, si l'état n'est pas `Ready`,
    /// si une approbation humaine est requise, si le budget d'itérations est épuisé, si l'effet
    /// est inconnu ou si un échec sans route déclarée survient.
    pub fn step_block(
        &mut self,
        fence: u64,
        observation: ObservationReport,
    ) -> Result<(), AutomationError> {
        self.check_fence(fence)?;
        let block = self.prepare_block_execution()?;
        observation.validate()?;
        let observed = canonical_jcs_digest(&observation)?;
        if self
            .completed_blocks
            .iter()
            .any(|b| b.observation_digest == observed)
        {
            return Err(AutomationError::ContractViolation {
                reason: "observation déjà enregistrée dans un bloc terminé".to_owned(),
            });
        }
        self.iterations_used += 1;
        self.total_actions_executed = self
            .total_actions_executed
            .saturating_add(u64::from(block.action_count));
        self.record_block_observation(&block, observation)
    }

    fn prepare_block_execution(&mut self) -> Result<BlockSpec, AutomationError> {
        match &self.state {
            SupervisionState::Ready => {}
            SupervisionState::WaitingHumanEvidence { reason, .. } => {
                return Err(AutomationError::HumanStepRequired {
                    reason: reason.clone(),
                });
            }
            SupervisionState::SuspendedUnknownEffect {
                unresolved_action_refs,
                ..
            } => {
                let first = unresolved_action_refs
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "unknown".to_owned());
                return Err(AutomationError::UnresolvedEffect { effect_key: first });
            }
            _ => {
                return Err(AutomationError::ContractViolation {
                    reason: format!("step_block impossible depuis l'état {:?}", self.state),
                });
            }
        }

        let Some(block) = self.blocks.get(self.next_block_index).cloned() else {
            return Err(AutomationError::ContractViolation {
                reason: "index de bloc hors bornes".to_owned(),
            });
        };

        if let ApprovalGatePolicy::RequiredBeforeBlock { gate_id, reason } = &block.approval_gate
            && !self.approved_gates.contains(gate_id)
        {
            self.state = SupervisionState::AwaitingApproval {
                gate_id: gate_id.clone(),
                block_index: self.next_block_index,
                reason: reason.clone(),
            };
            return Err(AutomationError::HumanStepRequired {
                reason: reason.clone(),
            });
        }

        if self.iterations_used >= self.budget.max_iterations {
            return Err(AutomationError::SupervisionBudgetExhausted {
                reason: "plafond max_iterations atteint".to_owned(),
            });
        }
        Ok(block)
    }

    fn record_block_observation(
        &mut self,
        block: &BlockSpec,
        observation: ObservationReport,
    ) -> Result<(), AutomationError> {
        if observation.effect_state == EffectState::Unknown {
            for action_ref in &observation.action_refs {
                let _ = self.unresolved_effects.insert(action_ref.clone());
            }
            let unresolved: Vec<String> = self.unresolved_effects.iter().cloned().collect();
            let first = unresolved
                .first()
                .cloned()
                .unwrap_or_else(|| "unknown".to_owned());
            self.state = SupervisionState::SuspendedUnknownEffect {
                block_index: self.next_block_index,
                unresolved_action_refs: unresolved,
                reason: observation.reason.clone(),
            };
            self.last_observation = Some(observation);
            return Err(AutomationError::UnresolvedEffect { effect_key: first });
        }

        if observation.outcome == ObservationOutcome::ExpectedFailure {
            if block.declared_exception_routes.is_empty() {
                let reason = observation.reason.clone();
                self.state = SupervisionState::SuspendedFailure {
                    block_index: self.next_block_index,
                    code: "UNHANDLED_BLOCK_FAILURE".to_owned(),
                    reason: reason.clone(),
                };
                self.last_observation = Some(observation);
                return Err(AutomationError::BusinessPostconditionFailed {
                    detail: reason,
                    locked_effect_key: None,
                });
            }
            self.enter_leader_review(block, observation);
            return Ok(());
        }

        match block.checkpoint_policy {
            CheckpointPolicy::MechanicalOnly => {
                if !observation.mandatory_assertions_passed || !observation.safe_to_continue {
                    let reason = observation.reason.clone();
                    self.state = SupervisionState::SuspendedFailure {
                        block_index: self.next_block_index,
                        code: "BUSINESS_POSTCONDITION_FAILED".to_owned(),
                        reason: reason.clone(),
                    };
                    self.last_observation = Some(observation);
                    return Err(AutomationError::BusinessPostconditionFailed {
                        detail: reason,
                        locked_effect_key: None,
                    });
                }
                let obs_digest = canonical_jcs_digest(&observation)?;
                self.last_observation = Some(observation);
                self.seal_block(block, obs_digest, None);
                Ok(())
            }
            CheckpointPolicy::LeaderReview => {
                self.enter_leader_review(block, observation);
                Ok(())
            }
        }
    }

    fn enter_leader_review(&mut self, block: &BlockSpec, observation: ObservationReport) {
        let evidence_bundle_id = format!("{}:{}", block.block_id, observation.observed_revision);
        let rev = observation.observed_revision;
        self.last_observation = Some(observation);
        self.state = SupervisionState::AwaitingSupervisorDecision {
            block_index: self.next_block_index,
            evidence_bundle_id,
            observed_revision: rev,
        };
    }

    /// Enregistre une décision humaine sur un `ApprovalGate`.
    ///
    /// # Errors
    /// Retourne [`AutomationError::ContractViolation`] si la porte ou l'état ne correspond pas,
    /// ou [`AutomationError::PermissionDenied`] si la décision refuse.
    pub fn grant_approval(&mut self, decision: ApprovalDecision) -> Result<(), AutomationError> {
        let SupervisionState::AwaitingApproval { gate_id, .. } = &self.state else {
            return Err(AutomationError::ContractViolation {
                reason: "aucune approbation humaine en attente".to_owned(),
            });
        };
        if gate_id != &decision.gate_id {
            return Err(AutomationError::ContractViolation {
                reason: format!(
                    "identifiant de porte incohérent : attendu `{gate_id}`, reçu `{}`",
                    decision.gate_id
                ),
            });
        }
        if !decision.approved {
            self.state = SupervisionState::SuspendedFailure {
                block_index: self.next_block_index,
                code: "APPROVAL_DENIED".to_owned(),
                reason: decision.reason.clone(),
            };
            return Err(AutomationError::PermissionDenied {
                reason: decision.reason,
            });
        }
        let _ = self.approved_gates.insert(decision.gate_id);
        self.state = SupervisionState::Ready;
        Ok(())
    }

    /// Bascule le run en attente d'intervention humaine (MFA, CAPTCHA, session expirée)
    /// (`REQ-AUTO-017`).
    ///
    /// # Errors
    /// Retourne [`AutomationError::ContractViolation`] si le run est déjà terminal ou bloqué sur
    /// un effet inconnu.
    pub fn raise_human_challenge(
        &mut self,
        challenge: HumanChallenge,
    ) -> Result<(), AutomationError> {
        if !matches!(
            self.state,
            SupervisionState::Ready
                | SupervisionState::AwaitingApproval { .. }
                | SupervisionState::AwaitingSupervisorDecision { .. }
        ) {
            return Err(AutomationError::ContractViolation {
                reason: "challenge humain invalide depuis l'état courant".to_owned(),
            });
        }
        self.state = SupervisionState::WaitingHumanEvidence {
            block_index: self.next_block_index,
            reason: challenge.reason,
            expected_account: challenge.expected_account,
            intervention_declared_done: false,
        };
        Ok(())
    }

    /// Déclare la fin de l'intervention humaine (`AcceptStep`) sans lever le blocage avant
    /// réobservation (`REQ-AUTO-017`).
    ///
    /// # Errors
    /// Retourne [`AutomationError::ContractViolation`] si aucune attente humaine n'est active.
    pub fn accept_step_intervention_done(&mut self) -> Result<(), AutomationError> {
        let SupervisionState::WaitingHumanEvidence {
            intervention_declared_done,
            ..
        } = &mut self.state
        else {
            return Err(AutomationError::ContractViolation {
                reason: "AcceptStep réservé à l'état WaitingHumanEvidence".to_owned(),
            });
        };
        *intervention_declared_done = true;
        Ok(())
    }

    /// Revalide identité, mandat et préconditions après `AcceptStep` (`REQ-AUTO-017`).
    ///
    /// # Errors
    /// Retourne [`AutomationError::AccountMismatch`] si le compte a changé, ou
    /// [`AutomationError::HumanStepRequired`] si `AcceptStep` manque ou si les préconditions
    /// restent insatisfaites.
    pub fn complete_human_reobservation(
        &mut self,
        reobs: HumanReobservation,
    ) -> Result<(), AutomationError> {
        let SupervisionState::WaitingHumanEvidence {
            expected_account,
            intervention_declared_done,
            ..
        } = &self.state
        else {
            return Err(AutomationError::ContractViolation {
                reason: "aucune attente humaine en cours de réobservation".to_owned(),
            });
        };
        if !*intervention_declared_done {
            return Err(AutomationError::HumanStepRequired {
                reason: "AcceptStep requis avant la réobservation".to_owned(),
            });
        }
        if reobs.observed_account != *expected_account {
            return Err(AutomationError::AccountMismatch {
                expected: expected_account.clone(),
                observed: reobs.observed_account,
            });
        }
        if !reobs.mandate_valid || !reobs.preconditions_met {
            return Err(AutomationError::HumanStepRequired {
                reason: "mandat ou préconditions toujours insatisfaits après intervention"
                    .to_owned(),
            });
        }
        self.state = SupervisionState::Ready;
        Ok(())
    }

    /// Invoque le port modèle borné à un checkpoint déclaré et applique la décision typée.
    ///
    /// # Errors
    /// Retourne [`AutomationError`] si le fence est périmé, si les budgets de supervision sont
    /// épuisés, si la réponse du modèle ne respecte pas le schéma fermé [`SupervisorDecision`] ou
    /// si la décision contredit l'observation.
    pub fn invoke_supervisor<P: ModelCallPort>(
        &mut self,
        fence: u64,
        gate: &mut ModelDispatchGate<'_, P>,
        request: &ModelCallRequest,
    ) -> Result<SupervisorDecision, AutomationError> {
        self.check_fence(fence)?;
        if !matches!(
            self.state,
            SupervisionState::AwaitingSupervisorDecision { .. }
        ) {
            return Err(AutomationError::ContractViolation {
                reason: "aucune revue de bloc en attente".to_owned(),
            });
        }
        if self.supervisor_calls_used >= self.budget.max_supervisor_calls {
            return Err(AutomationError::SupervisionBudgetExhausted {
                reason: format!(
                    "plafond d'appels superviseur atteint ({}/{})",
                    self.supervisor_calls_used, self.budget.max_supervisor_calls
                ),
            });
        }
        let remaining = self
            .budget
            .max_cost_microusd
            .checked_sub(self.cost_microusd_used);
        if remaining.is_none_or(|left| request.estimated_cost_microusd > left) {
            return Err(AutomationError::SupervisionBudgetExhausted {
                reason: "budget monétaire de supervision insuffisant".to_owned(),
            });
        }

        // A dispatched call counts even when the response is lost. A refusal
        // before dispatch costs no call, and only a response gives a known price.
        let previous_dispatches = gate.dispatch_count();
        let response = gate.request_call(request);
        if gate.dispatch_count() != previous_dispatches {
            self.supervisor_calls_used += 1;
        }
        let outcome = response?;
        self.cost_microusd_used = self
            .cost_microusd_used
            .saturating_add(outcome.cost_microusd);
        // Keep the observed charge in the checkpoint, but do not close this
        // block or start the next one on an underestimated supervisor call.
        if remaining.is_none_or(|left| outcome.cost_microusd > left) {
            let reason = "coût observé supérieur au budget de supervision restant".to_owned();
            self.state = SupervisionState::SuspendedFailure {
                block_index: self.next_block_index,
                code: "SUPERVISION_BUDGET_EXHAUSTED".to_owned(),
                reason: reason.clone(),
            };
            return Err(AutomationError::SupervisionBudgetExhausted { reason });
        }
        let decision: SupervisorDecision =
            serde_json::from_value(outcome.payload).map_err(|err| {
                AutomationError::ContractViolation {
                    reason: format!("sortie superviseur hors contrat fermé : {err}"),
                }
            })?;
        self.apply_supervisor_decision(fence, decision.clone())?;
        Ok(decision)
    }

    /// Valide et applique une décision typée (`continue`/`reconcile`/`correct`/`escalate`).
    ///
    /// # Errors
    /// Retourne [`AutomationError`] si le fence ou l'evidence bundle est périmé, si `continue`
    /// contredit une assertion ou un effet inconnu, ou si `correct` vise une branche non publiée.
    pub fn apply_supervisor_decision(
        &mut self,
        fence: u64,
        decision: SupervisorDecision,
    ) -> Result<(), AutomationError> {
        self.check_fence(fence)?;
        let (block_index, block, obs) = self.validate_decision_target(&decision)?;
        match &decision {
            SupervisorDecision::Continue { .. } => {
                if !obs.safe_to_continue
                    || !obs.mandatory_assertions_passed
                    || obs.outcome != ObservationOutcome::Observed
                    || obs.effect_state == EffectState::Unknown
                {
                    return Err(AutomationError::ContractViolation {
                        reason: "décision `continue` refusée : préconditions ou assertions obligatoires non satisfaites"
                            .to_owned(),
                    });
                }
                let obs_digest = canonical_jcs_digest(&obs)?;
                self.seal_block(&block, obs_digest, Some(decision));
                Ok(())
            }
            SupervisorDecision::Reconcile {
                reason,
                target_action_refs,
                ..
            } => {
                if target_action_refs.is_empty()
                    || target_action_refs.iter().any(|r| r.trim().is_empty())
                {
                    return Err(AutomationError::ContractViolation {
                        reason:
                            "SupervisorDecision::Reconcile exige >= 1 référence d'action non vide"
                                .to_owned(),
                    });
                }
                for action_ref in target_action_refs {
                    let _ = self.unresolved_effects.insert(action_ref.clone());
                }
                self.state = SupervisionState::SuspendedUnknownEffect {
                    block_index,
                    unresolved_action_refs: self.unresolved_effects.iter().cloned().collect(),
                    reason: reason.clone(),
                };
                Ok(())
            }
            SupervisorDecision::Correct {
                corrective_branch_id,
                ..
            } => {
                if !block
                    .declared_corrective_branches
                    .contains(corrective_branch_id)
                {
                    return Err(AutomationError::ContractViolation {
                        reason: format!(
                            "branche corrective non publiée `{corrective_branch_id}` refusée"
                        ),
                    });
                }
                let obs_digest = canonical_jcs_digest(&obs)?;
                self.seal_block(&block, obs_digest, Some(decision));
                Ok(())
            }
            SupervisorDecision::Escalate { reason, .. } => {
                if self.escalations_used >= self.budget.max_escalations {
                    return Err(AutomationError::SupervisionBudgetExhausted {
                        reason: "plafond d'escalades atteint".to_owned(),
                    });
                }
                self.escalations_used += 1;
                self.state = SupervisionState::Escalated {
                    block_index,
                    reason: reason.clone(),
                };
                Ok(())
            }
        }
    }

    fn validate_decision_target(
        &self,
        decision: &SupervisorDecision,
    ) -> Result<(usize, BlockSpec, ObservationReport), AutomationError> {
        let SupervisionState::AwaitingSupervisorDecision {
            block_index,
            evidence_bundle_id,
            observed_revision,
        } = &self.state
        else {
            return Err(AutomationError::ContractViolation {
                reason: "aucune décision superviseur attendue dans l'état courant".to_owned(),
            });
        };
        let (got_bundle, got_rev) = decision.evidence_coords();
        if got_bundle != evidence_bundle_id || got_rev != *observed_revision {
            return Err(AutomationError::StaleEvidence {
                reason: format!(
                    "bundle/révision périmés : attendu `{evidence_bundle_id}`@{observed_revision}, reçu `{got_bundle}`@{got_rev}"
                ),
            });
        }
        let Some(block) = self.blocks.get(*block_index).cloned() else {
            return Err(AutomationError::ContractViolation {
                reason: "bloc introuvable lors de l'application de décision".to_owned(),
            });
        };
        let obs =
            self.last_observation
                .clone()
                .ok_or_else(|| AutomationError::ContractViolation {
                    reason: "observation absente pour valider la décision".to_owned(),
                })?;
        Ok((*block_index, block, obs))
    }

    /// Réconcilie explicitement un effet externe inconnu (`REQ-AUTO-011`).
    ///
    /// # Errors
    /// Retourne [`AutomationError::UnresolvedEffect`] si l'effet reste inconnu ou en conflit.
    pub fn reconcile_unknown_effect(
        &mut self,
        action_ref: &str,
        outcome: ReconcileOutcome,
    ) -> Result<(), AutomationError> {
        if !matches!(self.state, SupervisionState::SuspendedUnknownEffect { .. }) {
            return Err(AutomationError::ContractViolation {
                reason: "aucun effet inconnu en attente de réconciliation".to_owned(),
            });
        }
        if !self.unresolved_effects.contains(action_ref) {
            return Err(AutomationError::ContractViolation {
                reason: format!("référence d'action inconnue `{action_ref}`"),
            });
        }
        match outcome {
            ReconcileOutcome::ConfirmedSuccess | ReconcileOutcome::ConfirmedFailureNoEffect => {
                if outcome == ReconcileOutcome::ConfirmedSuccess {
                    self.any_confirmed_success_in_block = true;
                } else {
                    self.any_confirmed_failure_in_block = true;
                }
                let _ = self.unresolved_effects.remove(action_ref);
                if self.unresolved_effects.is_empty() {
                    self.finish_block_reconciliation()?;
                } else {
                    self.state = SupervisionState::SuspendedUnknownEffect {
                        block_index: self.next_block_index,
                        unresolved_action_refs: self.unresolved_effects.iter().cloned().collect(),
                        reason: "d'autres effets restent à réconcilier".to_owned(),
                    };
                }
                Ok(())
            }
            ReconcileOutcome::StillRunning
            | ReconcileOutcome::Conflict
            | ReconcileOutcome::Unknown => Err(AutomationError::UnresolvedEffect {
                effect_key: action_ref.to_owned(),
            }),
        }
    }

    fn finish_block_reconciliation(&mut self) -> Result<(), AutomationError> {
        if !self.any_confirmed_success_in_block {
            self.any_confirmed_success_in_block = false;
            self.any_confirmed_failure_in_block = false;
            self.state = SupervisionState::Ready;
            return Ok(());
        }
        let Some(block) = self.blocks.get(self.next_block_index).cloned() else {
            return Err(AutomationError::ContractViolation {
                reason: "bloc introuvable après réconciliation".to_owned(),
            });
        };
        if let Some(obs) = self.last_observation.as_mut() {
            if obs.effect_state == EffectState::Unknown {
                obs.effect_state = EffectState::Known;
            }
            if self.any_confirmed_failure_in_block || obs.outcome == ObservationOutcome::Unknown {
                obs.safe_to_continue = false;
            }
        }
        match block.checkpoint_policy {
            CheckpointPolicy::LeaderReview => {
                let rev = self
                    .last_observation
                    .as_ref()
                    .map_or(1, |obs| obs.observed_revision);
                self.state = SupervisionState::AwaitingSupervisorDecision {
                    block_index: self.next_block_index,
                    evidence_bundle_id: format!("{}:{rev}", block.block_id),
                    observed_revision: rev,
                };
            }
            CheckpointPolicy::MechanicalOnly => {
                let Some(obs) = self.last_observation.clone() else {
                    return Err(AutomationError::ContractViolation {
                        reason: "observation manquante pour clôturer le bloc réconcilié".to_owned(),
                    });
                };
                if !self.any_confirmed_failure_in_block
                    && obs.outcome == ObservationOutcome::Observed
                    && obs.mandatory_assertions_passed
                    && obs.safe_to_continue
                {
                    let obs_digest = canonical_jcs_digest(&obs)?;
                    self.seal_block(&block, obs_digest, None);
                } else {
                    let code = if self.any_confirmed_failure_in_block {
                        "PARTIAL_EFFECT_FAILURE".to_owned()
                    } else if obs.outcome == ObservationOutcome::Unknown {
                        "REOBSERVATION_REQUIRED".to_owned()
                    } else {
                        "BUSINESS_POSTCONDITION_FAILED".to_owned()
                    };
                    self.state = SupervisionState::SuspendedFailure {
                        block_index: self.next_block_index,
                        code,
                        reason: obs.reason,
                    };
                }
            }
        }
        Ok(())
    }

    /// Réobserve explicitement les postconditions d'un bloc dont les effets incertains ont tous
    /// été confirmés réussis après réconciliation (`REOBSERVATION_REQUIRED`), sans ré-exécuter
    /// les actions mécaniques déjà acquises (`REQ-AUTO-011`, `R2`).
    ///
    /// # Errors
    /// Retourne [`AutomationError`] si le fence est périmé, s'il y a eu échec partiel, si l'état
    /// n'attend pas de réobservation ou si la nouvelle observation reste incertaine/invalide.
    pub fn reobserve_reconciled_block(
        &mut self,
        fence: u64,
        observation: ObservationReport,
    ) -> Result<(), AutomationError> {
        self.check_fence(fence)?;
        if self.any_confirmed_failure_in_block {
            return Err(AutomationError::ContractViolation {
                reason: "réobservation directe interdite après échec partiel d'un effet réconcilié"
                    .to_owned(),
            });
        }
        let awaiting_reobs = matches!(
            &self.state,
            SupervisionState::SuspendedFailure { code, .. } if code == "REOBSERVATION_REQUIRED"
        ) || (self.any_confirmed_success_in_block
            && matches!(
                self.state,
                SupervisionState::AwaitingSupervisorDecision { .. }
            ));
        if !awaiting_reobs {
            return Err(AutomationError::ContractViolation {
                reason: "aucune réobservation de bloc réconcilié attendue dans l'état courant"
                    .to_owned(),
            });
        }
        observation.validate()?;
        if self.last_observation.as_ref().is_some_and(|last| {
            last.step_activation_id == observation.step_activation_id
                && last.observed_revision > observation.observed_revision
        }) {
            return Err(AutomationError::StaleEvidence {
                reason: "réobservation antérieure au dernier constat du bloc".to_owned(),
            });
        }
        if observation.effect_state == EffectState::Unknown
            || observation.outcome == ObservationOutcome::Unknown
        {
            return Err(AutomationError::ContractViolation {
                reason:
                    "la réobservation après réconciliation exige une issue et des effets connus"
                        .to_owned(),
            });
        }
        if self.iterations_used >= self.budget.max_iterations {
            return Err(AutomationError::SupervisionBudgetExhausted {
                reason: "plafond max_iterations atteint".to_owned(),
            });
        }
        let Some(block) = self.blocks.get(self.next_block_index).cloned() else {
            return Err(AutomationError::ContractViolation {
                reason: "bloc introuvable lors de la réobservation".to_owned(),
            });
        };
        self.iterations_used += 1;
        self.record_block_observation(&block, observation)
    }

    /// Produit un checkpoint durable sérialisable avec empreinte RFC 8785 (`REQ-AUTO-012`).
    ///
    /// # Errors
    /// Retourne [`AutomationError::ContractViolation`] si la canonisation JCS échoue.
    pub fn to_checkpoint(&self) -> Result<SupervisionCheckpoint, AutomationError> {
        let schema_version = "unleash.supervision-checkpoint.v1".to_owned();
        let approved_gates: Vec<String> = self.approved_gates.iter().cloned().collect();
        let unresolved_effects: Vec<String> = self.unresolved_effects.iter().cloned().collect();
        let checkpoint_digest = canonical_jcs_digest(&CheckpointDigestPayload {
            schema_version: &schema_version,
            workflow_id: &self.workflow_id,
            workflow_version: self.workflow_version,
            workflow_digest: self.workflow_digest,
            data_revision_digest: self.data_revision_digest,
            blocks_digest: self.blocks_digest,
            budget: &self.budget,
            mode: self.mode,
            model_policy: self.model_policy,
            next_block_index: self.next_block_index,
            completed_blocks: &self.completed_blocks,
            total_actions_executed: self.total_actions_executed,
            iterations_used: self.iterations_used,
            supervisor_calls_used: self.supervisor_calls_used,
            escalations_used: self.escalations_used,
            cost_microusd_used: self.cost_microusd_used,
            fence: self.fence,
            state: &self.state,
            last_observation: &self.last_observation,
            approved_gates: &approved_gates,
            unresolved_effects: &unresolved_effects,
            any_confirmed_success_in_block: self.any_confirmed_success_in_block,
            any_confirmed_failure_in_block: self.any_confirmed_failure_in_block,
        })?;
        Ok(SupervisionCheckpoint {
            schema_version,
            workflow_id: self.workflow_id.clone(),
            workflow_version: self.workflow_version,
            workflow_digest: self.workflow_digest,
            data_revision_digest: self.data_revision_digest,
            blocks_digest: self.blocks_digest,
            budget: self.budget.clone(),
            mode: self.mode,
            model_policy: self.model_policy,
            next_block_index: self.next_block_index,
            completed_blocks: self.completed_blocks.clone(),
            total_actions_executed: self.total_actions_executed,
            iterations_used: self.iterations_used,
            supervisor_calls_used: self.supervisor_calls_used,
            escalations_used: self.escalations_used,
            cost_microusd_used: self.cost_microusd_used,
            fence: self.fence,
            state: self.state.clone(),
            last_observation: self.last_observation.clone(),
            approved_gates,
            unresolved_effects,
            any_confirmed_success_in_block: self.any_confirmed_success_in_block,
            any_confirmed_failure_in_block: self.any_confirmed_failure_in_block,
            checkpoint_digest,
        })
    }

    /// Restaure une session depuis un checkpoint durable sous un nouveau `fence` sans ré-exécuter
    /// les blocs déjà validés ni réinitialiser les compteurs (`REQ-AUTO-004`, `REQ-AUTO-012`).
    ///
    /// # Errors
    /// Retourne [`AutomationError::StaleEvidence`] si l'intégrité, le `fence`, le workflow, les
    /// données, les blocs ou le budget divergent, [`AutomationError::ModePolicyMismatch`] si le
    /// mode diffère de `SupervisedBlocks`, ou [`AutomationError::ContractViolation`] si les compteurs
    /// de blocs du checkpoint sont incohérents.
    pub fn resume_from_checkpoint(
        checkpoint: SupervisionCheckpoint,
        blocks: Vec<BlockSpec>,
        budget: SupervisionBudget,
        expected_workflow_digest: Sha256Digest,
        expected_data_digest: Sha256Digest,
    ) -> Result<Self, AutomationError> {
        let next_fence = validate_checkpoint_for_resume(
            &checkpoint,
            &blocks,
            &budget,
            expected_workflow_digest,
            expected_data_digest,
        )?;
        Ok(Self {
            workflow_id: checkpoint.workflow_id,
            workflow_version: checkpoint.workflow_version,
            workflow_digest: checkpoint.workflow_digest,
            data_revision_digest: checkpoint.data_revision_digest,
            blocks_digest: checkpoint.blocks_digest,
            mode: checkpoint.mode,
            model_policy: checkpoint.model_policy,
            blocks,
            budget,
            next_block_index: checkpoint.next_block_index,
            completed_blocks: checkpoint.completed_blocks,
            total_actions_executed: checkpoint.total_actions_executed,
            iterations_used: checkpoint.iterations_used,
            supervisor_calls_used: checkpoint.supervisor_calls_used,
            escalations_used: checkpoint.escalations_used,
            cost_microusd_used: checkpoint.cost_microusd_used,
            fence: next_fence,
            state: checkpoint.state,
            last_observation: checkpoint.last_observation,
            approved_gates: checkpoint.approved_gates.into_iter().collect(),
            unresolved_effects: checkpoint.unresolved_effects.into_iter().collect(),
            any_confirmed_success_in_block: checkpoint.any_confirmed_success_in_block,
            any_confirmed_failure_in_block: checkpoint.any_confirmed_failure_in_block,
        })
    }

    fn check_fence(&self, fence: u64) -> Result<(), AutomationError> {
        if fence != self.fence {
            return Err(AutomationError::StaleEvidence {
                reason: format!("fence périmé : attendu {}, reçu {fence}", self.fence),
            });
        }
        Ok(())
    }

    fn seal_block(
        &mut self,
        block: &BlockSpec,
        observation_digest: Sha256Digest,
        decision: Option<SupervisorDecision>,
    ) {
        self.completed_blocks.push(CompletedBlockRecord {
            block_id: block.block_id.clone(),
            action_count: block.action_count,
            observation_digest,
            decision,
            fence: self.fence,
        });
        self.any_confirmed_success_in_block = false;
        self.any_confirmed_failure_in_block = false;
        self.next_block_index += 1;
        if self.next_block_index >= self.blocks.len() {
            self.state = SupervisionState::Completed {
                blocks_executed: self.completed_blocks.len(),
                total_actions_executed: self.total_actions_executed,
            };
        } else {
            self.state = SupervisionState::Ready;
        }
    }
}

fn validate_checkpoint_for_resume(
    checkpoint: &SupervisionCheckpoint,
    blocks: &[BlockSpec],
    budget: &SupervisionBudget,
    expected_workflow_digest: Sha256Digest,
    expected_data_digest: Sha256Digest,
) -> Result<u64, AutomationError> {
    if !checkpoint.verify_integrity() {
        return Err(AutomationError::StaleEvidence {
            reason: "empreinte d'intégrité du checkpoint invalide".to_owned(),
        });
    }
    if checkpoint.workflow_digest != expected_workflow_digest {
        return Err(AutomationError::StaleEvidence {
            reason: "empreinte du workflow divergente : aucune substitution de version en reprise"
                .to_owned(),
        });
    }
    if checkpoint.data_revision_digest != expected_data_digest {
        return Err(AutomationError::StaleEvidence {
            reason: "empreinte de révision CSV divergente en reprise".to_owned(),
        });
    }
    let blocks_digest = canonical_jcs_digest(&blocks)?;
    if checkpoint.blocks_digest != blocks_digest {
        return Err(AutomationError::StaleEvidence {
            reason: "liste des blocs divergente par rapport au checkpoint épinglé".to_owned(),
        });
    }
    if budget != &checkpoint.budget {
        return Err(AutomationError::StaleEvidence {
            reason: "budget de supervision divergent par rapport au checkpoint épinglé".to_owned(),
        });
    }
    if checkpoint.mode != ExecutionMode::SupervisedBlocks
        || checkpoint.model_policy != ModelPolicy::AllowedBounded
    {
        return Err(AutomationError::ModePolicyMismatch {
            reason: "checkpoint incompatible avec le mode supervisé".to_owned(),
        });
    }
    if checkpoint.fence == 0 {
        return Err(AutomationError::StaleEvidence {
            reason: "fence nul invalide dans le checkpoint".to_owned(),
        });
    }
    let Some(next_fence) = checkpoint.fence.checked_add(1) else {
        return Err(AutomationError::StaleEvidence {
            reason: "plafond u64::MAX de fence atteint : reprise impossible".to_owned(),
        });
    };
    if checkpoint.next_block_index != checkpoint.completed_blocks.len()
        || checkpoint.next_block_index > blocks.len()
    {
        return Err(AutomationError::ContractViolation {
            reason: format!(
                "index de reprise incohérent ({} vs {} blocs complétés sur {})",
                checkpoint.next_block_index,
                checkpoint.completed_blocks.len(),
                blocks.len()
            ),
        });
    }
    for (idx, rec) in checkpoint.completed_blocks.iter().enumerate() {
        let Some(block) = blocks.get(idx) else {
            return Err(AutomationError::ContractViolation {
                reason: "enregistrement de bloc achevé hors bornes".to_owned(),
            });
        };
        if rec.block_id != block.block_id
            || rec.action_count != block.action_count
            || rec.fence == 0
            || rec.fence > checkpoint.fence
        {
            return Err(AutomationError::ContractViolation {
                reason: format!("historique de bloc incohérent à l'index {idx}"),
            });
        }
    }
    if matches!(checkpoint.state, SupervisionState::Completed { .. })
        && checkpoint.next_block_index != blocks.len()
    {
        return Err(AutomationError::ContractViolation {
            reason: "état Completed incohérent avec next_block_index".to_owned(),
        });
    }
    Ok(next_fence)
}

// ---------------------------------------------------------------------------
// Réparation séparée sous mandat (`REQ-AUTO-013`) & cycle de vie (`REQ-AUTO-018`)
// ---------------------------------------------------------------------------

/// Mandat explicite autorisant un job de réparation distinct (`REQ-AUTO-013`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RepairMandate {
    /// Aucun mandat (réparation interdite).
    None,
    /// Commande explicite émise par un acteur humain autorisé.
    HumanAuthorized {
        /// Acteur autorisant la réparation.
        actor_id: String,
        /// Motif partageable.
        reason: String,
    },
    /// Politique préautorisée versionnée avec plafond budgétaire strict.
    PreauthorizedBounded {
        /// Identifiant de la politique préautorisée.
        policy_id: String,
        /// Plafond monétaire maximal pour le job de réparation.
        max_cost_microusd: u64,
    },
}

/// Demande d'ouverture d'un job de réparation distinct à la suite d'une dérive (`REQ-AUTO-013`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairJobSpec {
    /// Identifiant du workflow source bloqué/dérivant.
    pub source_workflow_id: String,
    /// Version source engagée (reste immuable).
    pub source_version: u64,
    /// Empreinte exacte de la version source.
    pub source_digest: Sha256Digest,
    /// Référence d'incident ou de preuve de dérive.
    pub incident_ref: String,
    /// Identifiant du nouveau brouillon de réparation.
    pub repair_draft_id: String,
    /// Budget demandé pour le job de conception.
    pub new_cost_microusd: u64,
    /// Mandat autorisant ou refusant l'ouverture du job.
    pub mandate: RepairMandate,
}

/// Plan de brouillon de réparation autorisé sans mutation du run source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairDraftPlan {
    /// Identifiant du brouillon de réparation distinct.
    pub repair_draft_id: String,
    /// Version source épinglée (inchangée).
    pub source_version: u64,
    /// Version cible candidate du futur artefact.
    pub target_draft_version: u64,
    /// Empreinte source conservée par provenance.
    pub source_digest: Sha256Digest,
    /// Référence d'incident associée.
    pub incident_ref: String,
    /// Budget alloué au job de conception distinct.
    pub allocated_cost_microusd: u64,
}

/// Autorise un job de réparation distinct uniquement sous mandat humain ou politique préautorisée
/// bornée (`REQ-AUTO-013`). Ne modifie jamais le run engagé sur la version source.
///
/// # Errors
/// Retourne [`AutomationError::PermissionDenied`] sans mandat, ou
/// [`AutomationError::SupervisionBudgetExhausted`] si le budget demandé excède la politique.
pub fn authorize_repair_job(spec: &RepairJobSpec) -> Result<RepairDraftPlan, AutomationError> {
    if spec.repair_draft_id.trim().is_empty() || spec.incident_ref.trim().is_empty() {
        return Err(AutomationError::InputInvalid {
            message: "repair_draft_id et incident_ref obligatoires".to_owned(),
        });
    }
    match &spec.mandate {
        RepairMandate::None => Err(AutomationError::PermissionDenied {
            reason: "un incident ou une dérive n'accorde pas de mandat de réparation".to_owned(),
        }),
        RepairMandate::HumanAuthorized { actor_id, .. } => {
            if actor_id.trim().is_empty() {
                return Err(AutomationError::PermissionDenied {
                    reason: "acteur humain requis pour le mandat de réparation".to_owned(),
                });
            }
            Ok(RepairDraftPlan {
                repair_draft_id: spec.repair_draft_id.clone(),
                source_version: spec.source_version,
                target_draft_version: spec.source_version.saturating_add(1),
                source_digest: spec.source_digest,
                incident_ref: spec.incident_ref.clone(),
                allocated_cost_microusd: spec.new_cost_microusd,
            })
        }
        RepairMandate::PreauthorizedBounded {
            max_cost_microusd, ..
        } => {
            if spec.new_cost_microusd > *max_cost_microusd {
                return Err(AutomationError::SupervisionBudgetExhausted {
                    reason: format!(
                        "coût demandé {} supérieur au plafond préautorisé {}",
                        spec.new_cost_microusd, max_cost_microusd
                    ),
                });
            }
            Ok(RepairDraftPlan {
                repair_draft_id: spec.repair_draft_id.clone(),
                source_version: spec.source_version,
                target_draft_version: spec.source_version.saturating_add(1),
                source_digest: spec.source_digest,
                incident_ref: spec.incident_ref.clone(),
                allocated_cost_microusd: spec.new_cost_microusd,
            })
        }
    }
}

/// Statut d'éligibilité d'une version d'artefact dans le registre commun (`REQ-AUTO-018`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ArtifactRegistryStatus {
    /// Version publiée sélectionnable et exécutable.
    Published,
    /// Dépréciée : interdite aux nouvelles sélections, poursuivable jusqu'à quiescence si épinglée.
    Deprecated {
        /// Motif de dépréciation.
        reason: String,
    },
    /// Révoquée pour sécurité : bloque immédiatement nouvelles sélections et futures actions.
    Revoked {
        /// Motif de révocation.
        reason: String,
    },
    /// Objet requis purgé : reconstitution/reprise explicitement incomplète.
    Purged {
        /// Référence d'objet manquant ou tombstoné.
        missing_object_ref: String,
    },
}

/// Contrôle l'éligibilité exacte d'une version d'artefact sans repli silencieux vers `latest`
/// (`REQ-AUTO-018`).
///
/// # Errors
/// Retourne [`AutomationError::VersionRevokedOrDeprecated`] pour une version révoquée ou une
/// nouvelle sélection sur version dépréciée, ou [`AutomationError::BundleUnavailable`] si un
/// objet épinglé a été purgé.
pub fn check_artifact_eligibility(
    status: &ArtifactRegistryStatus,
    is_new_selection: bool,
) -> Result<(), AutomationError> {
    match status {
        ArtifactRegistryStatus::Published => Ok(()),
        ArtifactRegistryStatus::Deprecated { reason } => {
            if is_new_selection {
                Err(AutomationError::VersionRevokedOrDeprecated {
                    reason: format!("version dépréciée non sélectionnable : {reason}"),
                })
            } else {
                Ok(())
            }
        }
        ArtifactRegistryStatus::Revoked { reason } => {
            Err(AutomationError::VersionRevokedOrDeprecated {
                reason: format!("version révoquée (aucun repli latest) : {reason}"),
            })
        }
        ArtifactRegistryStatus::Purged { missing_object_ref } => {
            Err(AutomationError::BundleUnavailable {
                reason: format!(
                    "objet épinglé `{missing_object_ref}` purgé : reprise impossible sans substitution"
                ),
            })
        }
    }
}
