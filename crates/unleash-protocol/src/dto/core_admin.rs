// SPDX-License-Identifier: Apache-2.0
//! DTOs fermés V1 pour le domaine cœur, administration, intégration Git et terminaux/processus
//! (13 opérations : 4 commandes, 9 requêtes).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use unleash_domain::{
    AgentId, DaemonMode, LeaseId, MissionId, OperationId, ProcessId, ProcessRunUuid, ProjectId,
    ReceiptId, Sha256Digest, TerminalId,
};

use crate::dto::{IsolationMode, ScopeKind};
use crate::{GitObjectId, OperationName};

/// Adoption explicite d'un espace dans la révision atomique `ReviseProject`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdoptWorkspacePayload {
    /// Racine locale absolue déjà déclarée dans la révision du projet.
    pub root_path: String,
}

/// Modification explicite de la préférence de modèle pour les nouvelles conversations.
/// Cette préférence ne fournit aucune autorisation ni qualification de fournisseur.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChatDefaultProfileChange {
    /// Choisit une version configurée exacte dans la portée autorisée.
    Set {
        /// UUID non nul du profil.
        #[ts(type = "string")]
        profile_id: uuid::Uuid,
        /// Version exacte du profil dans le domaine des entiers JSON.
        #[ts(type = "number")]
        profile_version: u64,
    },
    /// Retire la préférence dans ce scope.
    Clear {},
}

/// Profil épinglé par la préférence de chat de la portée de réglages lue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ChatDefaultProfile {
    /// UUID exact du profil configuré.
    #[ts(type = "string")]
    pub profile_id: uuid::Uuid,
    /// Version immuable choisie.
    #[ts(type = "number")]
    pub profile_version: u64,
    /// Empreinte de la configuration retenue au moment du choix.
    #[ts(type = "string")]
    pub configuration_digest: Sha256Digest,
}

// ---------------------------------------------------------------------------
// 1. PublishIntegration (command)
// ---------------------------------------------------------------------------

/// État durable d'une publication d'intégration Git (`integration_publications.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum IntegrationPublicationState {
    /// Intention de publication durable enregistrée.
    Intended,
    /// Publication Git en cours de dispatch.
    InFlight,
    /// Publication Git confirmée sur la référence cible.
    Published,
    /// Échec observé de la publication Git.
    Failed,
    /// Issue inconnue exigeant réconciliation avant toute répétition.
    OutcomeUnknown,
    /// Issue réconciliée par observation factuelle.
    Reconciled,
}

/// Statut de réconciliation d'une publication Git (`integration_publications.reconciliation_status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum IntegrationReconciliationStatus {
    /// Effet directement observé sur la cible.
    EffectObserved,
    /// État désiré déjà présent sur la cible.
    DesiredStatePresent,
    /// Commit candidat inclus dans l'historique cible.
    CandidateIncluded,
    /// La branche cible a divergé.
    TargetDiverged,
    /// Observation locale indisponible.
    ObservationUnavailable,
    /// Issue toujours inconnue.
    OutcomeUnknown,
}

/// Charge utile fermée de la commande `PublishIntegration` (F010).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishIntegrationPayload {
    /// Référence Git cible complète (ex. `refs/heads/feature-integration`).
    pub target_ref: String,
    /// Identifiant du candidat préparé si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_id: Option<String>,
    /// Révision attendue du candidat préparé (`expected_candidate_revision`, F010).
    #[serde(
        default,
        alias = "expected_candidate_revision",
        skip_serializing_if = "Option::is_none"
    )]
    pub candidate_revision: Option<u64>,
    /// Identifiant du dépôt ciblé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
    /// OID attendu avant compare-and-set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_target_oid: Option<GitObjectId>,
    /// Identifiant de lease d'intégration si pré-acquis (facultatif, F010).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    /// Époque de lease observée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_epoch: Option<u64>,
    /// Périmètre d'autorisation observé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    /// Motif opérateur optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Projection d'une publication d'intégration durable (`integration_publications`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntegrationPublicationProjection {
    /// Identifiant unique de la publication.
    pub publication_id: String,
    /// Identifiant du candidat préparé.
    pub candidate_id: String,
    /// Révision du candidat au moment de la publication.
    pub candidate_revision: u64,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Identifiant du dépôt Git.
    pub repo_id: String,
    /// Branche ou référence cible complète.
    pub target_ref: String,
    /// Identifiant de l'action broker associée.
    pub action_id: String,
    /// Identifiant de la lease associée.
    pub lease_id: String,
    /// Époque de lease.
    pub lease_epoch: u64,
    /// Identifiant de portée.
    pub scope_id: String,
    /// État courant de publication.
    pub state: IntegrationPublicationState,
    /// Statut de réconciliation éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconciliation_status: Option<IntegrationReconciliationStatus>,
    /// Ancien OID observé sur la cible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_old_oid: Option<GitObjectId>,
    /// Nouvel OID observé sur la cible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_new_oid: Option<GitObjectId>,
    /// Preuve immuable associée si présente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_id: Option<String>,
    /// Révision courante de la publication.
    pub revision: u64,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
    /// Horodatage UTC de dernière mise à jour (millisecondes).
    pub updated_at_ms: i64,
}

// ---------------------------------------------------------------------------
// 2. RetireWorktree (command)
// ---------------------------------------------------------------------------

/// Charge utile fermée de la commande `RetireWorktree` (F010, R7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetireWorktreePayload {
    /// Identifiant du worktree géré à retirer.
    pub worktree_id: String,
    /// Chemin observé du worktree si communiqué par le client (vérifié côté serveur).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Motif de retrait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Politique de rétention de la branche associée (`keep_branch` / `archive` / `delete_if_merged`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention_policy: Option<String>,
}

// ---------------------------------------------------------------------------
// 3. StopProcess (command)
// ---------------------------------------------------------------------------

/// Charge utile fermée de la commande `StopProcess` (F011).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StopProcessPayload {
    /// Identifiant de terminal associé si connu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_id: Option<TerminalId>,
    /// Identifiant logique du processus supervisé si connu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_id: Option<ProcessId>,
    /// UUID d'exécution physique du processus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_run_uuid: Option<ProcessRunUuid>,
    /// Lease active éventuellement détenue sur le terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<LeaseId>,
    /// Barrière monotone de contrôle observée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence: Option<u64>,
    /// Motif explicite d'arrêt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Délai de grâce avant terminaison forcée (millisecondes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grace_timeout_ms: Option<u64>,
}

// ---------------------------------------------------------------------------
// 4. RecordDeclassificationDecision (command)
// ---------------------------------------------------------------------------

/// Source exacte visée par une décision humaine de déclassification (F012, R7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclassificationSourceRef {
    /// Référence exacte de la source de données.
    pub source_ref: String,
    /// Politique de confidentialité avant déclassification.
    pub policy_before: String,
    /// Politique de confidentialité après déclassification.
    pub policy_after: String,
}

/// Charge utile fermée de la commande `RecordDeclassificationDecision` (F012, R7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordDeclassificationDecisionPayload {
    /// Sources et politiques exactes avant/après déclassification.
    pub sources: Vec<DeclassificationSourceRef>,
    /// Description de la transformation appliquée avant exposition.
    pub transformation: String,
    /// Destination autorisée (profil fournisseur, contexte ou artefact).
    pub destination: String,
    /// Empreinte SHA-256 exacte du contenu déclassifié.
    pub content_digest: Sha256Digest,
    /// Portée de validité de la décision.
    pub scope: String,
    /// Date limite de validité UTC en millisecondes (optionnelle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until_ms: Option<i64>,
    /// Justification humaine explicite.
    pub justification: String,
}

/// Projection d'une décision immuable de déclassification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclassificationDecisionProjection {
    /// Identifiant immuable de la décision (`declassification_ref`).
    pub decision_id: String,
    /// Projet associé s'il existe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    /// Sources et politiques exactes avant/après.
    pub sources: Vec<DeclassificationSourceRef>,
    /// Transformation appliquée.
    pub transformation: String,
    /// Destination autorisée.
    pub destination: String,
    /// Empreinte SHA-256 exacte du contenu visé.
    pub content_digest: Sha256Digest,
    /// Portée de validité.
    pub scope: String,
    /// Échéance de validité UTC en millisecondes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until_ms: Option<i64>,
    /// Justification humaine enregistrée.
    pub justification: String,
    /// Acteur humain ayant pris la décision.
    pub decided_by_actor: String,
    /// Reçu de commande immuable associé.
    pub command_receipt_id: ReceiptId,
    /// Horodatage UTC d'enregistrement (millisecondes).
    pub created_at_ms: i64,
}

// ---------------------------------------------------------------------------
// 5. GetClientCapabilities (query)
// ---------------------------------------------------------------------------

/// Requête fermée `GetClientCapabilities` (F001).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetClientCapabilitiesQuery {
    /// Portée optionnelle pour évaluer les droits applicables.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<ScopeKind>,
    /// Identifiant de la portée optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
}

/// Réponse fermée `GetClientCapabilities` (F001).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetClientCapabilitiesResponse {
    /// Version du protocole IPC (`unleash.ipc.v2`).
    pub protocol_version: String,
    /// Révision du catalogue d'opérations (ex. `R7`).
    pub catalog_revision: String,
    /// Opérations supportées dans le catalogue.
    pub supported_operations: Vec<OperationName>,
    /// Versions de schémas prises en charge par domaine.
    pub schema_versions: BTreeMap<String, String>,
    /// Domaines fonctionnels actifs.
    pub domains: Vec<String>,
    /// Variantes de source admises par `CreateRun`.
    pub run_source_variants: Vec<String>,
    /// Profils de workflow supportés (ex. `v1`, `v1.1`, `v1.2`).
    pub workflow_profiles: Vec<String>,
    /// Modes d'automatisation supportés (`replay`, `supervised`).
    pub automation_modes: Vec<String>,
    /// Plafond de taille de trame en octets.
    pub max_frame_bytes: u32,
    /// Taille maximale d'une page paginée.
    pub max_page_size: u32,
    /// Mode d'isolation effectif dans la portée demandée.
    pub effective_isolation_mode: IsolationMode,
    /// Capacités évaluables accordées à la session courante.
    pub granted_capabilities: Vec<String>,
}

// ---------------------------------------------------------------------------
// 6. GetOverview (query)
// ---------------------------------------------------------------------------

/// Requête fermée `GetOverview` (F001, `PAR-OVERVIEW-01`, `PAR-ONBOARDING-01`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetOverviewQuery {
    /// Taille de page optionnelle pour la collection `guided_setup_drafts`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque de pagination optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Résumé d'une tâche dans la vue `GetOverview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewTaskSummary {
    /// Identifiant de la tâche.
    pub task_id: String,
    /// Libellé lisible.
    pub title: String,
    /// État courant de la tâche.
    pub state: String,
    /// Mission associée si présente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
}

/// Résumé d'alerte dans la vue `GetOverview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewAlertSummary {
    /// Identifiant unique de l'alerte.
    pub alert_id: String,
    /// Niveau de sévérité (`info`, `warning`, `error`, `blocking`).
    pub severity: String,
    /// Titre concis.
    pub title: String,
    /// Résumé opérationnel.
    pub message: String,
    /// Indique si l'alerte est bloquante.
    pub blocking: bool,
}

/// Entrée paginée de brouillon de démarrage guidé exposée par `GetOverview` (R6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidedSetupDraftOverviewItem {
    /// Identifiant du brouillon.
    pub draft_id: String,
    /// Nom du brouillon.
    pub name: String,
    /// Projet cible éventuel (`None` hors projet créé).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    /// Version de template référencée.
    pub template_version_id: String,
    /// État (`draft` ou `applied`).
    pub state: String,
    /// Révision courante.
    pub revision: u64,
    /// Horodatage UTC de sauvegarde (millisecondes).
    pub saved_at_ms: i64,
}

/// Réponse fermée `GetOverview` (F001).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetOverviewResponse {
    /// Mode courant du daemon.
    pub mode: DaemonMode,
    /// Mode d'isolation effectif.
    pub effective_isolation_mode: IsolationMode,
    /// Nombre de projets visibles.
    pub projects_count: u64,
    /// Nombre de goals actifs.
    pub active_goals_count: u64,
    /// Nombre de missions actives.
    pub active_missions_count: u64,
    /// Nombre de runs actifs.
    pub active_runs_count: u64,
    /// Emplacements d'exécution actuellement occupés.
    pub active_slots: u32,
    /// Limite configurée du pool d'exécution (1..=50).
    pub configured_limit: u32,
    /// Plafond absolu du pool d'exécution (50).
    pub hard_max_limit: u32,
    /// Tâches récentes ou en attente.
    pub tasks: Vec<OverviewTaskSummary>,
    /// Alertes actives ou bloquantes.
    pub alerts: Vec<OverviewAlertSummary>,
    /// Brouillons de démarrage guidé accessibles dans la portée.
    pub guided_setup_drafts: Vec<GuidedSetupDraftOverviewItem>,
    /// Curseur de page suivante si la collection est tronquée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

// ---------------------------------------------------------------------------
// 7. GetOperation (query)
// ---------------------------------------------------------------------------

/// Requête fermée `GetOperation` (F002).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetOperationQuery {
    /// Identifiant de l'opération asynchrone suivie.
    pub operation_id: OperationId,
}

/// Réponse fermée `GetOperation` (F002).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetOperationResponse {
    /// Identifiant de l'opération.
    pub operation_id: OperationId,
    /// Famille d'opération longue.
    pub operation_kind: String,
    /// État courant (`queued`, `running`, `completed`, `failed`, `cancelled`, `outcome_unknown`).
    pub state: String,
    /// Projet associé si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    /// Reçu de commande ayant initié l'opération.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_receipt_id: Option<ReceiptId>,
    /// Avancement optionnel en pourcentage (0..=100).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_percent: Option<u8>,
    /// Référence opaque de résultat lorsqu'il est disponible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_ref: Option<String>,
    /// Code d'erreur en cas d'échec ou de blocage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// Explication lisible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Révision courante.
    pub revision: u64,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
    /// Horodatage UTC de dernière mise à jour (millisecondes).
    pub updated_at_ms: i64,
}

// ---------------------------------------------------------------------------
// 8. GetIntegration (query)
// ---------------------------------------------------------------------------

/// Requête fermée `GetIntegration` (F010).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetIntegrationQuery {
    /// Identifiant d'intégration ou de publication ciblé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_id: Option<String>,
    /// Identifiant du candidat d'intégration ciblé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_id: Option<String>,
    /// Identifiant de dépôt filtrant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

/// Réponse fermée `GetIntegration` (F010).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetIntegrationResponse {
    /// Identifiant principal de l'intégration.
    pub integration_id: String,
    /// Identifiant du candidat préparé.
    pub candidate_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Dépôt Git concerné.
    pub repo_id: String,
    /// Branche ou référence cible complète.
    pub target_ref: String,
    /// État courant de l'intégration.
    pub state: String,
    /// Statut de réconciliation éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconciliation_status: Option<IntegrationReconciliationStatus>,
    /// OID source exact du candidat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_oid: Option<GitObjectId>,
    /// Ancien OID observé sur la cible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_oid: Option<GitObjectId>,
    /// Nouvel OID calculé ou publié.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_oid: Option<GitObjectId>,
    /// Preuve immuable liée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_id: Option<String>,
    /// Révision courante.
    pub revision: u64,
    /// Publications associées au candidat.
    pub publications: Vec<IntegrationPublicationProjection>,
}

// ---------------------------------------------------------------------------
// 9. GetWorkspaceDiff (query)
// ---------------------------------------------------------------------------

/// Requête fermée `GetWorkspaceDiff` (F010).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetWorkspaceDiffQuery {
    /// Dépôt enregistré ciblé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
    /// Snapshot de base exact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_snapshot_id: Option<String>,
    /// Snapshot cible exact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_snapshot_id: Option<String>,
    /// Worktree ciblé si le diff porte sur un worktree actif.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,
    /// Référence Git de base exacte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    /// Référence Git cible exacte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_ref: Option<String>,
    /// Chemin filtré unique.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Liste de filtres de chemins autorisés.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_filters: Option<Vec<String>>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque de pagination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Entrée de différence de fichier dans `GetWorkspaceDiffResponse`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceDiffEntry {
    /// Chemin relatif dans l'espace de travail.
    pub path: String,
    /// Nature de la modification (`added`, `modified`, `deleted`, `renamed`).
    pub change_kind: String,
    /// Empreinte avant modification si disponible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_digest: Option<Sha256Digest>,
    /// Empreinte après modification si disponible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_digest: Option<Sha256Digest>,
    /// Lignes de diff bornées pour cette entrée.
    pub hunks: Vec<String>,
}

/// Réponse fermée `GetWorkspaceDiff` (F010).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetWorkspaceDiffResponse {
    /// Référence ou snapshot de base effectivement comparé.
    pub base_ref: String,
    /// Référence ou snapshot cible effectivement comparé.
    pub target_ref: String,
    /// Entrées structurées de différence.
    pub entries: Vec<WorkspaceDiffEntry>,
    /// Lignes de diff unifié prêtes à l'affichage TUI/GUI.
    pub lines: Vec<String>,
    /// Indique si la sortie a été bornée.
    pub truncated: bool,
    /// Curseur de page suivante si tronqué.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

// ---------------------------------------------------------------------------
// 10. GetWorktree (query)
// ---------------------------------------------------------------------------

/// Requête fermée `GetWorktree` (F010).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetWorktreeQuery {
    /// Identifiant du worktree demandé.
    pub worktree_id: String,
    /// Identifiant de dépôt optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

/// Réponse fermée `GetWorktree` (F010).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetWorktreeResponse {
    /// Identifiant unique du worktree.
    pub worktree_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Dépôt Git associé.
    pub repo_id: String,
    /// Chemin canonique local.
    pub canonical_path: String,
    /// Référence de branche courante si attachée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_ref: Option<String>,
    /// Commit `HEAD` observé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_oid: Option<GitObjectId>,
    /// Indique si le worktree contient des modifications non commitées.
    pub dirty: bool,
    /// État durable du worktree.
    pub state: String,
    /// Nombre de processus actifs rattachés à ce worktree.
    pub active_processes: u32,
    /// Révision courante.
    pub revision: u64,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
}

// ---------------------------------------------------------------------------
// 11. DiscoverTerminals (query)
// ---------------------------------------------------------------------------

/// Requête fermée `DiscoverTerminals` (F011).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoverTerminalsQuery {
    /// Filtre mission optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<MissionId>,
    /// Agent propriétaire du terminal ou activement affecté à sa mission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<AgentId>,
    /// Inclure les sessions de terminal déjà terminées.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_exited: Option<bool>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Projection d'une session de terminal découverte (`terminal_sessions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalSummaryProjection {
    /// Identifiant de la session terminal.
    pub terminal_id: String,
    /// Identifiant du processus supervisé.
    pub process_id: String,
    /// UUID d'exécution physique du processus.
    pub process_run_uuid: String,
    /// Mission propriétaire.
    pub mission_id: String,
    /// Agent propriétaire éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_agent_id: Option<String>,
    /// Clé fonctionnelle de réutilisation (`purpose_key`).
    pub purpose_key: String,
    /// Nombre de lignes PTY.
    pub rows: u16,
    /// Nombre de colonnes PTY.
    pub cols: u16,
    /// Lease active du terminal si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    /// Barrière monotone de contrôle.
    pub resource_fence: u64,
    /// Dernière séquence d'entrée traitée.
    pub input_seq: u64,
    /// Prochaine séquence d'entrée attendue.
    pub next_input_seq: u64,
    /// Dernière séquence durable du journal de sortie.
    pub durable_log_seq: u64,
    /// État courant (`preparing`, `ready`, `busy`, `detached`, `stopping`, `exited`, `suspect`, `unavailable`).
    pub state: String,
    /// Révision monotone du contrôle terminal.
    pub control_revision: u64,
    /// Répertoire de travail canonique.
    pub cwd_canonical: String,
    /// Identifiant de worktree associé si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
}

/// Réponse fermée `DiscoverTerminals` (F011).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoverTerminalsResponse {
    /// Sessions de terminaux visibles dans la portée.
    pub items: Vec<TerminalSummaryProjection>,
    /// Curseur de page suivante si tronqué.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

// ---------------------------------------------------------------------------
// 12 & 13. GetProcess & ListProcesses (queries)
// ---------------------------------------------------------------------------

/// Requête fermée `GetProcess` (F011).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetProcessQuery {
    /// Identifiant logique du processus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_id: Option<String>,
    /// Identifiant du terminal associé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_id: Option<String>,
    /// UUID d'exécution physique du processus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_run_uuid: Option<ProcessRunUuid>,
}

/// Projection détaillée d'un processus supervisé (`processes` + `terminal_sessions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessProjection {
    /// Identifiant logique du processus.
    pub process_id: String,
    /// Action broker ayant démarré le processus.
    pub action_id: String,
    /// UUID unique d'exécution physique.
    pub process_run_uuid: String,
    /// Terminal rattaché si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_id: Option<String>,
    /// Lignée d'autorité d'origine.
    pub authority_generation: String,
    /// Identifiant du `process-host` hôte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    /// PID OS observé (informatif, jamais seule preuve d'identité).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Groupe de processus OS observé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pgid: Option<u32>,
    /// Adaptateur d'identité noyau utilisé.
    pub identity_backend: String,
    /// UID propriétaire OS.
    pub owner_uid: u32,
    /// Référence du répertoire de travail.
    pub cwd_ref: String,
    /// Chemin canonique du répertoire de travail.
    pub cwd_canonical: String,
    /// Identifiant du worktree associé si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,
    /// Libellé ou identifiant court de worktree pour les clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// État observé (`prepared`, `live`, `exited`, `lost`, `suspect`, `identity_mismatch`, `unknown`).
    pub state: String,
    /// Lease active du terminal si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    /// Barrière monotone du contrôle terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_fence: Option<u64>,
    /// Prochaine séquence d'entrée PTY attendue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_input_seq: Option<u64>,
    /// Révision de contrôle terminal.
    pub control_revision: u64,
    /// Révision courante de la projection.
    pub revision: u64,
    /// Dernière observation UTC (millisecondes).
    pub last_observed_at_ms: i64,
    /// Code de sortie observé si terminé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Signal de terminaison observé si terminé par signal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_signal: Option<i32>,
}

/// Requête fermée `ListProcesses` (F011).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListProcessesQuery {
    /// Filtre mission optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<MissionId>,
    /// Filtre worktree optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,
    /// Filtre d'état optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Réponse fermée `ListProcesses` (F011).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListProcessesResponse {
    /// Liste des processus supervisés visibles.
    pub items: Vec<ProcessProjection>,
    /// Curseur de page suivante si tronqué.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}
