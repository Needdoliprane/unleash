// SPDX-License-Identifier: Apache-2.0
//! Persistance F004 des conversations, messages humains, goals, missions et agents.
//!
//! Couvre les 14 opérations du contrat F004 : `SendHumanMessage`, `ReviseGoal`, `ReviseMission`,
//! `RequestAgentReassignment`, `RequestInterruption`, `GetConversation`, `ListConversations`,
//! `SearchConversations`, `GetMessage`, `GetGoal`, `ListGoals`, `GetMission`, `ListMissions`
//! et `ListAgents`.

use std::collections::{BTreeSet, HashSet};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{
    ActionId, ActorId, AgentId, AuthorityGeneration, CommandId, GoalId, InvocationId, MissionId,
    ProjectId, ReceiptId, RequestId, Revision, Sequence, Sha256Digest, TimestampMs, WorktreeId,
};
use unleash_protocol::{
    CommandReceipt, EventCursor, ReasonCode, ReceiptState, Sensitivity, canonical_sha256,
};
use uuid::Uuid;

use crate::commands::{ensure_command_write_mode, read_daemon_state_tx};
use crate::config::{StoreConfig, WriteCriticality};
use crate::objects::{
    PrepareObjectRequest, PreparedObjectHandle, PublishObjectReferenceRequest,
    tx_publish_object_reference, verify_object_file_before_publish,
};
use crate::{SnapshotProjection, StoreError, UnleashStore};

const DEFAULT_PAGE_LIMIT: u32 = 50;
const MAX_PAGE_LIMIT: u32 = 200;

/// Métadonnées internes partagées pour la journalisation atomique de commandes.
pub(crate) struct TxCommandMeta<'a> {
    pub(crate) actor_id: &'a ActorId,
    pub(crate) command_id: CommandId,
    pub(crate) request_id: RequestId,
    pub(crate) authority_generation: AuthorityGeneration,
    pub(crate) command_type: &'a str,
    pub(crate) aggregate_type: &'a str,
    pub(crate) aggregate_id: Uuid,
    pub(crate) project_id: Option<ProjectId>,
    pub(crate) new_revision: Revision,
    pub(crate) event_type: &'a str,
    pub(crate) event_payload: Value,
    pub(crate) sensitivity: Sensitivity,
    pub(crate) receipt_state: ReceiptState,
    pub(crate) result_ref: Option<String>,
}

/// Résultat d'une écriture atomique événement + reçu de commande.
pub(crate) struct CommittedEventReceipt {
    pub(crate) receipt: CommandReceipt,
    pub(crate) event_id: Uuid,
}

/// Nature du sujet rattaché à une conversation (`conversations.subject_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationSubjectKind {
    /// Conversation au niveau d'un projet.
    Project,
    /// Conversation centrée sur une mission.
    Mission,
    /// Conversation dédiée à un agent.
    Agent,
    /// Conversation centrée sur un goal.
    Goal,
    /// Conversation globale hors projet.
    Global,
}

impl ConversationSubjectKind {
    /// Représentation SQL canonique.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Mission => "mission",
            Self::Agent => "agent",
            Self::Goal => "goal",
            Self::Global => "global",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "project" => Ok(Self::Project),
            "mission" => Ok(Self::Mission),
            "agent" => Ok(Self::Agent),
            "goal" => Ok(Self::Goal),
            "global" => Ok(Self::Global),
            other => Err(StoreError::InvariantViolation(format!(
                "subject_kind de conversation inconnu : '{other}'"
            ))),
        }
    }
}

/// Audience d'un message humain (`conversation_messages.audience`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageAudience {
    /// Message direct vers un destinataire.
    Direct,
    /// Message partagé sur la mission.
    Mission,
    /// Message explicitement visible au niveau `N+2`.
    N2Visible,
    /// Message au niveau du projet.
    Project,
}

impl MessageAudience {
    /// Représentation SQL canonique.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Mission => "mission",
            Self::N2Visible => "n2_visible",
            Self::Project => "project",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "direct" => Ok(Self::Direct),
            "mission" => Ok(Self::Mission),
            "n2_visible" => Ok(Self::N2Visible),
            "project" => Ok(Self::Project),
            other => Err(StoreError::InvariantViolation(format!(
                "audience de message inconnue : '{other}'"
            ))),
        }
    }
}

/// Pièce jointe référencée dans un message humain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageAttachment {
    /// Nature de la référence (`artifact`, `evidence`, `snapshot`, `file`).
    pub kind: String,
    /// Identifiant ou empreinte référencée.
    pub target_ref: String,
    /// Libellé affichable.
    pub label: String,
    /// Version exacte fournie avec la référence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Empreinte exacte fournie avec la référence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<Sha256Digest>,
}

/// Politique de clôture d'un goal ou d'une mission (`goals`/`missions.completion_policy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionPolicy {
    /// Clôture purement mécanique par critères observables.
    Mechanical,
    /// Clôture décidée par un principal humain autorisé.
    Human,
    /// Clôture décidée par l'agent propriétaire courant.
    OwnerAgent,
}

impl CompletionPolicy {
    /// Représentation SQL canonique.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mechanical => "mechanical",
            Self::Human => "human",
            Self::OwnerAgent => "owner_agent",
        }
    }

    pub(crate) fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "mechanical" => Ok(Self::Mechanical),
            "human" => Ok(Self::Human),
            "owner_agent" => Ok(Self::OwnerAgent),
            other => Err(StoreError::InvariantViolation(format!(
                "completion_policy inconnue : '{other}'"
            ))),
        }
    }
}

/// État modifiable d'un goal via `ReviseGoal` (exclut `achieved`, réservé à `RecordGoalDecision`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatePatch {
    /// Brouillon initial.
    Draft,
    /// Actif.
    Active,
    /// Bloqué en attente d'une décision ou d'un prérequis.
    Blocked,
    /// Annulé.
    Cancelled,
}

impl GoalStatePatch {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Active => "active",
            Self::Blocked => "blocked",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Politique de drainage lors d'une demande de réaffectation d'agent (`RequestAgentReassignment`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReassignmentDrainPolicy {
    /// Attend un point sûr avant bascule effective.
    SafePoint,
    /// Demande un checkpoint explicite sur les travaux en vol.
    CheckpointThenReassign,
}

/// Cible typée d'une commande `RequestInterruption`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "id",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum InterruptionTarget {
    /// Interruption d'une invocation donnée.
    Invocation(InvocationId),
    /// Interruption d'une mission donnée.
    Mission(MissionId),
}

/// Requête de commande `SendHumanMessage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendHumanMessageRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Conversation existante à réutiliser ou nouvelle identité à créer.
    pub conversation_id: Option<Uuid>,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// Mission associée éventuelle.
    pub mission_id: Option<MissionId>,
    /// Nature du sujet de la conversation.
    pub subject_kind: ConversationSubjectKind,
    /// Identifiant du sujet de la conversation.
    pub subject_id: String,
    /// Titre facultatif à la création de la conversation.
    pub title: Option<String>,
    /// Principal actif émetteur du message.
    pub sender_principal_id: String,
    /// Agent destinataire éventuel.
    pub recipient_agent_id: Option<AgentId>,
    /// Audience du message.
    pub audience: MessageAudience,
    /// Corps textuel immuable du message.
    pub body_text: String,
    /// Pièces jointes référencées.
    pub attachments: Vec<MessageAttachment>,
    /// Visibilité demandée au niveau `N+2` (forcée à `true` pour `N+1` ou `n2_visible`).
    pub visible_to_n2: bool,
    /// Indique si le message appelle un traitement ultérieur (forcé à `false` sous `forbidden`).
    pub needs_processing: bool,
    /// Invocation éventuellement déjà programmée.
    pub scheduled_invocation_id: Option<InvocationId>,
}

/// Résultat durable de `SendHumanMessage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendHumanMessageResult {
    /// Reçu de commande canonique.
    pub receipt: CommandReceipt,
    /// Conversation créée ou mise à jour.
    pub conversation: ConversationRecord,
    /// Message immuable persisté.
    pub message: ConversationMessageRecord,
    /// Vrai si ce résultat provient d'un rejeu idempotent.
    pub replayed: bool,
    /// Curseurs d'événements annexes atomiquement engagés (ex: `DecisionStalled`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_event_cursors: Vec<EventCursor>,
}

/// Instantané hiérarchique transmis à `unleash-harness` pour valider `ReparentAgent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReparentCheckSnapshot {
    /// Agent ciblé (avec projet cible résolu).
    pub agent: crate::decisions::HierarchyAgentSnapshot,
    /// Nouveau parent organisationnel demandé.
    pub new_parent_id: AgentId,
    /// Chaîne des ancêtres ordonnée de bas en haut à partir de `new_parent_id`.
    pub ancestor_chain: Vec<crate::decisions::HierarchyAgentSnapshot>,
    /// Profondeur maximale des descendants actuels de l'agent (`0` s'il n'a aucun enfant).
    pub descendant_max_depth: usize,
    /// Niveaux hiérarchiques des enfants directs de l'agent.
    pub child_levels: Vec<String>,
}

/// Requête de commande `ReviseGoal`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviseGoalRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Goal ciblé.
    pub goal_id: GoalId,
    /// Révision attendue pour contrôle optimiste.
    pub expected_revision: Revision,
    /// Nouvelle référence de définition éventuelle.
    pub definition_ref: Option<String>,
    /// Nouvelle politique de clôture éventuelle.
    pub completion_policy: Option<CompletionPolicy>,
    /// Nouvel état autorisé éventuel (jamais `achieved`).
    pub state: Option<GoalStatePatch>,
    /// Justification partageable de la révision.
    pub reason: String,
}

/// Résultat durable de `ReviseGoal`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviseGoalResult {
    /// Reçu de commande canonique.
    pub receipt: CommandReceipt,
    /// Projection du goal après révision.
    pub goal: GoalRecord,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
    /// Curseurs de réarmement et levée `waiting_owner` engagés dans la même transaction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_event_cursors: Vec<EventCursor>,
}

/// Requête de commande `ReviseMission`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviseMissionRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Mission ciblée.
    pub mission_id: MissionId,
    /// Révision attendue pour contrôle optimiste.
    pub expected_revision: Revision,
    /// Nouveau goal rattaché éventuel.
    pub goal_id: Option<GoalId>,
    /// Nouvelle politique de clôture éventuelle.
    pub completion_policy: Option<CompletionPolicy>,
    /// Nouvel agent leader éventuel.
    pub leader_agent_id: Option<AgentId>,
    /// Nouveau worktree éventuel.
    pub worktree_id: Option<WorktreeId>,
    /// Justification partageable.
    pub reason: String,
}

/// Résultat durable de `ReviseMission`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviseMissionResult {
    /// Reçu de commande canonique.
    pub receipt: CommandReceipt,
    /// Projection de la mission après révision.
    pub mission: MissionRecord,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
    /// Curseurs de réarmement et levée `waiting_owner` engagés dans la même transaction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_event_cursors: Vec<EventCursor>,
}

/// Requête de commande `RequestAgentReassignment`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestAgentReassignmentRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Agent à réaffecter.
    pub agent_id: AgentId,
    /// Révision attendue de l'agent.
    pub expected_revision: Revision,
    /// Nouveau parent organisationnel éventuel (`created_by_agent_id` reste immuable).
    pub new_organization_parent_id: Option<AgentId>,
    /// Nouveau projet éventuel.
    pub new_project_id: Option<ProjectId>,
    /// Nouvelle mission cible éventuelle (crée une nouvelle affectation avec `assignment_epoch` incrémenté).
    pub target_mission_id: Option<MissionId>,
    /// Version de rôle associée à la nouvelle affectation de mission.
    /// Si omise, conserve la référence exacte déjà retenue par l'agent.
    pub role_version_id: Option<String>,
    /// Identifiant de portée de la nouvelle affectation de mission.
    pub scope_id: Option<String>,
    /// Révision de portée de la nouvelle affectation.
    pub scope_revision: Option<Revision>,
    /// Politique de drainage demandée.
    pub drain_policy: ReassignmentDrainPolicy,
    /// Justification partageable.
    pub reason: String,
}

/// Résultat durable de `RequestAgentReassignment`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestAgentReassignmentResult {
    /// Reçu de commande canonique.
    pub receipt: CommandReceipt,
    /// Projection de l'agent après demande de réaffectation.
    pub agent: AgentSummaryRecord,
    /// Époque d'affectation résultante si une mission cible a été fournie.
    pub assignment_epoch: Option<u64>,
    /// Actions en vol de l'agent restant en réconciliation (jamais transférées silencieusement).
    pub reconciling_action_ids: Vec<ActionId>,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Requête de commande `RequestInterruption`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestInterruptionRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Cible typée de l'interruption (`Invocation` ou `Mission`).
    pub target: InterruptionTarget,
    /// Révision attendue de l'agrégat cible.
    pub expected_revision: Revision,
    /// Justification partageable.
    pub reason: String,
}

/// Résultat durable de `RequestInterruption`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestInterruptionResult {
    /// Reçu de commande canonique.
    pub receipt: CommandReceipt,
    /// Cible interrompue.
    pub target: InterruptionTarget,
    /// État courant observé après enregistrement de la demande (distinct d'un arrêt atteint).
    pub observed_state: String,
    /// Nouvelle révision de la cible.
    pub new_revision: Revision,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Enregistrement durable d'une conversation (`conversations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationRecord {
    /// Preview of the most recent locally retained message.
    #[serde(default)]
    pub last_message_preview: String,
    /// Identifiant durable de la conversation.
    pub conversation_id: Uuid,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// Mission associée éventuelle.
    pub mission_id: Option<MissionId>,
    /// Nature du sujet.
    pub subject_kind: ConversationSubjectKind,
    /// Identifiant du sujet.
    pub subject_id: String,
    /// Titre affichable.
    pub title: String,
    /// Liste ordonnée des participants observés.
    pub participants: Vec<String>,
    /// État (`open` ou `archived`).
    pub state: String,
    /// Révision courante.
    pub revision: Revision,
    /// Date de création (ms UTC).
    pub created_at_ms: TimestampMs,
    /// Date de dernière activité (ms UTC).
    pub updated_at_ms: TimestampMs,
}

/// Enregistrement durable et immuable d'un message (`conversation_messages`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationMessageRecord {
    /// Identifiant durable du message.
    pub message_id: Uuid,
    /// Conversation parente.
    pub conversation_id: Uuid,
    /// Principal émetteur.
    pub sender_principal_id: String,
    /// Agent destinataire éventuel.
    pub recipient_agent_id: Option<AgentId>,
    /// Audience du message.
    pub audience: MessageAudience,
    /// Corps textuel immuable.
    pub body_text: String,
    /// Pièces jointes référencées.
    pub attachments: Vec<MessageAttachment>,
    /// Trace visible au niveau `N+2`.
    pub visible_to_n2: bool,
    /// Besoin de traitement en attente.
    pub needs_processing: bool,
    /// Invocation programmée éventuelle.
    pub scheduled_invocation_id: Option<InvocationId>,
    /// Événement durable causal.
    pub causation_event_id: Option<Uuid>,
    /// Reçu de commande causal.
    pub command_receipt_id: Option<ReceiptId>,
    /// Horodatage de création (ms UTC).
    pub created_at_ms: TimestampMs,
}

/// Requête de lecture `GetConversation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetConversationQuery {
    /// Identifiant de la conversation.
    pub conversation_id: Uuid,
    /// Nombre maximal de messages retournés.
    pub limit: Option<u32>,
    /// Décalage de pagination sur les messages.
    pub offset: Option<u32>,
}

/// Détail d'une conversation avec sa page de messages (`GetConversation`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationDetail {
    /// Durable assistant turns represented by this message page.
    pub assistant_turns: Vec<unleash_protocol::ConversationAssistantTurn>,
    /// Métadonnées de la conversation.
    pub conversation: ConversationRecord,
    /// Messages ordonnés chronologiquement.
    pub messages: Vec<ConversationMessageRecord>,
    /// Nombre total de messages dans la conversation.
    pub total_messages: u64,
    /// Décalage suivant s'il reste des messages.
    pub next_offset: Option<u32>,
}

/// Requête de lecture `ListConversations`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListConversationsQuery {
    /// Filtre optionnel par projet.
    pub project_id: Option<ProjectId>,
    /// Filtre optionnel par mission.
    pub mission_id: Option<MissionId>,
    /// Filtre optionnel par nature de sujet.
    pub subject_kind: Option<ConversationSubjectKind>,
    /// Filtre optionnel par état (`open`, `archived`).
    pub state: Option<String>,
    /// Nombre maximal d'éléments.
    pub limit: Option<u32>,
    /// Décalage de pagination.
    pub offset: Option<u32>,
}

/// Page paginée de conversations (`ListConversations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationPage {
    /// Conversations retournées.
    pub items: Vec<ConversationRecord>,
    /// Nombre total correspondant au filtre.
    pub total: u64,
    /// Décalage suivant s'il existe.
    pub next_offset: Option<u32>,
}

/// Requête de lecture `SearchConversations`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchConversationsQuery {
    /// Terme recherché dans les titres et corps de messages.
    pub term: String,
    /// Filtre optionnel par projet.
    pub project_id: Option<ProjectId>,
    /// Filtre optionnel par mission.
    pub mission_id: Option<MissionId>,
    /// Nombre maximal de correspondances.
    pub limit: Option<u32>,
    /// Décalage de pagination.
    pub offset: Option<u32>,
}

/// Correspondance trouvée lors de `SearchConversations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationSearchHit {
    /// Conversation correspondante.
    pub conversation: ConversationRecord,
    /// Message correspondant lorsqu'un corps de message a déclenché la correspondance.
    pub matched_message: Option<ConversationMessageRecord>,
}

/// Page paginée de résultats `SearchConversations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationSearchPage {
    /// Correspondances trouvées.
    pub hits: Vec<ConversationSearchHit>,
    /// Nombre total de correspondances.
    pub total: u64,
    /// Décalage suivant s'il existe.
    pub next_offset: Option<u32>,
}

/// Projection persistée d'un goal (`goals`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalRecord {
    /// Identifiant du goal.
    pub goal_id: GoalId,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Nature de propriétaire (`user` ou `agent`).
    pub owner_kind: String,
    /// Principal humain propriétaire éventuel.
    pub owner_user_id: Option<String>,
    /// Agent propriétaire éventuel.
    pub owner_agent_id: Option<AgentId>,
    /// Époque d'affectation du propriétaire.
    pub owner_epoch: u64,
    /// Politique de clôture.
    pub completion_policy: CompletionPolicy,
    /// État courant (`draft`, `active`, `blocked`, `achieved`, `cancelled`).
    pub state: String,
    /// Référence de définition.
    pub definition_ref: String,
    /// Révision courante.
    pub revision: Revision,
    /// Date de création (ms UTC).
    pub created_at_ms: TimestampMs,
}

/// Requête de lecture `ListGoals`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListGoalsQuery {
    /// Filtre optionnel par projet.
    pub project_id: Option<ProjectId>,
    /// Filtre optionnel par état.
    pub state: Option<String>,
    /// Filtre optionnel par nature de propriétaire (`user`, `agent`).
    pub owner_kind: Option<String>,
    /// Nombre maximal d'éléments.
    pub limit: Option<u32>,
    /// Décalage de pagination.
    pub offset: Option<u32>,
}

/// Page paginée de goals (`ListGoals`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalPage {
    /// Goals retournés.
    pub items: Vec<GoalRecord>,
    /// Nombre total correspondant au filtre.
    pub total: u64,
    /// Décalage suivant s'il existe.
    pub next_offset: Option<u32>,
}

/// Projection persistée d'une mission (`missions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissionRecord {
    /// Identifiant de la mission.
    pub mission_id: MissionId,
    /// Goal parent éventuel.
    pub goal_id: Option<GoalId>,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Nature de propriétaire (`user` ou `agent`).
    pub owner_kind: String,
    /// Principal humain propriétaire éventuel.
    pub owner_user_id: Option<String>,
    /// Agent propriétaire éventuel.
    pub owner_agent_id: Option<AgentId>,
    /// Politique de clôture.
    pub completion_policy: CompletionPolicy,
    /// Agent leader éventuel.
    pub leader_agent_id: Option<AgentId>,
    /// Worktree associé éventuel.
    pub worktree_id: Option<WorktreeId>,
    /// État courant de la mission.
    pub state: String,
    /// Révision courante.
    pub revision: Revision,
}

/// Requête de lecture `ListMissions`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListMissionsQuery {
    /// Filtre optionnel par projet.
    pub project_id: Option<ProjectId>,
    /// Filtre optionnel par goal.
    pub goal_id: Option<GoalId>,
    /// Filtre optionnel par état.
    pub state: Option<String>,
    /// Nombre maximal d'éléments.
    pub limit: Option<u32>,
    /// Décalage de pagination.
    pub offset: Option<u32>,
}

/// Page paginée de missions (`ListMissions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissionPage {
    /// Missions retournées.
    pub items: Vec<MissionRecord>,
    /// Nombre total correspondant au filtre.
    pub total: u64,
    /// Décalage suivant s'il existe.
    pub next_offset: Option<u32>,
}

/// Projection d'un agent dans `ListAgents` (relations hiérarchiques et session ouverte).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSummaryRecord {
    /// Identité publique de l’unique rôle exact attesté, absente si indéterminée.
    pub role_version_id: Option<uuid::Uuid>,

    /// Gouvernance propre de l’agent et révision CAS du sujet.
    pub governance: unleash_protocol::agent_governance::AgentGovernanceProjection,
    /// Restriction globale éventuelle, distincte de la portée de projet.
    pub global_governance: Option<unleash_protocol::agent_governance::AgentGovernanceProjection>,
    /// Identifiant de l'agent.
    pub agent_id: AgentId,
    /// Niveau hiérarchique (`N`, `N+1`, `N+2`).
    pub level: String,
    /// Parent organisationnel éventuel.
    pub organization_parent_id: Option<AgentId>,
    /// Agent créateur immuable éventuel.
    pub created_by_agent_id: Option<AgentId>,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// État courant de l'agent.
    pub state: String,
    /// Révision courante.
    pub revision: Revision,
    /// Session ouverte primaire éventuelle.
    pub open_session_id: Option<String>,
}

/// Requête de lecture `ListAgents`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListAgentsQuery {
    /// Filtre optionnel par projet.
    pub project_id: Option<ProjectId>,
    /// Filtre optionnel par niveau (`N`, `N+1`, `N+2`).
    pub level: Option<String>,
    /// Filtre optionnel par état.
    pub state: Option<String>,
    /// Nombre maximal d'éléments.
    pub limit: Option<u32>,
    /// Décalage de pagination.
    pub offset: Option<u32>,
}

/// Page paginée d'agents (`ListAgents`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentPage {
    /// Agents retournés.
    pub items: Vec<AgentSummaryRecord>,
    /// Nombre total correspondant au filtre.
    pub total: u64,
    /// Décalage suivant s'il existe.
    pub next_offset: Option<u32>,
}

impl UnleashStore {
    /// Enregistre durablement un message humain immuable et crée/met à jour sa conversation (`SendHumanMessage`).
    ///
    /// # Errors
    /// Refuse un corps vide, un principal inactif, une lignée obsolète, un conflit d'idempotence,
    /// une conversation archivée ou un destinataire introuvable.
    pub fn send_human_message(
        &self,
        req: SendHumanMessageRequest,
    ) -> Result<SendHumanMessageResult, StoreError> {
        self.send_human_message_with(req, crate::decisions::active_progress_policy())
    }

    /// Variante de [`Self::send_human_message`] injectant explicitement la politique de chaîne
    /// de décision (`unleash-harness::orchestration::progress::Policy`) dans la même transaction.
    ///
    /// # Errors
    /// Retourne les mêmes erreurs que [`Self::send_human_message`].
    pub fn send_human_message_with(
        &self,
        req: SendHumanMessageRequest,
        policy: &'static dyn crate::decisions::DecisionProgressPolicyPort,
    ) -> Result<SendHumanMessageResult, StoreError> {
        if req.body_text.trim().is_empty() || req.subject_id.trim().is_empty() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "SendHumanMessage exige body_text et subject_id non vides".to_owned(),
            });
        }
        let command_digest = compute_request_command_digest("SendHumanMessage", &req)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_send_human_message(tx, &config, now_ms, &req, command_digest, policy, None)
        })
    }

    /// Révise un goal non terminal sous contrôle optimiste de révision (`ReviseGoal`).
    ///
    /// # Errors
    /// Refuse un motif vide, un goal introuvable ou terminal (`TERMINAL_IMMUTABLE`),
    /// une révision obsolète (`RevisionConflict`) ou une lignée/idempotence invalide.
    pub fn revise_goal(&self, req: ReviseGoalRequest) -> Result<ReviseGoalResult, StoreError> {
        self.revise_goal_with(req, crate::decisions::active_progress_policy())
    }

    /// Variante de [`Self::revise_goal`] réarmant atomiquement les chaînes de décision liées
    /// (`goal` et missions non terminales) via la politique injectée dans la même transaction.
    ///
    /// # Errors
    /// Retourne les mêmes erreurs que [`Self::revise_goal`].
    pub fn revise_goal_with(
        &self,
        req: ReviseGoalRequest,
        policy: &'static dyn crate::decisions::DecisionProgressPolicyPort,
    ) -> Result<ReviseGoalResult, StoreError> {
        if req.reason.trim().is_empty() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "ReviseGoal exige un reason non vide".to_owned(),
            });
        }
        let command_digest = compute_request_command_digest("ReviseGoal", &req)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_revise_goal(tx, &config, now_ms, &req, command_digest, policy)
        })
    }

    /// Révise une mission non terminale sans altérer ses runs engagés (`ReviseMission`).
    ///
    /// # Errors
    /// Refuse un motif vide, une mission introuvable ou terminale, une politique `owner_agent`
    /// sous un run `forbidden`, une révision obsolète ou une lignée/idempotence invalide.
    pub fn revise_mission(
        &self,
        req: ReviseMissionRequest,
    ) -> Result<ReviseMissionResult, StoreError> {
        self.revise_mission_with(req, crate::decisions::active_progress_policy())
    }

    /// Variante de [`Self::revise_mission`] réarmant atomiquement la chaîne de décision associée
    /// via la politique injectée dans la même transaction.
    ///
    /// # Errors
    /// Retourne les mêmes erreurs que [`Self::revise_mission`].
    pub fn revise_mission_with(
        &self,
        req: ReviseMissionRequest,
        policy: &'static dyn crate::decisions::DecisionProgressPolicyPort,
    ) -> Result<ReviseMissionResult, StoreError> {
        if req.reason.trim().is_empty() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "ReviseMission exige un reason non vide".to_owned(),
            });
        }
        let command_digest = compute_request_command_digest("ReviseMission", &req)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_revise_mission(tx, &config, now_ms, &req, command_digest, policy)
        })
    }

    /// Enregistre une demande de réaffectation d'agent avec suivi d'époque et actions en réconciliation (`RequestAgentReassignment`).
    ///
    /// # Errors
    /// Refuse un motif vide, un agent introuvable ou retiré, un cycle de parenté,
    /// une révision obsolète ou une lignée/idempotence invalide.
    pub fn request_agent_reassignment(
        &self,
        req: RequestAgentReassignmentRequest,
    ) -> Result<RequestAgentReassignmentResult, StoreError> {
        self.request_agent_reassignment_with(req, baseline_reparent_check)
    }

    /// Variante de [`Self::request_agent_reassignment`] injectant la validation hiérarchique
    /// `unleash-harness::orchestration::hierarchy::check(ReparentAgent)` dans la transaction.
    ///
    /// # Errors
    /// Retourne les mêmes erreurs que [`Self::request_agent_reassignment`] ainsi que tout
    /// refus hiérarchique émis par `validate`.
    pub fn request_agent_reassignment_with<F>(
        &self,
        req: RequestAgentReassignmentRequest,
        validate: F,
    ) -> Result<RequestAgentReassignmentResult, StoreError>
    where
        F: FnOnce(&ReparentCheckSnapshot) -> Result<(), StoreError> + Send + 'static,
    {
        if req.reason.trim().is_empty() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "RequestAgentReassignment exige un reason non vide".to_owned(),
            });
        }
        let command_digest = compute_request_command_digest("RequestAgentReassignment", &req)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_request_agent_reassignment(tx, &config, now_ms, &req, command_digest, validate)
        })
    }

    /// Enregistre durablement une demande d'interruption ciblée sur une invocation ou une mission (`RequestInterruption`).
    ///
    /// # Errors
    /// Refuse un motif vide, une cible introuvable ou terminale, une révision obsolète
    /// ou une lignée/idempotence invalide.
    pub fn request_interruption(
        &self,
        req: RequestInterruptionRequest,
    ) -> Result<RequestInterruptionResult, StoreError> {
        if req.reason.trim().is_empty() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "RequestInterruption exige un reason non vide".to_owned(),
            });
        }
        let command_digest = compute_request_command_digest("RequestInterruption", &req)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_request_interruption(tx, &config, now_ms, &req, command_digest)
        })
    }

    /// Lit une conversation et sa page de messages dans un snapshot cohérent (`GetConversation`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si la conversation est absente.
    pub fn get_conversation(
        &self,
        query: GetConversationQuery,
    ) -> Result<SnapshotProjection<ConversationDetail>, StoreError> {
        self.project_snapshot(move |conn| read_conversation_detail_conn(conn, &query))
    }

    /// Liste les conversations filtrées et paginées (`ListConversations`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture échoue.
    pub fn list_conversations(
        &self,
        query: ListConversationsQuery,
    ) -> Result<SnapshotProjection<ConversationPage>, StoreError> {
        self.project_snapshot(move |conn| list_conversations_conn(conn, &query))
    }

    /// Recherche des conversations par titre ou contenu de message (`SearchConversations`).
    ///
    /// # Errors
    /// Retourne [`StoreError::InvalidArgument`] si le terme est vide, ou une erreur SQL.
    pub fn search_conversations(
        &self,
        query: SearchConversationsQuery,
    ) -> Result<SnapshotProjection<ConversationSearchPage>, StoreError> {
        if query.term.trim().is_empty() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "SearchConversations exige un terme non vide".to_owned(),
            });
        }
        self.project_snapshot(move |conn| search_conversations_conn(conn, &query))
    }

    /// Lit un message exact et ses métadonnées de visibilité/traitement (`GetMessage`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si le message n'existe pas.
    pub fn get_message(
        &self,
        message_id: Uuid,
    ) -> Result<SnapshotProjection<ConversationMessageRecord>, StoreError> {
        self.project_snapshot(move |conn| read_message_conn(conn, message_id))
    }

    /// Lit un goal exact (`GetGoal`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si le goal est absent.
    pub fn get_goal(&self, goal_id: GoalId) -> Result<SnapshotProjection<GoalRecord>, StoreError> {
        self.project_snapshot(move |conn| read_goal_conn(conn, goal_id))
    }

    /// Liste les goals filtrés et paginés (`ListGoals`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture échoue.
    pub fn list_goals(
        &self,
        query: ListGoalsQuery,
    ) -> Result<SnapshotProjection<GoalPage>, StoreError> {
        self.project_snapshot(move |conn| list_goals_conn(conn, &query))
    }

    /// Lit une mission exacte (`GetMission`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si la mission est absente.
    pub fn get_mission(
        &self,
        mission_id: MissionId,
    ) -> Result<SnapshotProjection<MissionRecord>, StoreError> {
        self.project_snapshot(move |conn| read_mission_conn(conn, mission_id))
    }

    /// Liste les missions filtrées et paginées (`ListMissions`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture échoue.
    pub fn list_missions(
        &self,
        query: ListMissionsQuery,
    ) -> Result<SnapshotProjection<MissionPage>, StoreError> {
        self.project_snapshot(move |conn| list_missions_conn(conn, &query))
    }

    /// Liste les agents avec leurs relations hiérarchiques et sessions ouvertes (`ListAgents`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture échoue.
    pub fn list_agents(
        &self,
        query: ListAgentsQuery,
    ) -> Result<SnapshotProjection<AgentPage>, StoreError> {
        self.project_snapshot(move |conn| list_agents_conn(conn, &query))
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique SendHumanMessage reliant conversation, chaîne de décision, visibilité N+2, événement et reçu"
)]
pub(crate) fn tx_send_human_message(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    req: &SendHumanMessageRequest,
    command_digest: Sha256Digest,
    policy: &dyn crate::decisions::DecisionProgressPolicyPort,
    assistant: Option<&crate::conversation_turns::PreparedConversationTurn>,
) -> Result<SendHumanMessageResult, StoreError> {
    if let Some(receipt) = check_command_replay_tx(
        tx,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        command_digest,
    )? {
        let message_id = parse_prefixed_uuid(receipt.result_ref.as_deref(), "message:")?;
        let message = read_message_conn(tx, message_id)?;
        let conversation = read_conversation_conn(tx, message.conversation_id)?;
        return Ok(SendHumanMessageResult {
            receipt,
            conversation,
            message,
            replayed: true,
            extra_event_cursors: Vec::new(),
        });
    }

    let _ = require_active_principal_tx(tx, &req.sender_principal_id)?;
    let recipient_level = if let Some(recipient_id) = req.recipient_agent_id {
        let level: Option<String> = tx
            .query_row(
                "SELECT level FROM agents WHERE agent_id = ?1",
                [recipient_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        let Some(level) = level else {
            return Err(StoreError::NotFound(format!(
                "agent destinataire {recipient_id} introuvable"
            )));
        };
        Some(level)
    } else {
        None
    };

    let (has_forbidden_run, mission_project_id) = if let Some(mission_id) = req.mission_id {
        let mission = read_mission_conn(tx, mission_id)?;
        if let Some(req_proj) = req.project_id
            && req_proj != mission.project_id
        {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!(
                    "project_id {req_proj} diverge du projet {} de la mission {mission_id}",
                    mission.project_id
                ),
            });
        }
        let forbidden: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1
                  FROM automation_runs ar
                  JOIN workflow_runs wr ON wr.run_id = ar.run_id
                 WHERE wr.mission_id = ?1
                   AND ar.model_policy = 'forbidden'
                   AND wr.state NOT IN ('succeeded', 'failed', 'cancelled')
             )",
            [mission_id.to_string()],
            |row| row.get(0),
        )?;
        (forbidden, Some(mission.project_id))
    } else {
        (false, None)
    };

    if has_forbidden_run && req.scheduled_invocation_id.is_some() {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ModelCallsForbidden,
            message: "impossible de programmer une invocation sur une mission sous run forbidden"
                .to_owned(),
        });
    }

    let effective_project_id = req.project_id.or(mission_project_id);
    let visible_to_n2 = req.visible_to_n2
        || req.audience == MessageAudience::N2Visible
        || recipient_level.as_deref() == Some("N+1");
    let mut needs_processing = req.needs_processing && !has_forbidden_run;
    let scheduled_invocation_id = if has_forbidden_run {
        None
    } else {
        req.scheduled_invocation_id
    };

    let (conversation_id, new_revision, persistent_project_id) =
        upsert_conversation_tx(tx, config, now_ms, req, effective_project_id)?;

    let candidate_processing = req.recipient_agent_id.is_some()
        || matches!(
            req.audience,
            MessageAudience::Direct | MessageAudience::N2Visible | MessageAudience::Mission
        );
    let mut extra_event_cursors = Vec::new();
    if needs_processing && candidate_processing {
        let gate_res = crate::decisions::prepare_human_message_decision_chain_tx(
            tx,
            config,
            now_ms,
            req.mission_id,
            req.recipient_agent_id,
            persistent_project_id,
            policy,
        )?;
        if gate_res.stalled {
            needs_processing = false;
            if let Some(stall_cursor) = gate_res.stalled_event_cursor {
                extra_event_cursors.push(stall_cursor);
            }
        }
    }

    let message_id = config.id_generator.new_uuid();
    let attachments_json = serde_json::to_string(&req.attachments)?;

    let committed = commit_event_and_receipt_tx(
        tx,
        config,
        now_ms,
        command_digest,
        TxCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            authority_generation: req.authority_generation,
            command_type: "SendHumanMessage",
            aggregate_type: "conversation",
            aggregate_id: conversation_id,
            project_id: persistent_project_id,
            new_revision,
            event_type: "HumanMessageSent",
            event_payload: json!({
                "conversation_id": conversation_id,
                "message_id": message_id,
                "sender_principal_id": req.sender_principal_id,
                "recipient_agent_id": req.recipient_agent_id,
                "audience": req.audience.as_str(),
                "visible_to_n2": visible_to_n2,
                "needs_processing": needs_processing,
            }),
            sensitivity: Sensitivity::Project,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(format!("message:{message_id}")),
        },
    )?;

    tx.execute(
        "INSERT INTO conversation_messages(
            message_id, conversation_id, sender_principal_id, recipient_agent_id,
            audience, body_text, attachments_json, visible_to_n2, needs_processing,
            scheduled_invocation_id, causation_event_id, command_receipt_id, created_at_ms
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            message_id.to_string(),
            conversation_id.to_string(),
            req.sender_principal_id,
            req.recipient_agent_id.map(|id| id.to_string()),
            req.audience.as_str(),
            req.body_text,
            attachments_json,
            i64::from(visible_to_n2),
            i64::from(needs_processing),
            scheduled_invocation_id.map(|id| id.to_string()),
            committed.event_id.to_string(),
            committed.receipt.receipt_id.to_string(),
            now_ms.as_i64(),
        ],
    )?;

    if visible_to_n2 {
        enqueue_n2_mailbox_items_tx(
            tx,
            config,
            persistent_project_id,
            committed.event_id,
            needs_processing,
        )?;
    }

    let conversation = read_conversation_conn(tx, conversation_id)?;
    let message = read_message_conn(tx, message_id)?;
    let result = SendHumanMessageResult {
        receipt: committed.receipt,
        conversation,
        message,
        replayed: false,
        extra_event_cursors,
    };
    if let Some(prepared) = assistant {
        crate::conversation_turns::preparation::insert_turn(
            tx, config, now_ms, req, &result, prepared,
        )?;
    }
    Ok(result)
}

fn enqueue_n2_mailbox_items_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    project_id: Option<ProjectId>,
    event_id: Uuid,
    needs_processing: bool,
) -> Result<(), StoreError> {
    let proj_str = project_id.map(|id| id.to_string());
    let mut stmt = tx.prepare(
        "SELECT agent_id FROM agents
          WHERE level = 'N+2'
            AND state != 'retired'
            AND (?1 IS NULL OR project_id = ?1 OR project_id IS NULL)
          ORDER BY agent_id ASC",
    )?;
    let n2_ids: Vec<String> = stmt
        .query_map(params![proj_str], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let wake_rule = if needs_processing {
        "wake_eligible"
    } else {
        "observe_only"
    };
    for recipient_id in n2_ids {
        let item_id = config.id_generator.new_uuid();
        tx.execute(
            "INSERT OR IGNORE INTO mailbox_items(
                mailbox_item_id, recipient_agent_id, event_id, visibility,
                wake_rule, coalescing_key, state, revision
             ) VALUES(?1, ?2, ?3, 'n2_visible', ?4, NULL, 'pending', 1)",
            params![
                item_id.to_string(),
                recipient_id,
                event_id.to_string(),
                wake_rule
            ],
        )?;
    }
    Ok(())
}

fn upsert_conversation_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    req: &SendHumanMessageRequest,
    effective_project_id: Option<ProjectId>,
) -> Result<(Uuid, Revision, Option<ProjectId>), StoreError> {
    let conv_id = req
        .conversation_id
        .unwrap_or_else(|| config.id_generator.new_uuid());
    let existing = tx
        .query_row(
            "SELECT conversation_id, project_id, mission_id, subject_kind, subject_id,
                    title, participants_json, state, revision, created_at_ms, updated_at_ms,
                    '' AS last_message_preview
               FROM conversations
              WHERE conversation_id = ?1",
            [conv_id.to_string()],
            map_conversation_row,
        )
        .optional()?;

    let mut participants: BTreeSet<String> = BTreeSet::new();
    participants.insert(req.sender_principal_id.clone());
    if let Some(recipient) = req.recipient_agent_id {
        participants.insert(recipient.to_string());
    }

    if let Some(conv) = existing {
        if conv.state == "archived" {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: format!("la conversation {conv_id} est archivée"),
            });
        }
        if effective_project_id.is_some() && conv.project_id != effective_project_id {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!("project_id incohérent avec la conversation existante {conv_id}"),
            });
        }
        if req.mission_id.is_some() && conv.mission_id != req.mission_id {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!("mission_id incohérent avec la conversation existante {conv_id}"),
            });
        }
        if conv.subject_kind != req.subject_kind || conv.subject_id != req.subject_id {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!(
                    "subject_kind/subject_id incohérent avec la conversation existante {conv_id}"
                ),
            });
        }
        participants.extend(conv.participants);
        let next_rev = Revision::new(conv.revision.as_u64().saturating_add(1));
        let updated_json = serde_json::to_string(&participants.into_iter().collect::<Vec<_>>())?;
        let changed = tx.execute(
            "UPDATE conversations
                SET participants_json = ?1, revision = ?2, updated_at_ms = ?3
              WHERE conversation_id = ?4 AND revision = ?5",
            params![
                updated_json,
                i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
                now_ms.as_i64(),
                conv_id.to_string(),
                i64::try_from(conv.revision.as_u64()).unwrap_or(i64::MAX),
            ],
        )?;
        if changed != 1 {
            return Err(StoreError::RevisionConflict {
                current_revision: conv.revision,
                expected_revision: conv.revision,
                command_id: Some(req.command_id),
            });
        }
        Ok((conv_id, next_rev, conv.project_id))
    } else {
        let initial_json = serde_json::to_string(&participants.into_iter().collect::<Vec<_>>())?;
        let title = req
            .title
            .clone()
            .unwrap_or_else(|| derive_conversation_title(&req.body_text));
        tx.execute(
            "INSERT INTO conversations(
                conversation_id, project_id, mission_id, subject_kind, subject_id,
                title, participants_json, state, revision, created_at_ms, updated_at_ms
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 'open', 1, ?8, ?8)",
            params![
                conv_id.to_string(),
                effective_project_id.map(|id| id.to_string()),
                req.mission_id.map(|id| id.to_string()),
                req.subject_kind.as_str(),
                req.subject_id,
                title,
                initial_json,
                now_ms.as_i64(),
            ],
        )?;
        Ok((conv_id, Revision::new(1), effective_project_id))
    }
}

fn tx_revise_goal(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    req: &ReviseGoalRequest,
    command_digest: Sha256Digest,
    policy: &dyn crate::decisions::DecisionProgressPolicyPort,
) -> Result<ReviseGoalResult, StoreError> {
    if let Some(receipt) = check_command_replay_tx(
        tx,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        command_digest,
    )? {
        let goal = read_goal_conn(tx, req.goal_id)?;
        return Ok(ReviseGoalResult {
            receipt,
            goal,
            replayed: true,
            extra_event_cursors: Vec::new(),
        });
    }

    let (project_id, next_policy, next_state, next_rev) =
        validate_and_apply_goal_revision_tx(tx, req)?;

    let committed = commit_event_and_receipt_tx(
        tx,
        config,
        now_ms,
        command_digest,
        TxCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            authority_generation: req.authority_generation,
            command_type: "ReviseGoal",
            aggregate_type: "goal",
            aggregate_id: req.goal_id.as_uuid(),
            project_id: Some(project_id),
            new_revision: next_rev,
            event_type: "GoalRevised",
            event_payload: json!({
                "goal_id": req.goal_id,
                "completion_policy": next_policy.as_str(),
                "state": next_state,
                "reason": req.reason,
            }),
            sensitivity: Sensitivity::Project,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(format!("goal:{}", req.goal_id)),
        },
    )?;

    let extra_event_cursors = crate::decisions::rearm_decision_chains_for_goal_revision_tx(
        tx,
        config,
        now_ms,
        req.goal_id,
        crate::decisions::HumanRevisionRearmContext {
            project_id: Some(project_id),
            revision_event_id: committed.event_id,
            reason: &req.reason,
        },
        policy,
    )?;

    let goal = read_goal_conn(tx, req.goal_id)?;
    Ok(ReviseGoalResult {
        receipt: committed.receipt,
        goal,
        replayed: false,
        extra_event_cursors,
    })
}

fn validate_and_apply_goal_revision_tx(
    tx: &Transaction<'_>,
    req: &ReviseGoalRequest,
) -> Result<(ProjectId, CompletionPolicy, String, Revision), StoreError> {
    let current = read_goal_conn(tx, req.goal_id)?;
    if matches!(current.state.as_str(), "achieved" | "cancelled") {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!("goal {} terminal ({})", req.goal_id, current.state),
        });
    }
    if current.revision != req.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: current.revision,
            expected_revision: req.expected_revision,
            command_id: Some(req.command_id),
        });
    }

    let next_def = req
        .definition_ref
        .as_deref()
        .unwrap_or(&current.definition_ref);
    if next_def.trim().is_empty() {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "definition_ref ne peut pas être vide".to_owned(),
        });
    }
    let next_policy = req.completion_policy.unwrap_or(current.completion_policy);
    if next_policy == CompletionPolicy::OwnerAgent && current.owner_agent_id.is_none() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: "completion_policy=owner_agent exige un owner_agent_id sur le goal".to_owned(),
        });
    }
    let next_state = req
        .state
        .map_or_else(|| current.state.clone(), |s| s.as_str().to_owned());
    if current.state != "draft" && next_state == "draft" {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!(
                "transition de goal interdite : '{}' -> 'draft'",
                current.state
            ),
        });
    }
    let next_rev = Revision::new(current.revision.as_u64().saturating_add(1));

    let changed = tx.execute(
        "UPDATE goals
            SET definition_ref = ?1, completion_policy = ?2, state = ?3, revision = ?4
          WHERE goal_id = ?5 AND revision = ?6",
        params![
            next_def,
            next_policy.as_str(),
            next_state,
            i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
            req.goal_id.to_string(),
            i64::try_from(current.revision.as_u64()).unwrap_or(i64::MAX),
        ],
    )?;
    if changed != 1 {
        return Err(StoreError::RevisionConflict {
            current_revision: current.revision,
            expected_revision: req.expected_revision,
            command_id: Some(req.command_id),
        });
    }
    Ok((current.project_id, next_policy, next_state, next_rev))
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique ReviseMission : contrôles de révision, politique forbidden, mise à jour, réarmement chaîne et reçu"
)]
fn tx_revise_mission(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    req: &ReviseMissionRequest,
    command_digest: Sha256Digest,
    policy: &dyn crate::decisions::DecisionProgressPolicyPort,
) -> Result<ReviseMissionResult, StoreError> {
    if let Some(receipt) = check_command_replay_tx(
        tx,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        command_digest,
    )? {
        let mission = read_mission_conn(tx, req.mission_id)?;
        return Ok(ReviseMissionResult {
            receipt,
            mission,
            replayed: true,
            extra_event_cursors: Vec::new(),
        });
    }

    let current = read_mission_conn(tx, req.mission_id)?;
    if matches!(current.state.as_str(), "succeeded" | "failed" | "cancelled") {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!("mission {} terminale ({})", req.mission_id, current.state),
        });
    }
    if current.revision != req.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: current.revision,
            expected_revision: req.expected_revision,
            command_id: Some(req.command_id),
        });
    }

    let next_policy = req.completion_policy.unwrap_or(current.completion_policy);
    if next_policy == CompletionPolicy::OwnerAgent {
        if current.owner_agent_id.is_none() {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: "completion_policy=owner_agent exige un owner_agent_id sur la mission"
                    .to_owned(),
            });
        }
        let has_forbidden: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1
                  FROM automation_runs ar
                  JOIN workflow_runs wr ON wr.run_id = ar.run_id
                 WHERE wr.mission_id = ?1 AND ar.model_policy = 'forbidden'
             )",
            [req.mission_id.to_string()],
            |row| row.get(0),
        )?;
        if has_forbidden {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::AutomationModePolicyMismatch),
                message:
                    "une mission avec run forbidden ne peut exiger completion_policy=owner_agent"
                        .to_owned(),
            });
        }
    }

    if let Some(new_goal_id) = req.goal_id {
        let goal = read_goal_conn(tx, new_goal_id)?;
        if goal.project_id != current.project_id {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!(
                    "goal {new_goal_id} appartient au projet {} != {}",
                    goal.project_id, current.project_id
                ),
            });
        }
    }

    let next_goal_id = req.goal_id.or(current.goal_id);
    let next_leader = req.leader_agent_id.or(current.leader_agent_id);
    let next_worktree = req.worktree_id.or(current.worktree_id);
    let next_rev = Revision::new(current.revision.as_u64().saturating_add(1));

    let changed = tx.execute(
        "UPDATE missions
            SET goal_id = ?1, completion_policy = ?2, leader_agent_id = ?3,
                worktree_id = ?4, revision = ?5
          WHERE mission_id = ?6 AND revision = ?7",
        params![
            next_goal_id.map(|id| id.to_string()),
            next_policy.as_str(),
            next_leader.map(|id| id.to_string()),
            next_worktree.map(|id| id.to_string()),
            i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
            req.mission_id.to_string(),
            i64::try_from(current.revision.as_u64()).unwrap_or(i64::MAX),
        ],
    )?;
    if changed != 1 {
        return Err(StoreError::RevisionConflict {
            current_revision: current.revision,
            expected_revision: req.expected_revision,
            command_id: Some(req.command_id),
        });
    }

    let committed = commit_event_and_receipt_tx(
        tx,
        config,
        now_ms,
        command_digest,
        TxCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            authority_generation: req.authority_generation,
            command_type: "ReviseMission",
            aggregate_type: "mission",
            aggregate_id: req.mission_id.as_uuid(),
            project_id: Some(current.project_id),
            new_revision: next_rev,
            event_type: "MissionRevised",
            event_payload: json!({
                "mission_id": req.mission_id,
                "goal_id": next_goal_id,
                "completion_policy": next_policy.as_str(),
                "leader_agent_id": next_leader,
                "worktree_id": next_worktree,
                "reason": req.reason,
            }),
            sensitivity: Sensitivity::Project,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(format!("mission:{}", req.mission_id)),
        },
    )?;

    let extra_event_cursors = crate::decisions::rearm_decision_chain_in_tx(
        tx,
        config,
        now_ms,
        "mission",
        &req.mission_id.to_string(),
        crate::decisions::HumanRevisionRearmContext {
            project_id: Some(current.project_id),
            revision_event_id: committed.event_id,
            reason: &req.reason,
        },
        policy,
    )?
    .map_or_else(Vec::new, |(_, cursors)| cursors);

    let mission = read_mission_conn(tx, req.mission_id)?;
    Ok(ReviseMissionResult {
        receipt: committed.receipt,
        mission,
        replayed: false,
        extra_event_cursors,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique RequestAgentReassignment reliant parent, validation harness, affectation d'époque et actions en vol"
)]
fn tx_request_agent_reassignment<F>(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    req: &RequestAgentReassignmentRequest,
    command_digest: Sha256Digest,
    validate: F,
) -> Result<RequestAgentReassignmentResult, StoreError>
where
    F: FnOnce(&ReparentCheckSnapshot) -> Result<(), StoreError>,
{
    if let Some(receipt) = check_command_replay_tx(
        tx,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        command_digest,
    )? {
        let agent = read_agent_summary_conn(tx, req.agent_id)?;
        let reconciling_action_ids = list_in_flight_agent_actions_conn(tx, req.agent_id)?;
        let assignment_epoch = latest_assignment_epoch_conn(tx, req.agent_id)?;
        return Ok(RequestAgentReassignmentResult {
            receipt,
            agent,
            assignment_epoch,
            reconciling_action_ids,
            replayed: true,
        });
    }

    let current = read_agent_summary_conn(tx, req.agent_id)?;
    if current.state == "retired" {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!("l'agent {} est retired", req.agent_id),
        });
    }
    if current.revision != req.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: current.revision,
            expected_revision: req.expected_revision,
            command_id: Some(req.command_id),
        });
    }

    let next_parent = req
        .new_organization_parent_id
        .or(current.organization_parent_id);
    let next_project = req.new_project_id.or(current.project_id);

    if let Some(new_parent) = req.new_organization_parent_id {
        if new_parent == req.agent_id {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DependencyCycle),
                message: "un agent ne peut pas être son propre parent organisationnel".to_owned(),
            });
        }
        let ancestor_chain = crate::decisions::load_ancestor_chain_tx(tx, new_parent, req.agent_id)
            .map_err(|err| match err {
                StoreError::InvalidArgument { message, .. } if message.contains("introuvable") => {
                    StoreError::NotFound(message)
                }
                other => other,
            })?;
        let mut agent_snap = crate::decisions::read_hierarchy_agent_optional_tx(tx, req.agent_id)?
            .ok_or_else(|| StoreError::NotFound(format!("agent {} introuvable", req.agent_id)))?;
        agent_snap.project_id = next_project;
        let (descendant_max_depth, child_levels) =
            compute_descendant_hierarchy_tx(tx, req.agent_id)?;
        validate(&ReparentCheckSnapshot {
            agent: agent_snap,
            new_parent_id: new_parent,
            ancestor_chain,
            descendant_max_depth,
            child_levels,
        })?;
    }

    let reconciling_action_ids = list_in_flight_agent_actions_conn(tx, req.agent_id)?;
    let assignment_epoch = if let Some(target_mission_id) = req.target_mission_id {
        let mission = read_mission_conn(tx, target_mission_id)?;
        if matches!(mission.state.as_str(), "succeeded" | "failed" | "cancelled") {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: format!(
                    "impossible d'affecter vers la mission terminale {target_mission_id} ({})",
                    mission.state
                ),
            });
        }
        if let Some(proj) = next_project
            && proj != mission.project_id
        {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!(
                    "mission cible {target_mission_id} hors du projet {proj} de l'agent"
                ),
            });
        }
        // REQ-ORCH-007: resolve the existing authority before superseding its assignment.
        let role_version_id =
            reassignment_role_version_conn(tx, req, current.project_id, next_project)?;
        let prev_epoch: i64 = tx.query_row(
            "SELECT COALESCE(MAX(assignment_epoch), 0)
               FROM mission_assignments
              WHERE agent_id = ?1 OR mission_id = ?2",
            params![req.agent_id.to_string(), target_mission_id.to_string()],
            |row| row.get(0),
        )?;
        let next_epoch = prev_epoch.saturating_add(1);
        tx.execute(
            "UPDATE mission_assignments
                SET state = 'superseded', revision = revision + 1
              WHERE agent_id = ?1 AND state = 'active'",
            [req.agent_id.to_string()],
        )?;
        let assignment_id = config.id_generator.new_uuid();
        let scope_id = req
            .scope_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("scope.default");
        let scope_rev =
            i64::try_from(req.scope_revision.map_or(0, |r| r.as_u64())).unwrap_or(i64::MAX);
        tx.execute(
            "INSERT INTO mission_assignments(
                assignment_id, mission_id, agent_id, role_version_id,
                scope_id, scope_revision, assignment_epoch, state, revision
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 'active', 1)",
            params![
                assignment_id.to_string(),
                target_mission_id.to_string(),
                req.agent_id.to_string(),
                role_version_id,
                scope_id,
                scope_rev,
                next_epoch,
            ],
        )?;
        Some(u64::try_from(next_epoch).unwrap_or(0))
    } else {
        latest_assignment_epoch_conn(tx, req.agent_id)?
    };

    let next_rev = Revision::new(current.revision.as_u64().saturating_add(1));

    let changed = tx.execute(
        "UPDATE agents
            SET organization_parent_id = ?1, project_id = ?2, revision = ?3
          WHERE agent_id = ?4 AND revision = ?5",
        params![
            next_parent.map(|id| id.to_string()),
            next_project.map(|id| id.to_string()),
            i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
            req.agent_id.to_string(),
            i64::try_from(current.revision.as_u64()).unwrap_or(i64::MAX),
        ],
    )?;
    if changed != 1 {
        return Err(StoreError::RevisionConflict {
            current_revision: current.revision,
            expected_revision: req.expected_revision,
            command_id: Some(req.command_id),
        });
    }

    let committed = commit_event_and_receipt_tx(
        tx,
        config,
        now_ms,
        command_digest,
        TxCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            authority_generation: req.authority_generation,
            command_type: "RequestAgentReassignment",
            aggregate_type: "agent",
            aggregate_id: req.agent_id.as_uuid(),
            project_id: next_project,
            new_revision: next_rev,
            event_type: "AgentReassignmentRequested",
            event_payload: json!({
                "agent_id": req.agent_id,
                "new_organization_parent_id": next_parent,
                "target_mission_id": req.target_mission_id,
                "assignment_epoch": assignment_epoch,
                "drain_policy": req.drain_policy,
                "reconciling_action_ids": reconciling_action_ids,
                "reason": req.reason,
            }),
            sensitivity: Sensitivity::Project,
            receipt_state: ReceiptState::Accepted,
            result_ref: Some(format!("agent-reassignment:{}", req.agent_id)),
        },
    )?;

    let agent = read_agent_summary_conn(tx, req.agent_id)?;
    Ok(RequestAgentReassignmentResult {
        receipt: committed.receipt,
        agent,
        assignment_epoch,
        reconciling_action_ids,
        replayed: false,
    })
}

fn reassignment_role_version_conn(
    conn: &Connection,
    req: &RequestAgentReassignmentRequest,
    source_project_id: Option<ProjectId>,
    destination_project_id: Option<ProjectId>,
) -> Result<String, StoreError> {
    if let Some(role) = req
        .role_version_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        return Ok(role.to_owned());
    }
    if let Some(role) = crate::agent_role_projection::read_agent_role_binding(
        conn,
        req.agent_id,
        source_project_id,
    )? && (role.scope_kind == "global"
        || destination_project_id
            .is_some_and(|project| role.scope_owner_key == project.to_string()))
    {
        return Ok(role.registry_version_id);
    }

    // An unavailable pin is not evidence that the agent had no role. The existing
    // unassigned marker remains an absence of authority across later moves.
    let has_role_link: bool = conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM mission_assignments
             WHERE agent_id = ?1 AND state = 'active' AND role_version_id != 'role.unassigned@1'
         ) OR EXISTS(
             SELECT 1 FROM object_references
             WHERE owner_kind = 'agent' AND owner_id = ?1 AND source_field = 'bootstrap_role'
         )",
        [req.agent_id.to_string()],
        |row| row.get(0),
    )?;
    if has_role_link {
        return Err(StoreError::ContractViolation {
            reason: None,
            message: "La référence exacte du rôle déjà lié est indisponible dans les portées source et destination"
                .to_owned(),
        });
    }
    Ok("role.unassigned@1".to_owned())
}

fn compute_descendant_hierarchy_tx(
    conn: &Connection,
    root_agent_id: AgentId,
) -> Result<(usize, Vec<String>), StoreError> {
    let mut visited = HashSet::new();
    visited.insert(root_agent_id);
    let mut child_levels = Vec::new();
    let mut max_depth = 0_usize;
    let mut frontier: Vec<(AgentId, usize)> = Vec::new();

    let mut direct_stmt =
        conn.prepare("SELECT agent_id, level FROM agents WHERE organization_parent_id = ?1")?;
    let direct_rows: Vec<(String, String)> = direct_stmt
        .query_map([root_agent_id.to_string()], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    for (aid_str, lvl) in direct_rows {
        let cid: AgentId = aid_str.parse()?;
        if !visited.insert(cid) {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DependencyCycle),
                message: format!("cycle préexistant dans la descendance de {root_agent_id}"),
            });
        }
        child_levels.push(lvl);
        max_depth = max_depth.max(1);
        frontier.push((cid, 1));
    }

    while let Some((cur_id, cur_depth)) = frontier.pop() {
        let sub_rows: Vec<String> = direct_stmt
            .query_map([cur_id.to_string()], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        for sub_str in sub_rows {
            let sub_id: AgentId = sub_str.parse()?;
            if !visited.insert(sub_id) {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::DependencyCycle),
                    message: format!("cycle préexistant dans la descendance de {cur_id}"),
                });
            }
            let next_depth = cur_depth.saturating_add(1);
            max_depth = max_depth.max(next_depth);
            frontier.push((sub_id, next_depth));
        }
    }

    Ok((max_depth, child_levels))
}

fn baseline_reparent_check(snap: &ReparentCheckSnapshot) -> Result<(), StoreError> {
    if snap.agent.state == "retired" {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!("agent cible {} retiré et immuable", snap.agent.agent_id),
        });
    }
    let Some(parent) = snap.ancestor_chain.first() else {
        return Err(StoreError::NotFound(format!(
            "parent organisationnel {} introuvable",
            snap.new_parent_id
        )));
    };
    if parent.agent_id != snap.new_parent_id {
        return Err(StoreError::NotFound(format!(
            "parent organisationnel {} introuvable",
            snap.new_parent_id
        )));
    }
    if parent.level == "N" {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "impossible de rattacher un descendant sous un agent N".to_owned(),
        });
    }
    let tier_ancestors = tier_ancestors_for_reparent(snap);
    let self_rank = agent_level_rank(&snap.agent.level)?;
    let mut prev_rank = self_rank;
    for anc in &snap.ancestor_chain {
        if anc.agent_id == snap.agent.agent_id {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DependencyCycle),
                message: "cycle détecté dans la chaîne organisationnelle".to_owned(),
            });
        }
        if anc.state == "retired" {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: format!("parent organisationnel {} retiré", anc.agent_id),
            });
        }
    }
    for anc in tier_ancestors {
        let anc_rank = agent_level_rank(&anc.level)?;
        if anc_rank <= prev_rank {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!(
                    "hiérarchie invalide : parent '{}' ({}) doit être strictement supérieur",
                    anc.agent_id, anc.level
                ),
            });
        }
        prev_rank = anc_rank;
    }
    if tier_ancestors
        .len()
        .saturating_add(1)
        .saturating_add(snap.descendant_max_depth)
        > 3
    {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "profondeur hiérarchique maximale de 3 niveaux dépassée".to_owned(),
        });
    }
    for child_lvl in &snap.child_levels {
        if agent_level_rank(child_lvl)? >= self_rank {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!(
                    "hiérarchie invalide : enfant ({child_lvl}) doit être inférieur à ({})",
                    snap.agent.level
                ),
            });
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique RequestInterruption couvrant les cibles Invocation et Mission"
)]
fn tx_request_interruption(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    req: &RequestInterruptionRequest,
    command_digest: Sha256Digest,
) -> Result<RequestInterruptionResult, StoreError> {
    if let Some(receipt) = check_command_replay_tx(
        tx,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        command_digest,
    )? {
        let rev = receipt.new_revision;
        let observed_state = read_interruption_observation(tx, &receipt)?;
        return Ok(RequestInterruptionResult {
            receipt,
            target: req.target,
            observed_state,
            new_revision: rev,
            replayed: true,
        });
    }

    let (observed_state, current_rev, aggregate_type, aggregate_id, project_id) = match req.target {
        InterruptionTarget::Invocation(inv_id) => {
            let row: Option<(String, i64, Option<String>)> = tx
                .query_row(
                    "SELECT i.state, i.revision, a.project_id
                       FROM invocations i
                       JOIN agents a ON a.agent_id = i.agent_id
                      WHERE i.invocation_id = ?1",
                    [inv_id.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((state, rev, proj)) = row else {
                return Err(StoreError::NotFound(format!(
                    "invocation {inv_id} introuvable"
                )));
            };
            if matches!(state.as_str(), "completed" | "failed" | "cancelled") {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::TerminalImmutable),
                    message: format!("invocation {inv_id} déjà terminale ({state})"),
                });
            }
            let project_id = proj.map(|s| s.parse::<ProjectId>()).transpose()?;
            (
                state,
                Revision::new(u64::try_from(rev).unwrap_or(0)),
                "invocation",
                inv_id.as_uuid(),
                project_id,
            )
        }
        InterruptionTarget::Mission(mission_id) => {
            let mission = read_mission_conn(tx, mission_id)?;
            if matches!(mission.state.as_str(), "succeeded" | "failed" | "cancelled") {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::TerminalImmutable),
                    message: format!("mission {mission_id} déjà terminale ({})", mission.state),
                });
            }
            (
                mission.state,
                mission.revision,
                "mission",
                mission_id.as_uuid(),
                Some(mission.project_id),
            )
        }
    };

    if current_rev != req.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: current_rev,
            expected_revision: req.expected_revision,
            command_id: Some(req.command_id),
        });
    }

    let next_rev = Revision::new(current_rev.as_u64().saturating_add(1));
    if let InterruptionTarget::Invocation(invocation) = req.target {
        tx.execute("UPDATE conversation_turns SET cancel_requested=1 WHERE invocation_id=?1 AND state IN ('queued','running')",[invocation.to_string()])?;
    }
    match req.target {
        InterruptionTarget::Invocation(inv_id) => {
            tx.execute(
                "UPDATE invocations SET revision = ?1 WHERE invocation_id = ?2",
                params![
                    i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
                    inv_id.to_string(),
                ],
            )?;
        }
        InterruptionTarget::Mission(mission_id) => {
            tx.execute(
                "UPDATE missions SET revision = ?1 WHERE mission_id = ?2",
                params![
                    i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
                    mission_id.to_string(),
                ],
            )?;
        }
    }

    let committed = commit_event_and_receipt_tx(
        tx,
        config,
        now_ms,
        command_digest,
        TxCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            authority_generation: req.authority_generation,
            command_type: "RequestInterruption",
            aggregate_type,
            aggregate_id,
            project_id,
            new_revision: next_rev,
            event_type: "InterruptionRequested",
            event_payload: json!({
                "target": req.target,
                "observed_state": observed_state,
                "reason": req.reason,
            }),
            sensitivity: Sensitivity::Project,
            receipt_state: ReceiptState::Accepted,
            result_ref: Some(format!("interruption:{aggregate_type}:{aggregate_id}")),
        },
    )?;

    Ok(RequestInterruptionResult {
        receipt: committed.receipt,
        target: req.target,
        observed_state,
        new_revision: next_rev,
        replayed: false,
    })
}

fn read_interruption_observation(
    conn: &Connection,
    receipt: &CommandReceipt,
) -> Result<String, StoreError> {
    let seq = i64::try_from(receipt.event_cursor.sequence.as_u64())
        .map_err(|_| StoreError::InvariantViolation("séquence hors limites".to_owned()))?;
    let state: Option<String> = conn
        .query_row(
            "SELECT json_extract(payload_json, '$.observed_state') FROM events
             WHERE stream_id=?1 AND sequence=?2 AND command_id=?3
               AND aggregate_id=?4 AND event_type='InterruptionRequested'
               AND payload_state='full' AND json_type(payload_json,'$.observed_state')='text'",
            params![
                receipt.event_cursor.stream_id.to_string(),
                seq,
                receipt.command_id.to_string(),
                receipt.aggregate_id.to_string(),
            ],
            |row| row.get(0),
        )
        .optional()?;
    state.ok_or_else(|| {
        StoreError::EvidenceUnavailable("observation d’interruption absente".to_owned())
    })
}

fn read_conversation_conn(
    conn: &Connection,
    conversation_id: Uuid,
) -> Result<ConversationRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT c.conversation_id, c.project_id, c.mission_id, c.subject_kind, c.subject_id,
                    c.title, c.participants_json, c.state, c.revision, c.created_at_ms, c.updated_at_ms,
                    COALESCE(
                        (
                            SELECT substr(m.body_text, 1, 160)
                              FROM conversation_messages m
                             WHERE m.conversation_id = c.conversation_id
                             ORDER BY m.created_at_ms DESC, m.rowid DESC
                             LIMIT 1
                        ),
                        ''
                    ) AS last_message_preview
               FROM conversations c
              WHERE c.conversation_id = ?1",
            [conversation_id.to_string()],
            map_conversation_row,
        )
        .optional()?;
    row.ok_or_else(|| StoreError::NotFound(format!("conversation {conversation_id} introuvable")))
}

fn read_conversation_detail_conn(
    conn: &Connection,
    query: &GetConversationQuery,
) -> Result<ConversationDetail, StoreError> {
    let conversation = read_conversation_conn(conn, query.conversation_id)?;
    let limit = bounded_limit(query.limit, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT);
    let offset = i64::from(query.offset.unwrap_or(0));
    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM conversation_messages WHERE conversation_id = ?1",
        [query.conversation_id.to_string()],
        |r| r.get(0),
    )?;
    let mut stmt = conn.prepare(
        "SELECT message_id, conversation_id, sender_principal_id, recipient_agent_id,
                audience, body_text, attachments_json, visible_to_n2, needs_processing,
                scheduled_invocation_id, causation_event_id, command_receipt_id, created_at_ms
           FROM conversation_messages
          WHERE conversation_id = ?1
          ORDER BY created_at_ms ASC, message_id ASC
          LIMIT ?2 OFFSET ?3",
    )?;
    let messages = stmt
        .query_map(
            params![query.conversation_id.to_string(), limit, offset],
            map_message_row,
        )?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    let next_offset = compute_next_offset(offset, messages.len(), total);
    let ids = messages
        .iter()
        .map(|message| message.message_id)
        .collect::<Vec<_>>();
    let assistant_turns = crate::conversation_turns::read_turns(conn, query.conversation_id, &ids)?;
    Ok(ConversationDetail {
        assistant_turns,
        conversation,
        messages,
        total_messages: u64::try_from(total).unwrap_or(0),
        next_offset,
    })
}

fn list_conversations_conn(
    conn: &Connection,
    query: &ListConversationsQuery,
) -> Result<ConversationPage, StoreError> {
    let limit = bounded_limit(query.limit, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT);
    let offset = i64::from(query.offset.unwrap_or(0));
    let proj = query.project_id.map(|id| id.to_string());
    let miss = query.mission_id.map(|id| id.to_string());
    let subj = query.subject_kind.map(ConversationSubjectKind::as_str);

    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM conversations
          WHERE (?1 IS NULL OR project_id = ?1)
            AND (?2 IS NULL OR mission_id = ?2)
            AND (?3 IS NULL OR subject_kind = ?3)
            AND (?4 IS NULL OR state = ?4)",
        params![proj, miss, subj, query.state],
        |r| r.get(0),
    )?;
    let mut stmt = conn.prepare(
        "SELECT c.conversation_id, c.project_id, c.mission_id, c.subject_kind, c.subject_id,
                c.title, c.participants_json, c.state, c.revision, c.created_at_ms, c.updated_at_ms,
                COALESCE(
                    (
                        SELECT substr(m.body_text, 1, 160)
                          FROM conversation_messages m
                         WHERE m.conversation_id = c.conversation_id
                         ORDER BY m.created_at_ms DESC, m.rowid DESC
                         LIMIT 1
                    ),
                    ''
                ) AS last_message_preview
           FROM conversations c
          WHERE (?1 IS NULL OR c.project_id = ?1)
            AND (?2 IS NULL OR c.mission_id = ?2)
            AND (?3 IS NULL OR c.subject_kind = ?3)
            AND (?4 IS NULL OR c.state = ?4)
          ORDER BY c.updated_at_ms DESC, c.conversation_id ASC
          LIMIT ?5 OFFSET ?6",
    )?;
    let items = stmt
        .query_map(
            params![proj, miss, subj, query.state, limit, offset],
            map_conversation_row,
        )?
        .collect::<Result<Vec<_>, _>>()?;
    let next_offset = compute_next_offset(offset, items.len(), total);
    Ok(ConversationPage {
        items,
        total: u64::try_from(total).unwrap_or(0),
        next_offset,
    })
}

fn search_conversations_conn(
    conn: &Connection,
    query: &SearchConversationsQuery,
) -> Result<ConversationSearchPage, StoreError> {
    let limit = bounded_limit(query.limit, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT);
    let offset = i64::from(query.offset.unwrap_or(0));
    let pattern = format!("%{}%", escape_like(query.term.trim()));
    let proj = query.project_id.map(|id| id.to_string());
    let miss = query.mission_id.map(|id| id.to_string());

    let total: i64 = conn.query_row(
        "SELECT COUNT(*)
           FROM conversations c
           LEFT JOIN conversation_messages m ON m.conversation_id = c.conversation_id
          WHERE (?1 IS NULL OR c.project_id = ?1)
            AND (?2 IS NULL OR c.mission_id = ?2)
            AND (c.title LIKE ?3 ESCAPE '\\' OR COALESCE(m.body_text, '') LIKE ?3 ESCAPE '\\')",
        params![proj, miss, pattern],
        |r| r.get(0),
    )?;

    let mut stmt = conn.prepare(
        "SELECT c.conversation_id, m.message_id
           FROM conversations c
           LEFT JOIN conversation_messages m ON m.conversation_id = c.conversation_id
          WHERE (?1 IS NULL OR c.project_id = ?1)
            AND (?2 IS NULL OR c.mission_id = ?2)
            AND (c.title LIKE ?3 ESCAPE '\\' OR COALESCE(m.body_text, '') LIKE ?3 ESCAPE '\\')
          ORDER BY COALESCE(m.created_at_ms, c.updated_at_ms) DESC, c.conversation_id ASC
          LIMIT ?4 OFFSET ?5",
    )?;
    let pairs: Vec<(String, Option<String>)> = stmt
        .query_map(params![proj, miss, pattern, limit, offset], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut hits = Vec::with_capacity(pairs.len());
    for (conv_str, msg_opt) in pairs {
        let conv_id = parse_uuid(&conv_str)?;
        let conversation = read_conversation_conn(conn, conv_id)?;
        let matched_message = match msg_opt {
            Some(msg_str) => Some(read_message_conn(conn, parse_uuid(&msg_str)?)?),
            None => None,
        };
        hits.push(ConversationSearchHit {
            conversation,
            matched_message,
        });
    }
    let next_offset = compute_next_offset(offset, hits.len(), total);
    Ok(ConversationSearchPage {
        hits,
        total: u64::try_from(total).unwrap_or(0),
        next_offset,
    })
}

fn read_message_conn(
    conn: &Connection,
    message_id: Uuid,
) -> Result<ConversationMessageRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT message_id, conversation_id, sender_principal_id, recipient_agent_id,
                    audience, body_text, attachments_json, visible_to_n2, needs_processing,
                    scheduled_invocation_id, causation_event_id, command_receipt_id, created_at_ms
               FROM conversation_messages
              WHERE message_id = ?1",
            [message_id.to_string()],
            map_message_row,
        )
        .optional()?;
    match row {
        Some(Ok(msg)) => Ok(msg),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!(
            "message {message_id} introuvable"
        ))),
    }
}

pub(crate) fn read_goal_conn(conn: &Connection, goal_id: GoalId) -> Result<GoalRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT goal_id, project_id, owner_kind, owner_user_id, owner_agent_id,
                    owner_epoch, completion_policy, state, definition_ref, revision, created_at_ms
               FROM goals
              WHERE goal_id = ?1",
            [goal_id.to_string()],
            map_goal_row,
        )
        .optional()?;
    match row {
        Some(Ok(goal)) => Ok(goal),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!("goal {goal_id} introuvable"))),
    }
}

fn list_goals_conn(conn: &Connection, query: &ListGoalsQuery) -> Result<GoalPage, StoreError> {
    let limit = bounded_limit(query.limit, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT);
    let offset = i64::from(query.offset.unwrap_or(0));
    let proj = query.project_id.map(|id| id.to_string());
    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM goals
          WHERE (?1 IS NULL OR project_id = ?1)
            AND (?2 IS NULL OR state = ?2)
            AND (?3 IS NULL OR owner_kind = ?3)",
        params![proj, query.state, query.owner_kind],
        |r| r.get(0),
    )?;
    let mut stmt = conn.prepare(
        "SELECT goal_id, project_id, owner_kind, owner_user_id, owner_agent_id,
                owner_epoch, completion_policy, state, definition_ref, revision, created_at_ms
           FROM goals
          WHERE (?1 IS NULL OR project_id = ?1)
            AND (?2 IS NULL OR state = ?2)
            AND (?3 IS NULL OR owner_kind = ?3)
          ORDER BY created_at_ms DESC, goal_id ASC
          LIMIT ?4 OFFSET ?5",
    )?;
    let items = stmt
        .query_map(
            params![proj, query.state, query.owner_kind, limit, offset],
            map_goal_row,
        )?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    let next_offset = compute_next_offset(offset, items.len(), total);
    Ok(GoalPage {
        items,
        total: u64::try_from(total).unwrap_or(0),
        next_offset,
    })
}

pub(crate) fn read_mission_conn(
    conn: &Connection,
    mission_id: MissionId,
) -> Result<MissionRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT mission_id, goal_id, project_id, owner_kind, owner_user_id,
                    owner_agent_id, completion_policy, leader_agent_id, worktree_id, state, revision
               FROM missions
              WHERE mission_id = ?1",
            [mission_id.to_string()],
            map_mission_row,
        )
        .optional()?;
    match row {
        Some(Ok(mission)) => Ok(mission),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!(
            "mission {mission_id} introuvable"
        ))),
    }
}

fn list_missions_conn(
    conn: &Connection,
    query: &ListMissionsQuery,
) -> Result<MissionPage, StoreError> {
    let limit = bounded_limit(query.limit, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT);
    let offset = i64::from(query.offset.unwrap_or(0));
    let proj = query.project_id.map(|id| id.to_string());
    let goal = query.goal_id.map(|id| id.to_string());
    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM missions
          WHERE (?1 IS NULL OR project_id = ?1)
            AND (?2 IS NULL OR goal_id = ?2)
            AND (?3 IS NULL OR state = ?3)",
        params![proj, goal, query.state],
        |r| r.get(0),
    )?;
    let mut stmt = conn.prepare(
        "SELECT mission_id, goal_id, project_id, owner_kind, owner_user_id,
                owner_agent_id, completion_policy, leader_agent_id, worktree_id, state, revision
           FROM missions
          WHERE (?1 IS NULL OR project_id = ?1)
            AND (?2 IS NULL OR goal_id = ?2)
            AND (?3 IS NULL OR state = ?3)
          ORDER BY mission_id ASC
          LIMIT ?4 OFFSET ?5",
    )?;
    let items = stmt
        .query_map(
            params![proj, goal, query.state, limit, offset],
            map_mission_row,
        )?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    let next_offset = compute_next_offset(offset, items.len(), total);
    Ok(MissionPage {
        items,
        total: u64::try_from(total).unwrap_or(0),
        next_offset,
    })
}

fn read_agent_summary_conn(
    conn: &Connection,
    agent_id: AgentId,
) -> Result<AgentSummaryRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT a.agent_id, a.level, a.organization_parent_id, a.created_by_agent_id,
                    a.project_id, a.state, a.revision, s.session_id
               FROM agents a
               LEFT JOIN sessions s ON s.agent_id = a.agent_id AND s.state = 'open'
              WHERE a.agent_id = ?1",
            [agent_id.to_string()],
            |row| map_agent_row(conn, row),
        )
        .optional()?;
    match row {
        Some(Ok(agent)) => Ok(agent),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!(
            "agent {agent_id} introuvable"
        ))),
    }
}

fn list_agents_conn(conn: &Connection, query: &ListAgentsQuery) -> Result<AgentPage, StoreError> {
    let limit = bounded_limit(query.limit, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT);
    let offset = i64::from(query.offset.unwrap_or(0));
    let proj = query.project_id.map(|id| id.to_string());
    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM agents
          WHERE (?1 IS NULL OR project_id = ?1)
            AND (?2 IS NULL OR level = ?2)
            AND (?3 IS NULL OR state = ?3)",
        params![proj, query.level, query.state],
        |r| r.get(0),
    )?;
    let mut stmt = conn.prepare(
        "SELECT a.agent_id, a.level, a.organization_parent_id, a.created_by_agent_id,
                a.project_id, a.state, a.revision, s.session_id
           FROM agents a
           LEFT JOIN sessions s ON s.agent_id = a.agent_id AND s.state = 'open'
          WHERE (?1 IS NULL OR a.project_id = ?1)
            AND (?2 IS NULL OR a.level = ?2)
            AND (?3 IS NULL OR a.state = ?3)
          ORDER BY a.level DESC, a.agent_id ASC
          LIMIT ?4 OFFSET ?5",
    )?;
    let items = stmt
        .query_map(
            params![proj, query.level, query.state, limit, offset],
            |row| map_agent_row(conn, row),
        )?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    let next_offset = compute_next_offset(offset, items.len(), total);
    Ok(AgentPage {
        items,
        total: u64::try_from(total).unwrap_or(0),
        next_offset,
    })
}

fn list_in_flight_agent_actions_conn(
    conn: &Connection,
    agent_id: AgentId,
) -> Result<Vec<ActionId>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT a.action_id
           FROM actions a
           JOIN invocations i ON i.invocation_id = a.invocation_id
          WHERE i.agent_id = ?1
            AND a.state IN ('dispatching', 'in_flight', 'outcome_unknown')
          ORDER BY a.created_at_ms ASC, a.action_id ASC",
    )?;
    let raw: Vec<String> = stmt
        .query_map([agent_id.to_string()], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    raw.into_iter()
        .map(|s| s.parse::<ActionId>().map_err(StoreError::from))
        .collect()
}

fn latest_assignment_epoch_conn(
    conn: &Connection,
    agent_id: AgentId,
) -> Result<Option<u64>, StoreError> {
    let val: Option<i64> = conn.query_row(
        "SELECT MAX(assignment_epoch) FROM mission_assignments WHERE agent_id = ?1",
        [agent_id.to_string()],
        |r| r.get(0),
    )?;
    Ok(val.map(|v| u64::try_from(v).unwrap_or(0)))
}

fn map_conversation_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ConversationRecord> {
    let id_str: String = row.get(0)?;
    let proj_opt: Option<String> = row.get(1)?;
    let miss_opt: Option<String> = row.get(2)?;
    let subj_str: String = row.get(3)?;
    let participants_json: String = row.get(6)?;
    let rev: i64 = row.get(8)?;
    let created: i64 = row.get(9)?;
    let updated: i64 = row.get(10)?;

    let conversation_id = Uuid::parse_str(&id_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let project_id = proj_opt
        .map(|s| s.parse::<ProjectId>())
        .transpose()
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e))
        })?;
    let mission_id = miss_opt
        .map(|s| s.parse::<MissionId>())
        .transpose()
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
        })?;
    let subject_kind = ConversationSubjectKind::parse(&subj_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let participants: Vec<String> = serde_json::from_str(&participants_json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(6, rusqlite::types::Type::Text, Box::new(e))
    })?;

    Ok(ConversationRecord {
        last_message_preview: row.get(11)?,
        conversation_id,
        project_id,
        mission_id,
        subject_kind,
        subject_id: row.get(4)?,
        title: row.get(5)?,
        participants,
        state: row.get(7)?,
        revision: Revision::new(u64::try_from(rev).unwrap_or(0)),
        created_at_ms: TimestampMs::new(created),
        updated_at_ms: TimestampMs::new(updated),
    })
}

fn map_message_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<ConversationMessageRecord, StoreError>> {
    let msg_id: String = row.get(0)?;
    let conv_id: String = row.get(1)?;
    let sender: String = row.get(2)?;
    let recipient: Option<String> = row.get(3)?;
    let audience: String = row.get(4)?;
    let body_text: String = row.get(5)?;
    let attachments_json: String = row.get(6)?;
    let visible: i64 = row.get(7)?;
    let needs: i64 = row.get(8)?;
    let sched_inv: Option<String> = row.get(9)?;
    let cause_ev: Option<String> = row.get(10)?;
    let receipt: Option<String> = row.get(11)?;
    let created: i64 = row.get(12)?;

    Ok((|| -> Result<ConversationMessageRecord, StoreError> {
        Ok(ConversationMessageRecord {
            message_id: parse_uuid(&msg_id)?,
            conversation_id: parse_uuid(&conv_id)?,
            sender_principal_id: sender,
            recipient_agent_id: recipient.map(|s| s.parse::<AgentId>()).transpose()?,
            audience: MessageAudience::parse(&audience)?,
            body_text,
            attachments: serde_json::from_str(&attachments_json)?,
            visible_to_n2: visible != 0,
            needs_processing: needs != 0,
            scheduled_invocation_id: sched_inv.map(|s| s.parse::<InvocationId>()).transpose()?,
            causation_event_id: cause_ev.as_deref().map(parse_uuid).transpose()?,
            command_receipt_id: receipt.map(|s| s.parse::<ReceiptId>()).transpose()?,
            created_at_ms: TimestampMs::new(created),
        })
    })())
}

fn map_goal_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<GoalRecord, StoreError>> {
    let goal_id: String = row.get(0)?;
    let project_id: String = row.get(1)?;
    let owner_kind: String = row.get(2)?;
    let owner_user_id: Option<String> = row.get(3)?;
    let owner_agent_id: Option<String> = row.get(4)?;
    let owner_epoch: i64 = row.get(5)?;
    let policy: String = row.get(6)?;
    let state: String = row.get(7)?;
    let definition_ref: String = row.get(8)?;
    let revision: i64 = row.get(9)?;
    let created: i64 = row.get(10)?;

    Ok((|| -> Result<GoalRecord, StoreError> {
        Ok(GoalRecord {
            goal_id: goal_id.parse()?,
            project_id: project_id.parse()?,
            owner_kind,
            owner_user_id,
            owner_agent_id: owner_agent_id.map(|s| s.parse::<AgentId>()).transpose()?,
            owner_epoch: u64::try_from(owner_epoch).unwrap_or(0),
            completion_policy: CompletionPolicy::parse(&policy)?,
            state,
            definition_ref,
            revision: Revision::new(u64::try_from(revision).unwrap_or(0)),
            created_at_ms: TimestampMs::new(created),
        })
    })())
}

fn map_mission_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<MissionRecord, StoreError>> {
    let mission_id: String = row.get(0)?;
    let goal_id: Option<String> = row.get(1)?;
    let project_id: String = row.get(2)?;
    let owner_kind: String = row.get(3)?;
    let owner_user_id: Option<String> = row.get(4)?;
    let owner_agent_id: Option<String> = row.get(5)?;
    let policy: String = row.get(6)?;
    let leader: Option<String> = row.get(7)?;
    let worktree: Option<String> = row.get(8)?;
    let state: String = row.get(9)?;
    let revision: i64 = row.get(10)?;

    Ok((|| -> Result<MissionRecord, StoreError> {
        Ok(MissionRecord {
            mission_id: mission_id.parse()?,
            goal_id: goal_id.map(|s| s.parse::<GoalId>()).transpose()?,
            project_id: project_id.parse()?,
            owner_kind,
            owner_user_id,
            owner_agent_id: owner_agent_id.map(|s| s.parse::<AgentId>()).transpose()?,
            completion_policy: CompletionPolicy::parse(&policy)?,
            leader_agent_id: leader.map(|s| s.parse::<AgentId>()).transpose()?,
            worktree_id: worktree.map(|s| s.parse::<WorktreeId>()).transpose()?,
            state,
            revision: Revision::new(u64::try_from(revision).unwrap_or(0)),
        })
    })())
}

fn map_agent_row(
    conn: &Connection,
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<AgentSummaryRecord, StoreError>> {
    let agent_id: String = row.get(0)?;
    let level: String = row.get(1)?;
    let parent: Option<String> = row.get(2)?;
    let creator: Option<String> = row.get(3)?;
    let project: Option<String> = row.get(4)?;
    let state: String = row.get(5)?;
    let revision: i64 = row.get(6)?;
    let session_id: Option<String> = row.get(7)?;

    Ok((|| -> Result<AgentSummaryRecord, StoreError> {
        let agent_id: AgentId = agent_id.parse()?;
        let project_id: Option<ProjectId> = project.map(|s| s.parse()).transpose()?;
        let (governance, global_governance) =
            crate::agent_governance::read_agent_governance(conn, agent_id, project_id)?;
        let role_version_id =
            crate::agent_role_projection::read_agent_role_version(conn, agent_id, project_id)?;
        Ok(AgentSummaryRecord {
            role_version_id,
            governance,
            global_governance,
            agent_id,
            level,
            organization_parent_id: parent.map(|s| s.parse::<AgentId>()).transpose()?,
            created_by_agent_id: creator.map(|s| s.parse::<AgentId>()).transpose()?,
            project_id,
            state,
            revision: Revision::new(u64::try_from(revision).unwrap_or(0)),
            open_session_id: session_id,
        })
    })())
}

// ============================================================================
// Helpers internes partagés par les modules Wave 2D (reçus, événements, CAS)
// ============================================================================

/// Vérifie la lignée d'autorité, le mode d'écriture du daemon et un éventuel rejeu idempotent.
pub(crate) fn check_command_replay_tx(
    tx: &Transaction<'_>,
    actor_id: &ActorId,
    command_id: CommandId,
    authority_generation: AuthorityGeneration,
    command_digest: Sha256Digest,
) -> Result<Option<CommandReceipt>, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    ensure_command_write_mode(&daemon)?;
    if authority_generation != daemon.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: daemon.authority_generation,
            actual: authority_generation,
            command_id: Some(command_id),
        });
    }
    let existing: Option<(String, String, String, Option<String>)> = tx
        .query_row(
            "SELECT receipt_id, command_digest, response_state, response_json
               FROM command_receipts
              WHERE actor_id = ?1 AND command_id = ?2",
            params![actor_id.as_str(), command_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((receipt_id_str, stored_digest, response_state, response_json)) = existing else {
        return Ok(None);
    };
    if stored_digest != command_digest.as_prefixed_str() {
        return Err(StoreError::IdempotencyConflict { command_id });
    }
    if response_state == "tombstone" {
        return Err(StoreError::IdempotencyWindowExpired {
            command_id,
            receipt_id: receipt_id_str.parse()?,
        });
    }
    let json_str = response_json
        .ok_or_else(|| StoreError::InvariantViolation("reçu full sans response_json".to_owned()))?;
    let receipt: CommandReceipt = serde_json::from_str(&json_str)?;
    Ok(Some(receipt))
}

/// Vérifie en lecture seule un rejeu idempotent avant toute écriture CAS hors transaction.
pub(crate) fn check_command_replay_conn(
    conn: &Connection,
    actor_id: &ActorId,
    command_id: CommandId,
    authority_generation: AuthorityGeneration,
    command_digest: Sha256Digest,
) -> Result<Option<CommandReceipt>, StoreError> {
    let daemon = crate::commands::read_daemon_state_conn(conn)?;
    ensure_command_write_mode(&daemon)?;
    if authority_generation != daemon.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: daemon.authority_generation,
            actual: authority_generation,
            command_id: Some(command_id),
        });
    }
    let existing: Option<(String, String, String, Option<String>)> = conn
        .query_row(
            "SELECT receipt_id, command_digest, response_state, response_json
               FROM command_receipts
              WHERE actor_id = ?1 AND command_id = ?2",
            params![actor_id.as_str(), command_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((receipt_id_str, stored_digest, response_state, response_json)) = existing else {
        return Ok(None);
    };
    if stored_digest != command_digest.as_prefixed_str() {
        return Err(StoreError::IdempotencyConflict { command_id });
    }
    if response_state == "tombstone" {
        return Err(StoreError::IdempotencyWindowExpired {
            command_id,
            receipt_id: receipt_id_str.parse()?,
        });
    }
    let json_str = response_json
        .ok_or_else(|| StoreError::InvariantViolation("reçu full sans response_json".to_owned()))?;
    let receipt: CommandReceipt = serde_json::from_str(&json_str)?;
    Ok(Some(receipt))
}

/// Insère atomiquement l'événement métier et le reçu de commande (`command_receipts` + `events`).
#[expect(
    clippy::too_many_lines,
    reason = "Insertion atomique unifiée de l'événement et du reçu de commande avec contrôle de lignée"
)]
pub(crate) fn commit_event_and_receipt_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    command_digest: Sha256Digest,
    meta: TxCommandMeta<'_>,
) -> Result<CommittedEventReceipt, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    if meta.authority_generation != daemon.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: daemon.authority_generation,
            actual: meta.authority_generation,
            command_id: Some(meta.command_id),
        });
    }
    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());
    let event_id = config.id_generator.new_uuid();
    let payload_hash = canonical_sha256(&meta.event_payload)?.as_prefixed_str();
    let payload_json = serde_json::to_string(&meta.event_payload)?;
    let sensitivity_str = match meta.sensitivity {
        Sensitivity::Public => "public",
        Sensitivity::Confidential => "confidential",
        Sensitivity::Restricted => "restricted",
        _ => "project",
    };
    let rev_i64 = i64::try_from(meta.new_revision.as_u64().max(1)).unwrap_or(i64::MAX);
    let event_ordinal: i64 = tx.query_row(
        "SELECT COALESCE(MAX(event_ordinal) + 1, 0)
           FROM events
          WHERE aggregate_type = ?1 AND aggregate_id = ?2 AND aggregate_revision = ?3",
        params![meta.aggregate_type, meta.aggregate_id.to_string(), rev_i64],
        |r| r.get(0),
    )?;

    tx.execute(
        "INSERT INTO events(
            event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision,
            event_ordinal, event_type, schema_version, project_id, actor_ref, actor_id,
            occurred_at_ms, recorded_at_ms, payload_json, payload_state, payload_hash,
            sensitivity, command_actor_id, command_id, causation_kind, causation_id,
            causation_receipt_id, correlation_id
         ) VALUES(
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?9, ?9,
            ?10, ?10, ?11, 'full', ?12, ?13, ?9, ?14, 'command', ?15, ?15, ?16
         )",
        params![
            event_id.to_string(),
            daemon.stream_id.to_string(),
            meta.aggregate_type,
            meta.aggregate_id.to_string(),
            rev_i64,
            event_ordinal,
            meta.event_type,
            meta.project_id.map(|id| id.to_string()),
            meta.actor_id.as_str(),
            now_ms.as_i64(),
            payload_json,
            payload_hash,
            sensitivity_str,
            meta.command_id.to_string(),
            receipt_id.to_string(),
            meta.request_id.to_string(),
        ],
    )?;
    let event_seq_raw = tx.last_insert_rowid();
    let event_sequence = Sequence::new(u64::try_from(event_seq_raw).unwrap_or(0));

    let receipt = CommandReceipt {
        receipt_id,
        command_id: meta.command_id,
        accepted_at: DateTime::<Utc>::from_timestamp_millis(now_ms.as_i64())
            .unwrap_or(DateTime::UNIX_EPOCH),
        aggregate_id: meta.aggregate_id,
        new_revision: meta.new_revision,
        operation_id: None,
        state: meta.receipt_state,
        event_cursor: EventCursor::new(daemon.stream_id, event_sequence),
        result_ref: meta.result_ref,
    };
    let receipt_json = serde_json::to_string(&receipt)?;
    let state_str = match meta.receipt_state {
        ReceiptState::Accepted => "accepted",
        ReceiptState::Blocked => "blocked",
        ReceiptState::Rejected => "rejected",
        _ => "completed",
    };
    let retention_days = config.default_receipt_retention_days.max(1);
    let retained_until_ms = now_ms
        .as_i64()
        .saturating_add(i64::from(retention_days).saturating_mul(86_400_000));

    tx.execute(
        "INSERT INTO command_receipts(
            actor_id, command_id, authority_generation, receipt_id, request_id,
            command_type, command_digest, aggregate_id, state, response_state,
            response_json, response_retained_until_ms, first_event_seq, last_event_seq,
            committed_at_ms
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'full', ?10, ?11, ?12, ?12, ?13)",
        params![
            meta.actor_id.as_str(),
            meta.command_id.to_string(),
            daemon.authority_generation.to_string(),
            receipt_id.to_string(),
            meta.request_id.to_string(),
            meta.command_type,
            command_digest.as_prefixed_str(),
            meta.aggregate_id.to_string(),
            state_str,
            receipt_json,
            retained_until_ms,
            event_seq_raw,
            now_ms.as_i64(),
        ],
    )?;

    Ok(CommittedEventReceipt { receipt, event_id })
}

fn tier_ancestors_for_reparent(
    snap: &ReparentCheckSnapshot,
) -> &[crate::decisions::HierarchyAgentSnapshot] {
    let Some((last, prefix)) = snap.ancestor_chain.split_last() else {
        return snap.ancestor_chain.as_slice();
    };
    if last.level != "N+2" || last.project_id.is_some() || last.organization_parent_id.is_some() {
        return snap.ancestor_chain.as_slice();
    }
    let caps_project_n2 = match prefix.last() {
        Some(prev) => prev.level == "N+2" && prev.project_id.is_some(),
        None => snap.agent.level == "N+2" && snap.agent.project_id.is_some(),
    };
    if caps_project_n2 {
        prefix
    } else {
        snap.ancestor_chain.as_slice()
    }
}

fn agent_level_rank(level: &str) -> Result<u8, StoreError> {
    match level {
        "N" => Ok(0),
        "N+1" => Ok(1),
        "N+2" => Ok(2),
        other => Err(StoreError::InvariantViolation(format!(
            "niveau d'agent inconnu : '{other}'"
        ))),
    }
}

/// Calcule le digest canonique d'idempotence d'une commande en incluant `command_type`
/// et en excluant `request_id` (corrélation de transport propre à chaque tentative).
pub(crate) fn compute_request_command_digest<T: Serialize>(
    command_type: &str,
    req: &T,
) -> Result<Sha256Digest, StoreError> {
    let mut val = serde_json::to_value(req)?;
    if let Value::Object(ref mut map) = val {
        map.remove("request_id");
    }
    Ok(canonical_sha256(&json!({
        "command_type": command_type,
        "request": val,
    }))?)
}

/// Objet CAS préparé sur disque sous pin, en attente de publication atomique dans la transaction writer.
#[derive(Debug, Clone)]
pub(crate) struct StagedCasObject {
    pub(crate) handle: PreparedObjectHandle,
    pub(crate) owner_kind: String,
    pub(crate) owner_id: String,
    pub(crate) source_field: String,
}

/// Prépare et écrit sur disque un objet CAS sous pin SANS publier `object_references` avant la tx writer.
pub(crate) fn stage_cas_bytes(
    store: &UnleashStore,
    bytes: &[u8],
    media_type: &str,
    owner_kind: &str,
    owner_id: &str,
    source_field: &str,
) -> Result<StagedCasObject, StoreError> {
    let object_hash = Sha256Digest::from_bytes(bytes);
    let handle = store.prepare_object(PrepareObjectRequest {
        object_hash,
        byte_length: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        media_type: media_type.to_owned(),
        owner_kind: owner_kind.to_owned(),
        owner_id: owner_id.to_owned(),
    })?;
    if let Err(err) = store.write_prepared_object_bytes(&handle, bytes) {
        let _ = store.release_pin(&handle.pin_id);
        return Err(err);
    }
    if let Err(err) =
        verify_object_file_before_publish(store.config(), &handle.relative_path, handle.object_hash)
    {
        let _ = store.release_pin(&handle.pin_id);
        return Err(err);
    }
    Ok(StagedCasObject {
        handle,
        owner_kind: owner_kind.to_owned(),
        owner_id: owner_id.to_owned(),
        source_field: source_field.to_owned(),
    })
}

/// Publie atomiquement l'objet CAS préparé à l'intérieur de la transaction writer.
pub(crate) fn publish_staged_cas_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    staged: &StagedCasObject,
) -> Result<Sha256Digest, StoreError> {
    tx_publish_object_reference(
        tx,
        config.id_generator.as_ref(),
        now_ms,
        &PublishObjectReferenceRequest {
            pin_id: staged.handle.pin_id.clone(),
            object_hash: staged.handle.object_hash,
            object_generation: staged.handle.object_generation,
            owner_kind: staged.owner_kind.clone(),
            owner_id: staged.owner_id.clone(),
            source_field: staged.source_field.clone(),
        },
    )?;
    Ok(staged.handle.object_hash)
}

/// Libère un pin de préparation CAS lorsque la transaction writer a échoué ou rejoué un reçu existant.
pub(crate) fn release_staged_pin(store: &UnleashStore, staged: &StagedCasObject) {
    let _ = store.release_pin(&staged.handle.pin_id);
}

/// Vérifie qu'un principal existe et est actif, puis retourne son `principal_kind`.
pub(crate) fn require_active_principal_tx(
    tx: &Transaction<'_>,
    principal_id: &str,
) -> Result<String, StoreError> {
    let row: Option<(String, String)> = tx
        .query_row(
            "SELECT principal_kind, state FROM principals WHERE principal_id = ?1",
            [principal_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match row {
        Some((kind, state)) if state == "active" => Ok(kind),
        _ => Err(StoreError::Unauthorized(format!(
            "principal '{principal_id}' absent ou inactif"
        ))),
    }
}

/// Dérive un titre lisible (<= 80 caractères Unicode) sans troncature au milieu d'un mot.
fn derive_conversation_title(body_text: &str) -> String {
    const MAX_CHARS: usize = 80;
    let normalized = body_text.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() <= MAX_CHARS {
        return normalized;
    }
    let prefix: String = normalized.chars().take(MAX_CHARS - 1).collect();
    let trimmed = match prefix.rfind(' ') {
        Some(idx) if prefix[..idx].chars().count() >= 24 => &prefix[..idx],
        _ => prefix.as_str(),
    };
    let clean = trimmed.trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, ',' | ';' | ':' | '-' | '—' | '(' | '[')
    });
    format!("{clean}…")
}

/// Borne une limite de pagination entre 1 et `max_val`.
pub(crate) fn bounded_limit(limit: Option<u32>, default_val: u32, max_val: u32) -> i64 {
    i64::from(limit.unwrap_or(default_val).clamp(1, max_val))
}

/// Calcule le décalage suivant si des lignes restent à paginer.
pub(crate) fn compute_next_offset(offset: i64, page_len: usize, total: i64) -> Option<u32> {
    let advanced = offset.saturating_add(i64::try_from(page_len).unwrap_or(0));
    if advanced < total {
        u32::try_from(advanced).ok()
    } else {
        None
    }
}

/// Échappe les caractères jokers `SQLite` `LIKE` avec `\` comme caractère d'échappement.
pub(crate) fn escape_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out
}

/// Analyse un `UUID` stocké en base.
pub(crate) fn parse_uuid(raw: &str) -> Result<Uuid, StoreError> {
    Uuid::parse_str(raw)
        .map_err(|err| StoreError::InvariantViolation(format!("UUID invalide '{raw}': {err}")))
}

/// Extrait un `UUID` depuis une référence préfixée (ex: `"message:<uuid>"`).
pub(crate) fn parse_prefixed_uuid(raw: Option<&str>, prefix: &str) -> Result<Uuid, StoreError> {
    let text = raw.ok_or_else(|| {
        StoreError::InvariantViolation(format!("result_ref absent (attendu préfixe '{prefix}')"))
    })?;
    let rest = text.strip_prefix(prefix).ok_or_else(|| {
        StoreError::InvariantViolation(format!(
            "result_ref '{text}' ne commence pas par '{prefix}'"
        ))
    })?;
    parse_uuid(rest)
}
