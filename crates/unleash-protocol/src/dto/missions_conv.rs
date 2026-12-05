// SPDX-License-Identifier: Apache-2.0
//! DTOs fermés V1 pour les objectifs, missions, agents, conversations, décisions,
//! manifestes de contexte et démarrage guidé Q-20 (33 opérations : 13 commandes, 20 requêtes).

use serde::{Deserialize, Serialize};
use unleash_domain::{
    AgentId, AgentLevel, AgentState, CompletionPolicy, DataLocality, GoalId, GoalState,
    InvocationId, InvocationState, ManifestId, MissionId, MissionState, ModelPolicy, ProjectId,
    ReceiptId, RunId, SessionId, Sha256Digest, StepId, TaskId, WaitReason,
};

use crate::dto::{DiagnosticItem, OwnerKind, ScopeKind, TypedRef};

// ---------------------------------------------------------------------------
// Commandes Goals, Missions, Agents & Conversations (1..9)
// ---------------------------------------------------------------------------

/// Charge utile fermée de la commande `CreateGoal` (F004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateGoalPayload {
    /// Titre ou mandat principal de l'objectif.
    pub title: String,
    /// Politique de clôture (`mechanical`, `human`, `owner_agent`).
    pub completion_policy: CompletionPolicy,
    /// Référence exacte de définition du goal.
    pub definition_ref: String,
    /// Nature du propriétaire (`user` par défaut si omis).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_kind: Option<OwnerKind>,
    /// Identifiant du propriétaire si différent de l'acteur authentifié.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<String>,
    /// Critères explicites de fin.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub criteria: Vec<String>,
    /// Contraintes déclarées du mandat.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constraints: Vec<String>,
    /// Priorité relative bornée (1..=10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
}

/// Charge utile fermée de la commande `ReviseGoal` (F004).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviseGoalPayload {
    /// Nouveau titre éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Nouvelle référence de définition éventuelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition_ref: Option<String>,
    /// Nouvelle politique de clôture éventuelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_policy: Option<CompletionPolicy>,
    /// Critères mis à jour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria: Option<Vec<String>>,
    /// Contraintes mises à jour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub constraints: Option<Vec<String>>,
    /// Priorité mise à jour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
    /// Motif de la révision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Charge utile fermée de la commande `RecordGoalDecision` (F004, R6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordGoalDecisionPayload {
    /// Identifiant exact du goal sujet (`subject_id`, alias `goal_id`).
    #[serde(default, alias = "goal_id", skip_serializing_if = "Option::is_none")]
    pub subject_id: Option<String>,
    /// Identifiant de décision en attente si applicable (TUI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    /// Révision exacte des critères examinés (`F004/interfaces.md`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria_revision: Option<u64>,
    /// Référence du propriétaire courant (`owner_ref`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_ref: Option<String>,
    /// Époque de propriétaire observée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_epoch: Option<u64>,
    /// Verdict typé sur les critères propres du goal (`accept`, `rework`, `escalate`, `fail`, `approved`).
    pub verdict: String,
    /// Bundle de preuves appuyant la décision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_bundle_id: Option<String>,
    /// Révision examinée du goal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed_revision: Option<u64>,
    /// Motif partageable explicite de la décision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Confirmation humaine explicite émise par l'interface.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_explicitly: Option<bool>,
}

/// Charge utile fermée de la commande `ReviseMission` (F004).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviseMissionPayload {
    /// Nouveau titre éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Mandat révisé (n'affecte jamais un run déjà engagé).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mandate: Option<String>,
    /// Politique de clôture révisée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_policy: Option<CompletionPolicy>,
    /// Agent leader désigné si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_agent_id: Option<AgentId>,
    /// Dépendances déclarées.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependencies: Option<Vec<String>>,
    /// Motif de la révision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Charge utile fermée de la commande `RecordMissionDecision` (F004, R6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordMissionDecisionPayload {
    /// Identifiant exact de la mission sujet (`subject_id`, alias `mission_id`).
    #[serde(default, alias = "mission_id", skip_serializing_if = "Option::is_none")]
    pub subject_id: Option<String>,
    /// Identifiant de décision en attente si applicable (TUI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    /// Révision exacte des critères examinés (`F004/interfaces.md`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria_revision: Option<u64>,
    /// Référence du propriétaire courant (`owner_ref`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_ref: Option<String>,
    /// Époque du propriétaire observée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_epoch: Option<u64>,
    /// Verdict typé (`accept`, `rework`, `escalate`, `fail`, `approved`).
    pub verdict: String,
    /// Bundle de preuves justifiant la décision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_bundle_id: Option<String>,
    /// Révision examinée de la mission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed_revision: Option<u64>,
    /// Motif partageable explicite de la décision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Confirmation humaine explicite émise par l'interface.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_explicitly: Option<bool>,
}

/// Politique de drainage lors d'une réaffectation d'agent (`RequestAgentReassignment`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReassignmentDrainPolicy {
    /// Attend le prochain point sûr ou checkpoint sans interrompre brutalement un travail en vol.
    SafePoint,
    /// Demande un checkpoint immédiat avant transfert.
    ImmediateCheckpoint,
    /// Termine l'étape courante avant transfert.
    AfterCurrentStep,
}

/// Charge utile fermée de la commande `RequestAgentReassignment` (F003/F004).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestAgentReassignmentPayload {
    /// Identifiant de l'agent si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<AgentId>,
    /// Mission de destination souhaitée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_mission_id: Option<MissionId>,
    /// Portée de destination souhaitée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_scope_id: Option<String>,
    /// Politique de drainage avant réaffectation effective.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_policy: Option<ReassignmentDrainPolicy>,
    /// Motif explicite de réaffectation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Nature de cible admissible pour `RequestInterruption`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum InterruptionTargetKind {
    /// Interruption d'une invocation logique.
    Invocation,
    /// Interruption d'une tentative physique.
    Attempt,
    /// Interruption d'une mission entière.
    Mission,
}

/// Charge utile fermée de la commande `RequestInterruption` (F003/F004).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestInterruptionPayload {
    /// Nature de la cible nommée (`invocation`, `attempt`, `mission`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_kind: Option<InterruptionTargetKind>,
    /// Identifiant explicite de la cible si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    /// Agent ciblé lorsque l'interruption est émise depuis la vue Agents (TUI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<AgentId>,
    /// Motif explicite d'interruption.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Charge utile fermée de la commande `RequestContextCompaction` (F003/F016).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestContextCompactionPayload {
    /// Session cible si distincte de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// Manifeste de contexte source exact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_id: Option<ManifestId>,
    /// Branche de session exacte si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<String>,
    /// Stratégie de compaction déclarée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
    /// Budget cible en jetons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_token_budget: Option<u32>,
    /// Motif de la demande.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Audience d'un message humain dans une conversation (`conversation_messages.audience`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum MessageAudience {
    /// Message adressé directement à un agent ou participant.
    Direct,
    /// Message dans le fil de mission.
    Mission,
    /// Message avec trace atomique visible au niveau N+2.
    N2Visible,
    /// Message au niveau projet.
    Project,
}

/// Charge utile fermée de la commande `SendHumanMessage` (F004/F016).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendHumanMessagePayload {
    /// Explicit bounded assistant response requested from the daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_request: Option<crate::ConversationAssistantRequest>,
    /// Identifiant de conversation si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// Mission liée si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<MissionId>,
    /// Agent destinataire si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_agent_id: Option<AgentId>,
    /// Audience du message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<MessageAudience>,
    /// Contenu textuel du message (un texte de message ne vaut jamais `ReviseMission`).
    pub body: String,
    /// Références de citations autorisées.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub citations: Vec<String>,
    /// Pièces jointes typées autorisées.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<TypedRef>,
}

// ---------------------------------------------------------------------------
// Commandes Démarrage guidé Q-20 (10..13)
// ---------------------------------------------------------------------------

/// Charge utile fermée de la commande `CreateGuidedSetupDraft` (F004/F005/F007/F019).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateGuidedSetupDraftPayload {
    /// Identifiant logique du template Q-20 (ex. `template.reconcile-csv`).
    pub template_id: String,
    /// Version exacte du template si connue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_version_id: Option<String>,
    /// Empreinte SHA-256 du template si épinglée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_digest: Option<Sha256Digest>,
    /// Nom lisible du brouillon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Objectif visé par l'utilisateur.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Critères de fin déclarés.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completion_criteria: Vec<String>,
    /// Sources sélectionnées (fichiers, connecteurs ou dépôts).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    /// Paramètres typés du template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<serde_json::Map<String, serde_json::Value>>,
    /// Mode choisi (`forbidden`, `replay_forbidden`, `supervised`, `allowed_bounded`, `dev_workflow`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Politique modèle explicite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_policy: Option<ModelPolicy>,
    /// Profil fournisseur référencé uniquement si le mode nécessite un modèle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_profile_ref: Option<String>,
    /// Budget maximal en micro-dollars si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_micros: Option<u64>,
    /// Références de politiques ou permissions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub policy_refs: Vec<String>,
}

/// Charge utile fermée de la commande `SaveGuidedSetupDraft` (F004).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveGuidedSetupDraftPayload {
    /// Nom mis à jour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Objectif mis à jour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Critères de fin mis à jour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_criteria: Option<Vec<String>>,
    /// Sources sélectionnées mises à jour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<String>>,
    /// Paramètres mis à jour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<serde_json::Map<String, serde_json::Value>>,
    /// Mode mis à jour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Politique modèle mise à jour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_policy: Option<ModelPolicy>,
    /// Profil fournisseur mis à jour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_profile_ref: Option<String>,
    /// Budget mis à jour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_micros: Option<u64>,
    /// Références de politiques mises à jour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_refs: Option<Vec<String>>,
}

/// Charge utile fermée de la commande `ValidateGuidedSetup` (F004).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateGuidedSetupPayload {
    /// Identifiant du brouillon si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    /// Identifiant du template attendu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,
    /// Version exacte du template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_version_id: Option<String>,
    /// Empreinte du catalogue utilisé pour la validation déterministe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalogue_digest: Option<Sha256Digest>,
}

/// Charge utile fermée de la commande `ApplyGuidedSetup` (F004, R6).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyGuidedSetupPayload {
    /// Identifiant du brouillon si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    /// Identifiant du template attendu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,
    /// Révision exacte du brouillon validé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_revision: Option<u64>,
    /// Empreinte de contenu du brouillon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<Sha256Digest>,
    /// Identifiant de validation applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_id: Option<String>,
    /// Empreinte exacte de l'aperçu vérifié par l'opérateur.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_digest: Option<Sha256Digest>,
    /// Politique modèle observée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_policy: Option<String>,
    /// Référence de mandat autorisant l'application (jamais de `StartRun` implicite).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mandate_ref: Option<String>,
}

// ---------------------------------------------------------------------------
// Requêtes Contexte & Invocations (14..17)
// ---------------------------------------------------------------------------

/// Requête fermée `CompareContexts` (F003).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompareContextsQuery {
    /// Premier manifeste immuable comparé.
    pub left_manifest_id: ManifestId,
    /// Second manifeste immuable comparé.
    pub right_manifest_id: ManifestId,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Changement structuré entre deux manifestes de contexte.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextDiffEntry {
    /// Section ou entrée de contexte comparée.
    pub section: String,
    /// Nature de la différence (`added`, `removed`, `modified`, `unchanged`).
    pub change_kind: String,
    /// Empreinte à gauche si présente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_digest: Option<Sha256Digest>,
    /// Empreinte à droite si présente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right_digest: Option<Sha256Digest>,
    /// Résumé descriptif.
    pub summary: String,
}

/// Réponse fermée `CompareContexts` (F003).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompareContextsResponse {
    /// Premier manifeste comparé.
    pub left_manifest_id: ManifestId,
    /// Second manifeste comparé.
    pub right_manifest_id: ManifestId,
    /// Changements paginés.
    pub entries: Vec<ContextDiffEntry>,
    /// Sections absentes ou purgées empêchant une comparaison complète.
    pub missing_sections: Vec<String>,
    /// Indique si la liste est tronquée.
    pub truncated: bool,
    /// Curseur de page suivante si tronqué.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Requête fermée `GetContextManifest` (F003).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetContextManifestQuery {
    /// Identifiant exact du manifeste de contexte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_id: Option<ManifestId>,
    /// Session pour lire le manifeste de tête.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// Invocation associée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_id: Option<InvocationId>,
}

/// Réponse fermée `GetContextManifest` (F003).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextManifestProjection {
    /// Identifiant unique du manifeste.
    pub manifest_id: String,
    /// Session durable propriétaire.
    pub session_id: String,
    /// Manifeste parent éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_manifest_id: Option<String>,
    /// Révision de base de la session.
    pub base_session_revision: u64,
    /// Empreinte SHA-256 du contenu stocké.
    pub content_hash: Sha256Digest,
    /// Version de schéma du manifeste.
    pub schema_version: u32,
    /// Disponibilité du contenu (`available`, `purged`, `unavailable`).
    pub availability: String,
    /// Statut de transmission au fournisseur (`not_transmitted`, `transmitted`, `blocked`).
    pub transmission_state: String,
    /// Résumé de la sélection de contexte.
    pub selection: String,
    /// Références de déclassification citées dans ce manifeste.
    pub declassification_refs: Vec<String>,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
}

/// Requête fermée `GetInvocationManifest` (F003).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetInvocationManifestQuery {
    /// Identifiant de l'invocation cible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_id: Option<InvocationId>,
    /// Identifiant d'appel modèle spécifique.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_call_id: Option<String>,
    /// Identifiant exact de manifeste d'appel modèle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_id: Option<ManifestId>,
}

/// Réponse fermée `GetInvocationManifest` (F003).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvocationManifestProjection {
    /// Identifiant du manifeste d'appel modèle.
    pub manifest_id: String,
    /// Identifiant de l'appel modèle logique.
    pub model_call_id: String,
    /// Identifiant de l'invocation propriétaire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_id: Option<String>,
    /// Nature (`request` ou `result`).
    pub manifest_kind: String,
    /// Numéro d'ordre (>= 1).
    pub ordinal: u32,
    /// Manifeste de contexte lié.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_manifest_id: Option<String>,
    /// Fournisseur résolu.
    pub provider_id: String,
    /// Modèle résolu.
    pub resolved_model_id: String,
    /// Empreinte des capacités déclarées/vérifiées.
    pub capabilities_hash: String,
    /// Empreinte de la politique modèle autorisée.
    pub allowed_model_policy_hash: String,
    /// Empreinte de la requête normalisée.
    pub request_payload_hash: String,
    /// Empreinte des métriques d'usage si présentes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_object_hash: Option<String>,
    /// Empreinte de la réponse si présente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_object_hash: Option<String>,
    /// Empreinte de l'objet manifeste complet.
    pub content_object_hash: String,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
}

/// Requête fermée `ListInvocations` (F003).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListInvocationsQuery {
    /// Filtre par agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<AgentId>,
    /// Filtre par mission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<MissionId>,
    /// Filtre par run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// Filtre par état d'invocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<InvocationState>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Résumé paginé d'une invocation (`ListInvocationsResponse`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvocationListItem {
    /// Identifiant de l'invocation.
    pub invocation_id: InvocationId,
    /// Identifiant de l'agent.
    pub agent_id: AgentId,
    /// Identifiant de la session durable.
    pub session_id: SessionId,
    /// Tâche associée si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<TaskId>,
    /// Run associé si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// Étape associée si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<StepId>,
    /// Numéro de la dernière tentative.
    pub attempt: u32,
    /// État courant de l'invocation.
    pub state: InvocationState,
    /// Motif d'attente durable si en attente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_reason: Option<WaitReason>,
    /// Révision courante.
    pub revision: u64,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
}

/// Réponse fermée `ListInvocations` (F003).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListInvocationsResponse {
    /// Liste des invocations visibles.
    pub items: Vec<InvocationListItem>,
    /// Curseur de page suivante si tronqué.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

// ---------------------------------------------------------------------------
// Requêtes Goals, Missions, Agents, Alertes, Décisions & Conversations (18..29)
// ---------------------------------------------------------------------------

/// Requête fermée `GetGoal` (F004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetGoalQuery {
    /// Identifiant du goal demandé.
    pub goal_id: GoalId,
}

/// Projection d'un goal (`goals`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalProjection {
    /// Identifiant unique du goal.
    pub goal_id: GoalId,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Titre lisible.
    pub title: String,
    /// Nature du propriétaire (`user` ou `agent`).
    pub owner_kind: OwnerKind,
    /// Référence du propriétaire.
    pub owner_ref: String,
    /// Époque de propriété.
    pub owner_epoch: u64,
    /// Politique de clôture.
    pub completion_policy: CompletionPolicy,
    /// État courant du goal.
    pub state: GoalState,
    /// Référence de définition.
    pub definition_ref: String,
    /// Révision courante.
    pub revision: u64,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
}

/// Requête fermée `ListGoals` (F004).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListGoalsQuery {
    /// Filtre d'état optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<GoalState>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Réponse fermée `ListGoals` (F004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListGoalsResponse {
    /// Liste des goals visibles.
    pub items: Vec<GoalProjection>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Requête fermée `GetMission` (F004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetMissionQuery {
    /// Identifiant de la mission demandée.
    pub mission_id: MissionId,
}

/// Projection d'une mission (`missions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissionProjection {
    /// Identifiant unique de la mission.
    pub mission_id: MissionId,
    /// Goal parent éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<GoalId>,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Titre ou résumé de mission.
    pub title: String,
    /// Nature du propriétaire.
    pub owner_kind: OwnerKind,
    /// Référence du propriétaire.
    pub owner_ref: String,
    /// Époque de propriété.
    pub owner_epoch: u64,
    /// Politique de clôture.
    pub completion_policy: CompletionPolicy,
    /// Agent leader éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_agent_id: Option<AgentId>,
    /// Worktree associé éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,
    /// État courant de la mission.
    pub state: MissionState,
    /// Révision courante.
    pub revision: u64,
}

/// Requête fermée `ListMissions` (F004).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListMissionsQuery {
    /// Filtre par goal parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<GoalId>,
    /// Filtre par état.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<MissionState>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Réponse fermée `ListMissions` (F004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListMissionsResponse {
    /// Liste des missions visibles.
    pub items: Vec<MissionProjection>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Requête fermée `ListAgents` (F004).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListAgentsQuery {
    /// Filtre par état d'agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<AgentState>,
    /// Filtre par niveau hiérarchique (`N`, `N+1`, `N+2`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<AgentLevel>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Résumé d'un agent logique (`agents`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSummaryItem {
    /// Identité publique de l’unique rôle exact attesté, absente si indéterminée.
    pub role_version_id: Option<uuid::Uuid>,

    /// Gouvernance propre de l’agent et révision CAS du sujet.
    pub governance: crate::agent_governance::AgentGovernanceProjection,
    /// Restriction globale éventuelle, distincte de la portée de projet.
    pub global_governance: Option<crate::agent_governance::AgentGovernanceProjection>,

    /// Identifiant de l'agent.
    pub agent_id: AgentId,
    /// Niveau hiérarchique (`N`, `N+1`, `N+2`).
    pub level: AgentLevel,
    /// Parent organisationnel éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization_parent_id: Option<AgentId>,
    /// Projet associé éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    /// État courant.
    pub state: AgentState,
    /// Révision courante.
    pub revision: u64,
}

/// Réponse fermée `ListAgents` (F004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListAgentsResponse {
    /// Liste des agents visibles.
    pub items: Vec<AgentSummaryItem>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Requête fermée `ListAlerts` (F004).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListAlertsQuery {
    /// Filtre d'état (`active`, `acknowledged`, `resolved`, `superseded`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Filtre de sévérité (`info`, `warning`, `error`, `blocking`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<String>,
    /// Restreindre aux alertes bloquantes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking_only: Option<bool>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Projection d'une alerte (`alerts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlertProjection {
    /// Identifiant unique de l'alerte.
    pub alert_id: String,
    /// Catégorie technique ou métier.
    pub kind: String,
    /// Sévérité (`info`, `warning`, `error`, `blocking`).
    pub severity: String,
    /// État (`active`, `acknowledged`, `resolved`, `superseded`).
    pub state: String,
    /// Indique si l'alerte bloque la progression.
    pub blocking: bool,
    /// Projet associé éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    /// Type du sujet concerné.
    pub subject_kind: String,
    /// Identifiant du sujet concerné.
    pub subject_id: String,
    /// Titre lisible.
    pub title: String,
    /// Message / résumé lisible.
    pub message: String,
    /// Code de motif éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    /// Preuve liée éventuelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ref: Option<String>,
    /// Opérations proposées à l'opérateur.
    pub allowed_operations: Vec<String>,
    /// Révision courante.
    pub revision: u64,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
    /// Horodatage UTC de mise à jour (millisecondes).
    pub updated_at_ms: i64,
    /// Horodatage UTC de résolution (millisecondes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at_ms: Option<i64>,
}

/// Réponse fermée `ListAlerts` (F004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListAlertsResponse {
    /// Liste des alertes visibles.
    pub items: Vec<AlertProjection>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Requête fermée `GetDecision` (F004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetDecisionQuery {
    /// Identifiant de la décision demandée.
    pub decision_id: String,
}

/// Projection d'une décision durable (`domain_decisions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionProjection {
    /// Identifiant unique de la décision.
    pub decision_id: String,
    /// Nature (`goal_decision`, `mission_decision`, `accept_step`, `request_correction`, `declassification`).
    pub decision_kind: String,
    /// Projet associé éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    /// Catégorie du sujet.
    pub subject_kind: String,
    /// Identifiant du sujet.
    pub subject_id: String,
    /// Titre ou résumé court.
    pub title: String,
    /// Verdict enregistré.
    pub verdict: String,
    /// Statut de la décision.
    pub status: String,
    /// Époque de propriétaire éventuelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_epoch: Option<u64>,
    /// Révision examinée du sujet.
    pub reviewed_revision: u64,
    /// Bundle de preuves éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_bundle_id: Option<String>,
    /// Motif enregistré.
    pub reason: String,
    /// Principal ayant pris la décision.
    pub decided_by_principal_id: String,
    /// Reçu de commande immuable.
    pub command_receipt_id: ReceiptId,
    /// Révision courante.
    pub revision: u64,
    /// Horodatage UTC d'enregistrement (millisecondes).
    pub created_at_ms: i64,
}

/// Requête fermée `ListDecisions` (F004).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListDecisionsQuery {
    /// Filtre par nature de décision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_kind: Option<String>,
    /// Filtre par catégorie de sujet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_kind: Option<String>,
    /// Filtre par identifiant de sujet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_id: Option<String>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Réponse fermée `ListDecisions` (F004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListDecisionsResponse {
    /// Liste des décisions visibles.
    pub items: Vec<DecisionProjection>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Projection d'un message de conversation (`conversation_messages`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationMessageProjection {
    /// Identifiant unique du message.
    pub message_id: String,
    /// Conversation parente.
    pub conversation_id: String,
    /// Auteur / principal émetteur.
    pub author: String,
    /// Agent destinataire éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_agent_id: Option<AgentId>,
    /// Audience du message.
    pub audience: MessageAudience,
    /// Corps textuel du message.
    pub body: String,
    /// Références ou pièces jointes autorisées.
    pub attachments: Vec<TypedRef>,
    /// Visibilité N+2 explicite.
    pub visible_to_n2: bool,
    /// Indique si le message attend encore un traitement agent.
    pub needs_processing: bool,
    /// Invocation planifiée éventuelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_invocation_id: Option<InvocationId>,
    /// Reçu de commande éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_receipt_id: Option<ReceiptId>,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
}

/// Requête fermée `GetConversation` (F004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetConversationQuery {
    /// Identifiant de la conversation.
    pub conversation_id: String,
    /// Taille de page optionnelle pour les messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel pour les messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Résumé d'une conversation (`conversations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationSummaryItem {
    /// Bounded preview of the latest local message.
    #[serde(default)]
    pub last_message_preview: String,
    /// Identifiant unique de la conversation.
    pub conversation_id: String,
    /// Projet associé éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    /// Mission associée éventuelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<MissionId>,
    /// Nature du sujet (`project`, `mission`, `agent`, `goal`, `global`).
    pub subject_kind: String,
    /// Identifiant du sujet.
    pub subject_id: String,
    /// Titre du fil.
    pub title: String,
    /// Liste des participants.
    pub participants: Vec<String>,
    /// État (`open` ou `archived`).
    pub state: String,
    /// Révision courante.
    pub revision: u64,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
    /// Horodatage UTC de dernière mise à jour (millisecondes).
    pub updated_at_ms: i64,
}

/// Réponse fermée `GetConversation` (F004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationDetailResponse {
    /// Assistant turns whose human message or response appears in this page.
    #[serde(default)]
    pub assistant_turns: Vec<crate::ConversationAssistantTurn>,
    /// Métadonnées de la conversation.
    pub conversation: ConversationSummaryItem,
    /// Messages paginés du fil.
    pub messages: Vec<ConversationMessageProjection>,
    /// Curseur de page suivante des messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Requête fermée `ListConversations` (F004).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListConversationsQuery {
    /// Filtre mission optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<MissionId>,
    /// Filtre état optionnel (`open`, `archived`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Réponse fermée `ListConversations` (F004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListConversationsResponse {
    /// Liste des conversations visibles.
    pub items: Vec<ConversationSummaryItem>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Requête fermée `SearchConversations` (F004).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchConversationsQuery {
    /// Terme de recherche textuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Filtre mission optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<MissionId>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Réponse fermée `SearchConversations` (F004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchConversationsResponse {
    /// Conversations ou messages correspondants.
    pub items: Vec<ConversationSummaryItem>,
    /// Extraits de messages correspondants.
    pub matching_messages: Vec<ConversationMessageProjection>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Requête fermée `GetMessage` (F004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetMessageQuery {
    /// Identifiant exact du message demandé.
    pub message_id: String,
    /// Conversation parente optionnelle pour vérification de portée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
}

// ---------------------------------------------------------------------------
// Requêtes Démarrage guidé Q-20 (30..33)
// ---------------------------------------------------------------------------

/// Requête fermée `ListGuidedTemplates` (F004, Q-20).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListGuidedTemplatesQuery {
    /// Filtre de portée (`global` ou `project`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<ScopeKind>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Projection d'un template de démarrage guidé Q-20.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidedTemplateProjection {
    /// Identifiant canonique du template (ex. `template.reconcile-csv`).
    pub template_id: String,
    /// Numéro de version exact.
    pub version: u32,
    /// Empreinte cryptographique du template.
    pub digest: Sha256Digest,
    /// Libellé lisible.
    pub label: String,
    /// Description du résultat visé.
    pub description: String,
    /// Mode par défaut (`forbidden`, `supervised`, `dev_workflow`).
    pub mode: String,
    /// Statut de disponibilité (`ready`, `needs_prerequisites`).
    pub status: String,
    /// Portée du template (`global` en lecture seule ou `project`).
    pub scope_kind: ScopeKind,
    /// Prérequis déclarés (ex. dépôt enregistré, fournisseur actif, runtime navigateur).
    pub prerequisites: Vec<String>,
    /// Sources requises.
    pub required_sources: Vec<String>,
    /// Référence de workflow ou d'automatisation sous-jacente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_ref: Option<TypedRef>,
    /// Indique s'il s'agit du template recommandé déterministement sur profil vierge.
    pub recommended: bool,
}

/// Réponse fermée `ListGuidedTemplates` (F004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListGuidedTemplatesResponse {
    /// Templates autorisés dans la portée.
    pub items: Vec<GuidedTemplateProjection>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Requête fermée `GetGuidedSetupDraft` (F004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetGuidedSetupDraftQuery {
    /// Identifiant du brouillon de setup guidé.
    pub draft_id: String,
    /// Révision exacte optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
}

/// Projection détaillée d'un brouillon de setup guidé (`guided_setup_drafts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidedSetupDraftProjection {
    /// Identifiant unique du brouillon.
    pub draft_id: String,
    /// Nom du brouillon.
    pub name: String,
    /// Projet associé éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    /// Version exacte du template source.
    pub template_version_id: String,
    /// Empreinte du contenu enregistré.
    pub content_hash: Sha256Digest,
    /// État (`draft` ou `applied`).
    pub state: String,
    /// Révision courante.
    pub revision: u64,
    /// Reçu de dernière validation si présent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_receipt_id: Option<ReceiptId>,
    /// Empreinte du dernier aperçu calculé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_hash: Option<Sha256Digest>,
    /// Reçu d'application si déjà appliqué.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_receipt_id: Option<ReceiptId>,
    /// Acteur créateur.
    pub created_by_actor: String,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
    /// Horodatage UTC de dernière sauvegarde (millisecondes).
    pub saved_at_ms: i64,
    /// Intitulé métier de l'objectif persisté dans le document CAS (`S-01`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Critères explicites de fin persistés dans le document CAS (`S-01`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_criteria: Option<Vec<String>>,
    /// Sources sélectionnées persistées dans le document CAS (`S-01`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<String>>,
    /// Paramètres structurés du gabarit persistés dans le document CAS (`S-01`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<serde_json::Value>,
    /// Politique modèle persistée (`forbidden` ou `allowed_bounded`, `S-01`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_policy: Option<String>,
    /// Référence optionnelle de profil fournisseur (`S-01`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_profile_ref: Option<String>,
    /// Plafond budgétaire optionnel en micro-unités (`S-01`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_micros: Option<u64>,
    /// Références de politiques et permissions retenues (`S-01`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_refs: Option<Vec<String>>,
}

/// Requête fermée `GetGuidedSetupValidation` (F004).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetGuidedSetupValidationQuery {
    /// Identifiant exact de validation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_id: Option<String>,
    /// Identifiant du brouillon ciblé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    /// Révision exacte du brouillon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_revision: Option<u64>,
}

/// Statut de validation d'un setup guidé (`guided_setup_validations.status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum GuidedSetupValidationStatus {
    /// Brouillon valide et prêt pour aperçu / application.
    Valid,
    /// Brouillon invalide (erreurs bloquantes).
    Invalid,
    /// Brouillon structurellement cohérent mais prérequis manquants à satisfaire avant exécution.
    NeedsPrerequisites,
}

/// Projection d'un rapport de validation de setup guidé (`guided_setup_validations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidedSetupValidationProjection {
    /// Identifiant unique de validation.
    pub validation_id: String,
    /// Brouillon validé.
    pub draft_id: String,
    /// Révision exacte du brouillon validé.
    pub draft_revision: u64,
    /// Empreinte du contenu validé.
    pub content_hash: Sha256Digest,
    /// Version du template validée.
    pub template_version_id: String,
    /// Empreinte du catalogue utilisé.
    pub catalogue_digest: Sha256Digest,
    /// Verdict de validation.
    pub status: GuidedSetupValidationStatus,
    /// Diagnostics déterministes détaillés.
    pub diagnostics: Vec<DiagnosticItem>,
    /// Prérequis manquants à réobserver avant démarrage.
    pub missing_prerequisites: Vec<String>,
    /// Empreinte déterministe de l'aperçu correspondant.
    pub preview_digest: Sha256Digest,
    /// Reçu de commande associé.
    pub command_receipt_id: ReceiptId,
    /// Horodatage UTC de validation (millisecondes).
    pub validated_at_ms: i64,
}

/// Requête fermée `GetSetupPreview` (F004).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetSetupPreviewQuery {
    /// Identifiant du brouillon ciblé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    /// Identifiant du template ciblé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,
    /// Révision exacte du brouillon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_revision: Option<u64>,
}

/// Projection déterministe de l'aperçu `GetSetupPreview` avant `ApplyGuidedSetup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupPreviewProjection {
    /// Brouillon prévisualisé.
    pub draft_id: String,
    /// Template prévisualisé.
    pub template_id: String,
    /// Empreinte déterministe de l'aperçu recalculée avant `ApplyGuidedSetup`.
    pub preview_digest: Sha256Digest,
    /// Mode source (`replay`, `supervised`, `dev_workflow`).
    pub source_mode: String,
    /// Étapes prévues dans le plan local.
    pub steps: Vec<String>,
    /// Référence du propriétaire prévu.
    pub owner_ref: String,
    /// Indique si des agents logiques seront créés ou réutilisés.
    pub agents_required: bool,
    /// Sources effectivement sélectionnées.
    pub selected_sources: Vec<String>,
    /// Localité des données applicable si un modèle est prévu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locality: Option<DataLocality>,
    /// Budget maximal estimé en micro-dollars si connu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_budget_micros: Option<u64>,
    /// Effets externes possibles (aucun exécuté par Apply).
    pub potential_effects: Vec<String>,
    /// Autorisations déjà couvertes par la politique active.
    pub covered_permissions: Vec<String>,
    /// Autorisations ou préconditions encore manquantes.
    pub missing_permissions: Vec<String>,
    /// Références d'entrée utilisées pour calculer cet aperçu.
    pub input_refs: Vec<TypedRef>,
    /// Éléments dont le prix, l'accès ou la capacité reste inconnu ou périmé.
    pub unknown_or_stale_items: Vec<String>,
}
