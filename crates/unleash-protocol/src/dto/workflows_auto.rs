// SPDX-License-Identifier: Apache-2.0
//! DTOs fermés V1 pour les workflows, simulations, runs et automatisations réutilisables F019
//! (29 opérations : 20 commandes, 9 requêtes).

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use unleash_domain::{
    DraftId, EvidenceId, InvocationId, ModelPolicy, ProjectId, ReceiptId, RegistryVersionId, RunId,
    Sha256Digest, StepId,
};

use crate::dto::ScopeKind;

// ---------------------------------------------------------------------------
// Énumérations partagées Workflows & Automatisations F019
// ---------------------------------------------------------------------------

/// Mode d'exécution d'une automatisation F019 (`automation_runs.automation_mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AutomationMode {
    /// Rejeu mécanique sans modèle (`model_policy=forbidden`).
    Replay,
    /// Supervision par blocs bornés (`model_policy=allowed_bounded`).
    Supervised,
}

/// Origine d'un brouillon d'automatisation (`automation_drafts.origin_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AutomationDraftOrigin {
    /// Saisie manuelle.
    Manual,
    /// Conception assistée via `LearnAutomation`.
    Learn,
    /// Réparation séparée via `RepairAutomation`.
    Repair,
    /// Dérivation depuis une version existante.
    Derived,
}

/// État d'un brouillon d'automatisation (`automation_drafts.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AutomationDraftState {
    /// Brouillon en cours d'édition.
    Draft,
    /// Brouillon validé déterministement.
    Validated,
    /// Brouillon publié comme version immuable.
    Published,
    /// Brouillon archivé.
    Archived,
}

/// Catégorie de cible d'évaluation F019 (`automation_evaluations.target_category`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EvaluationTargetCategory {
    /// Simulation pure sans effet externe.
    Simulation,
    /// Jeu de fixtures local isolé.
    Fixture,
    /// Service de test dédié (peut produire des effets réels sur l'environnement de test).
    TestService,
    /// Cible réelle de production (exige confirmation explicite).
    Live,
}

/// État d'une évaluation d'automatisation (`automation_evaluations.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AutomationEvaluationState {
    /// Évaluation préparée.
    Prepared,
    /// Évaluation en cours.
    Running,
    /// Tous les oracles requis ont réussi.
    Passed,
    /// Au moins un oracle requis a échoué.
    Failed,
    /// Issue non concluante ou preuve manquante.
    Inconclusive,
    /// Évaluation annulée.
    Cancelled,
}

/// Statut de résultat d'une simulation de workflow (`workflow_simulations.result_status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkflowSimulationStatus {
    /// Exploration terminée dans les bornes.
    Completed,
    /// Exploration partielle bornée par `max_paths`.
    BoundedPartial,
    /// Échec de simulation.
    Failed,
}

// ---------------------------------------------------------------------------
// Commandes Runs & Workflows (1..9)
// ---------------------------------------------------------------------------

/// Charge utile fermée de la commande `AcceptStep` (F005/F019).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptStepPayload {
    /// Run ciblé si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// Instance d'étape exacte acceptée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<StepId>,
    /// Tentative d'étape exacte acceptée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_attempt: Option<u32>,
    /// Preuves exactes examinées pour l'acceptation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_ids: Vec<EvidenceId>,
    /// Motif explicite d'acceptation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Portée qualifiée d'un rôle dans `BindRolePayload` (`F007/interfaces.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleScopeRef {
    /// Catégorie de portée (`global`, `project`, `repository`).
    pub kind: ScopeKind,
    /// Identifiant propriétaire de portée (ex. `repo-ovpt-fixture`).
    pub owner_id: String,
}

/// Référence qualifiée exacte d'un rôle dans `BindRolePayload` (`F007/interfaces.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindRoleRef {
    /// Identifiant qualifié du rôle (ex. `role.repository.developer`).
    pub id: String,
    /// Numéro exact de version.
    pub version: u32,
    /// Portée qualifiée du rôle.
    pub scope: RoleScopeRef,
}

/// Charge utile fermée de la commande `BindRole` (F005/F007/F019).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindRolePayload {
    /// Run ciblé si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Emplacement de rôle (`slot_id`) dans le workflow.
    pub slot_id: String,
    /// Référence qualifiée du rôle (`F007/interfaces.md`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_ref: Option<BindRoleRef>,
    /// Identifiant exact de version du rôle lié si résolu par UUID registre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_version_id: Option<RegistryVersionId>,
    /// Versions exactes de skills complémentaires si épinglées.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill_version_ids: Vec<RegistryVersionId>,
    /// Empreinte des versions liées si pré-calculée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_versions_hash: Option<Sha256Digest>,
    /// Reçu de discovery préalable vérifié côté serveur (`F007/interfaces.md`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_receipt_id: Option<String>,
    /// Justification de l'adéquation du rôle au slot (`F007/interfaces.md`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub justification: Option<String>,
    /// Bundle de preuves appuyant l'adéquation du rôle (`F007/interfaces.md`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_bundle_id: Option<String>,
    /// Motif opérateur optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Charge utile fermée de la commande `CancelRun` (F005/F019).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelRunPayload {
    /// Identifiant du run si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// Motif explicite d'annulation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Charge utile fermée de la commande `PauseRun` (F005/F019).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PauseRunPayload {
    /// Identifiant du run si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// Motif explicite de mise en pause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Charge utile fermée de la commande `ResumeRun` (F005/F019).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResumeRunPayload {
    /// Identifiant du run si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// Motif explicite de reprise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Charge utile fermée de la commande `RequestCorrection` (F005/F019).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestCorrectionPayload {
    /// Identifiant du run si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// Étape concernée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<StepId>,
    /// Checkpoint de supervision concerné si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<String>,
    /// Instructions bornées de correction.
    pub instructions: String,
    /// Preuves observées motivant la correction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_ids: Vec<EvidenceId>,
    /// Motif de la correction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Charge utile fermée de la commande `DraftWorkflowFromIntent` (F006).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftWorkflowFromIntentPayload {
    /// Identifiant d'intention déclarée si préexistante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent_id: Option<String>,
    /// Intention textuelle décrivant le workflow souhaité.
    pub intent_text: String,
    /// Profil fournisseur autorisé pour la génération LLM sous admission/budget communs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_profile_ref: Option<String>,
    /// Plafond de budget en micro-dollars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_micros: Option<u64>,
    /// Identifiant logique cible du workflow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_workflow_id: Option<String>,
}

/// Charge utile fermée de la commande `NormalizeWorkflowDraft` (F006).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NormalizeWorkflowDraftPayload {
    /// Brouillon ciblé si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<DraftId>,
    /// Révision exacte du brouillon à normaliser.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_revision: Option<u64>,
}

/// Charge utile fermée de la commande `SimulateWorkflow` (F006).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimulateWorkflowPayload {
    /// Brouillon ciblé si simulation sur brouillon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<DraftId>,
    /// Version publiée ciblée si simulation sur version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_version_id: Option<String>,
    /// Rapport de validation exact si disponible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_report_id: Option<String>,
    /// Nom du scénario de simulation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scenario_name: Option<String>,
    /// Graine déterministe de simulation (aucun outil réel ni appel modèle implicite).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// Nombre maximal de chemins explorés.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_paths: Option<u32>,
    /// Fixtures déclaratives injectées.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixtures: Option<serde_json::Map<String, serde_json::Value>>,
}

// ---------------------------------------------------------------------------
// Commandes Automatisations F019 (10..20)
// ---------------------------------------------------------------------------

/// Charge utile fermée de la commande `CreateAutomationDraft` (F019).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateAutomationDraftPayload {
    /// Identifiant logique de l'automatisation dans le projet.
    pub entry_id: String,
    /// Origine du brouillon (`manual`, `learn`, `repair`, `derived`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_kind: Option<AutomationDraftOrigin>,
    /// Version d'automatisation source en cas de dérivation ou réparation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_automation_version_id: Option<String>,
    /// Run source éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_run_id: Option<RunId>,
    /// Reçu de discovery préalable éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_receipt_id: Option<String>,
    /// Modes supportés déclarés (`replay`, `supervised`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_modes: Vec<AutomationMode>,
    /// Contenu déclaratif complet du brouillon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

/// Charge utile fermée de la commande `SaveAutomationDraft` (F019).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveAutomationDraftPayload {
    /// Nouveau contenu déclaratif complet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Modes supportés mis à jour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_modes: Option<Vec<AutomationMode>>,
    /// Motif de sauvegarde.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Charge utile fermée de la commande `LearnAutomation` (F019).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LearnAutomationPayload {
    /// Brouillon source exact si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    /// Révision exacte du brouillon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_revision: Option<u64>,
    /// Cible de conception autorisée.
    pub target_ref: String,
    /// Provenance documentée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_ref: Option<String>,
    /// Politique de modèles autorisée pour ce job de conception borné.
    pub model_policy: ModelPolicy,
    /// Profil fournisseur autorisé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_profile_ref: Option<String>,
    /// Budget maximal en micro-dollars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_micros: Option<u64>,
    /// Nombre maximal d'étapes d'apprentissage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<u32>,
}

/// Charge utile fermée de la commande `ValidateAutomationDraft` (F019).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateAutomationDraftPayload {
    /// Brouillon ciblé si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    /// Révision exacte du brouillon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_revision: Option<u64>,
    /// Référence de catalogue figé optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalogue_snapshot_ref: Option<String>,
}

/// Charge utile fermée de la commande `EvaluateAutomationDraft` (F019).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluateAutomationDraftPayload {
    /// Brouillon candidat si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    /// Identifiant de template guidé Q-20 lorsqu'évalué en dry-run depuis la TUI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,
    /// Révision exacte du brouillon candidat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_revision: Option<u64>,
    /// Révision immuable des données d'automatisation utilisées.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_revision_id: Option<String>,
    /// Mode d'exécution évalué (`replay` ou `supervised`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_mode: Option<AutomationMode>,
    /// Politique modèle déclarée (`forbidden` ou `allowed_bounded`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_policy: Option<ModelPolicy>,
    /// Catégorie de cible déclarée (`simulation`, `fixture`, `test_service`, `live`).
    pub target: EvaluationTargetCategory,
    /// Référence exacte de la cible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_ref: Option<String>,
    /// Indique une exécution à blanc sans effet réel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dry_run: Option<bool>,
    /// Confirmation humaine explicite exigée pour toute cible `test_service` ou `live`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit_real_target_confirmed: Option<bool>,
    /// Oracles déterministes exigés.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub oracles: Vec<String>,
    /// Budget maximal autorisé en micro-dollars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_micros: Option<u64>,
    /// Graine optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
}

/// Charge utile fermée de la commande `PublishAutomationVersion` (F019).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishAutomationVersionPayload {
    /// Brouillon source si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    /// Révision exacte du brouillon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_revision: Option<u64>,
    /// Rapport de validation déterministe applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_report_id: Option<String>,
    /// Évaluation qualifiée applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluation_id: Option<String>,
    /// Version précédente attendue pour prévenir les publications concurrentes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_previous_version: Option<u32>,
    /// Notes de publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
}

/// Source typée et fermée d'un import de données d'automatisation (`ImportAutomationData`, F019).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum AutomationDataSource {
    /// Fichier autorisé par chemin relatif sous une racine de projet validée (`F019/interfaces.md`).
    ProjectFile {
        /// Chemin relatif au projet (jamais de chemin absolu).
        path: String,
    },
    /// Transfert segmenté client (`ipc-and-apis.md` : longueur finale + SHA-256 final, plafond 10 MiB).
    ClientUpload {
        /// Longueur totale en octets des données transférées.
        byte_length: u64,
        /// Empreinte SHA-256 finale des octets lus.
        sha256: Sha256Digest,
    },
    /// Référence de ressource ou snapshot immuable issu d'un connecteur documentaire F013 (`F019/interfaces.md`).
    ResourceRef {
        /// Référence exacte de la ressource ou du snapshot F013.
        resource_ref: String,
        /// Identifiant de snapshot immuable si précisé séparément.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot_id: Option<String>,
    },
}

/// Charge utile fermée de la commande `ImportAutomationData` (F019).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportAutomationDataPayload {
    /// Source autorisée des données à importer.
    pub source: AutomationDataSource,
    /// Liaison source existante si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_binding_id: Option<String>,
    /// Référence de révision parente en cas de correction par nouvelle révision (`F019/interfaces.md`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_data_revision_ref: Option<String>,
    /// Référence de provenance de correction (`automation_data_revisions.correction_provenance_ref`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correction_provenance_ref: Option<String>,
    /// Référence de schéma de validation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_ref: Option<String>,
    /// Profil de parsing / mapping déterministe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parser_profile: Option<String>,
    /// Borne maximale de lignes admises.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rows: Option<u64>,
}

/// Charge utile fermée de la commande `ValidateAutomationData` (F019).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateAutomationDataPayload {
    /// Révision immuable de données à valider.
    pub data_revision_id: String,
    /// Version exacte d'automatisation cible.
    pub automation_version_id: String,
    /// Mode d'exécution visé (`replay` ou `supervised`).
    pub automation_mode: AutomationMode,
    /// Paramètres d'exécution validés déterministement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<serde_json::Map<String, serde_json::Value>>,
}

/// Charge utile fermée de la commande `RepairAutomation` (F019).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairAutomationPayload {
    /// Version source à réparer dans un nouveau brouillon séparé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_automation_version_id: Option<String>,
    /// Rapport d'incident observé motivant la réparation (`source_report_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_report_id: Option<String>,
    /// Run d'origine de l'incident.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_run_id: Option<RunId>,
    /// Preuves d'incident rattachées.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub incident_evidence_ids: Vec<EvidenceId>,
    /// Mandat ou politique préautorisée versionnée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mandate_ref: Option<String>,
    /// Portée bornée de la réparation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Budget maximal en micro-dollars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_micros: Option<u64>,
    /// Motif de la réparation séparée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Charge utile fermée de la commande `DeprecateAutomationVersion` (F019).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeprecateAutomationVersionPayload {
    /// Version d'automatisation à déprécier si distincte de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_version_id: Option<String>,
    /// Motif de dépréciation.
    pub reason: String,
    /// Version de remplacement recommandée si connue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_version_id: Option<String>,
}

/// Charge utile fermée de la commande `RevokeAutomationVersion` (F019).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevokeAutomationVersionPayload {
    /// Version d'automatisation à révoquer si distincte de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_version_id: Option<String>,
    /// Motif de révocation.
    pub reason: String,
    /// Politique de traitement des runs déjà engagés.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_policy: Option<String>,
}

// ---------------------------------------------------------------------------
// Requêtes Workflows & Automatisations (21..29)
// ---------------------------------------------------------------------------

/// Requête fermée `GetBinding` (F005).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetBindingQuery {
    /// Run ciblé.
    pub run_id: RunId,
    /// Emplacement de rôle (`slot_id`).
    pub slot_id: String,
}

/// Projection d'un binding de rôle (`registry_bindings`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleBindingProjection {
    /// Run propriétaire.
    pub run_id: RunId,
    /// Emplacement de rôle.
    pub slot_id: String,
    /// Empreinte des versions liées.
    pub bound_versions_hash: String,
    /// Événement d'engagement du binding.
    pub bound_event_id: String,
    /// État courant du binding.
    pub state: String,
}

/// Requête fermée `GetWorkflowVersion` (F005).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetWorkflowVersionQuery {
    /// Identifiant exact de version de workflow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_version_id: Option<String>,
    /// Identifiant logique du workflow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    /// Numéro exact de version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
}

/// Projection d'une version immuable de workflow (`workflow_versions` + `workflow_publication_versions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowVersionProjection {
    /// Identifiant unique de version.
    pub workflow_version_id: String,
    /// Identifiant logique du workflow.
    pub workflow_id: String,
    /// Numéro de version exact.
    pub version: u32,
    /// Version de schéma DSL (`1`, `2`, etc.).
    pub schema_version: u32,
    /// Visibilité (`published`, `qualification_only`, `deprecated`, `revoked`).
    pub visibility: String,
    /// Empreinte cryptographique du contenu normalisé.
    pub content_hash: Sha256Digest,
    /// Rapport de validation ayant autorisé la publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_report_id: Option<String>,
    /// Projet de publication éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication_project_id: Option<ProjectId>,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
}

/// Requête fermée `ListWorkflows` (F005).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListWorkflowsQuery {
    /// Filtre de visibilité optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Entrée de liste de workflow (`ListWorkflowsResponse`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowListItem {
    /// Identifiant logique du workflow.
    pub workflow_id: String,
    /// Identifiant exact de la version.
    pub workflow_version_id: String,
    /// Numéro de version exact.
    pub version: u32,
    /// Statut / visibilité (`published`, `deprecated`, `revoked`, `draft`).
    pub status: String,
    /// Empreinte normalisée.
    pub digest: Sha256Digest,
}

/// Réponse fermée `ListWorkflows` (F005).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListWorkflowsResponse {
    /// Liste des workflows visibles.
    pub items: Vec<WorkflowListItem>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// Read-only qualified action coordinates, present for the draft-list query.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_catalogue:
        Option<Vec<crate::workflow_action_catalogue::WorkflowActionCatalogueEntry>>,
}

/// Requête fermée `GetWorkflowSimulation` (F006).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetWorkflowSimulationQuery {
    /// Identifiant exact de simulation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub simulation_id: Option<String>,
    /// Brouillon associé pour relire la dernière simulation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<DraftId>,
}

/// Projection d'une simulation de workflow (`workflow_simulations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowSimulationProjection {
    /// Identifiant unique de simulation.
    pub simulation_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Brouillon simulé (exclusif avec `workflow_version_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    /// Version publiée simulée (exclusif avec `draft_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_version_id: Option<String>,
    /// Rapport de validation associé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_report_id: Option<String>,
    /// Empreinte exacte de la source simulée.
    pub source_digest: Sha256Digest,
    /// Nom du scénario exécuté.
    pub scenario_name: String,
    /// Graine déterministe utilisée.
    pub fixture_seed: i64,
    /// Nombre maximal de chemins autorisés.
    pub max_paths: u32,
    /// Nombre de chemins explorés.
    pub explored_paths_count: u32,
    /// Branches non explorées par borne.
    pub unexplored_branches: Vec<String>,
    /// Hypothèses déclaratives de la simulation.
    pub assumptions: serde_json::Map<String, serde_json::Value>,
    /// Trace de simulation structurée.
    pub trace: serde_json::Value,
    /// Limitations explicites de la simulation.
    pub limitations: Vec<String>,
    /// Statut final de simulation.
    pub result_status: WorkflowSimulationStatus,
    /// Reçu de commande associé.
    pub command_receipt_id: ReceiptId,
    /// Acteur ayant lancé la simulation.
    pub created_by_actor: String,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
}

/// Requête fermée `GetAutomationDataRevision` (F019).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct GetAutomationDataRevisionQuery {
    /// Identifiant exact de révision de données.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub data_revision_id: Option<String>,
    /// Identifiant de source binding optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub source_binding_id: Option<String>,
}

/// Projection d'une révision immuable de données d'automatisation (`automation_data_revisions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct AutomationDataRevisionProjection {
    /// Identifiant immuable de révision de données.
    pub data_revision_id: String,
    /// Liaison source d'origine.
    pub source_binding_id: String,
    /// Révision parente éventuelle en cas de correction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub parent_data_revision_id: Option<String>,
    /// Provenance de correction éventuelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub correction_provenance_ref: Option<String>,
    /// Empreinte du schéma.
    pub schema_hash: String,
    /// Empreinte du profil de parser.
    pub parser_profile_hash: String,
    /// Empreinte SHA-256 du contenu stocké.
    #[ts(type = "string")]
    pub content_hash: Sha256Digest,
    /// Nombre de lignes importées.
    #[ts(type = "number")]
    pub row_count: u64,
    /// Reçu de validation associé.
    #[ts(type = "string")]
    pub validation_receipt_id: ReceiptId,
    /// Rapport de validation éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub validation_report_id: Option<String>,
    /// Rapport retenu et vérifié dans le même snapshot, sans contenu CSV.
    /// Présent avec null tant que `ValidateAutomationData` n'a pas retenu de rapport.
    #[serde(deserialize_with = "Option::deserialize")]
    pub validation_report: Option<AutomationDataValidationReportProjection>,
    /// Horodatage UTC de création (millisecondes).
    #[ts(type = "number")]
    pub created_at_ms: i64,
}

/// Politique de la validation CSV déterministe, indépendante du mode d'exécution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AutomationDataValidationPolicy {
    /// La validation CSV ne lance aucun modèle, y compris pour le mode supervised.
    Forbidden,
}

/// Liaison extraite des contrôles complets après vérification de leur digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct AutomationDataValidationBinding {
    /// Version du contrat des contrôles, actuellement 1.
    pub schema_version: u32,
    /// Version publiée exacte évaluée.
    pub automation_version_id: String,
    /// Mode publié exact évalué.
    pub automation_mode: AutomationMode,
    /// Politique effectivement appliquée par le validateur.
    pub model_policy: AutomationDataValidationPolicy,
}

/// Résumé du véritable rapport retenu par `ValidateAutomationData`.
/// Cette observation historique n'autorise pas une exécution et ne contient
/// ni lignes CSV, ni en-têtes, ni paramètres fournis à la validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct AutomationDataValidationReportProjection {
    /// Version de cette projection, actuellement 1.
    pub schema_version: u32,
    /// Identifiant natif exact du rapport, sans conversion en UUID.
    pub evaluation_report_id: String,
    /// Type réel du sujet, vérifié `automation_data_revision` à la lecture.
    pub subject_kind: String,
    /// Révision de données effectivement liée au rapport.
    pub subject_id: String,
    /// Juge natif qualifié pour la validation CSV.
    pub judge_policy: String,
    /// Verdict natif conservé sans convertir un verdict négatif en corruption.
    pub result: String,
    /// Digest RFC 8785 du `required_checks` COMPLET stocké, pas de ce résumé.
    #[ts(type = "string")]
    pub content_hash: Sha256Digest,
    /// Horodatage réel du rapport.
    #[ts(type = "number")]
    pub created_at_ms: i64,
    /// Liaison minimale validée, sans exposer les contrôles source.
    pub validated_binding: AutomationDataValidationBinding,
}

/// Requête fermée `GetAutomationDraft` (F019).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetAutomationDraftQuery {
    /// Identifiant du brouillon d'automatisation.
    pub draft_id: String,
    /// Révision exacte optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
}

/// Projection d'un brouillon d'automatisation (`automation_drafts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationDraftProjection {
    /// Identifiant unique du brouillon.
    pub draft_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Identifiant logique de l'automatisation.
    pub entry_id: String,
    /// Origine (`manual`, `learn`, `repair`, `derived`).
    pub origin_kind: AutomationDraftOrigin,
    /// Version source éventuelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_automation_version_id: Option<String>,
    /// Run source éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_run_id: Option<RunId>,
    /// Reçu de discovery éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_receipt_id: Option<String>,
    /// Invocation de conception éventuelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design_invocation_id: Option<InvocationId>,
    /// Empreinte du contenu enregistré.
    pub content_hash: Sha256Digest,
    /// Modes supportés (`replay`, `supervised`).
    pub supported_modes: Vec<AutomationMode>,
    /// Rapport de validation éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_report_id: Option<String>,
    /// État courant du brouillon.
    pub state: AutomationDraftState,
    /// Révision courante.
    pub revision: u64,
    /// Principal créateur.
    pub created_by_principal_id: String,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
    /// Horodatage UTC de mise à jour (millisecondes).
    pub updated_at_ms: i64,
}

/// Requête fermée `GetAutomationEvaluation` (F019).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetAutomationEvaluationQuery {
    /// Identifiant exact de l'évaluation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluation_id: Option<String>,
    /// Brouillon associé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
}

/// Projection d'une évaluation d'automatisation (`automation_evaluations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationEvaluationProjection {
    /// Identifiant unique de l'évaluation.
    pub evaluation_id: String,
    /// Brouillon évalué.
    pub draft_id: String,
    /// Révision exacte du brouillon évalué.
    pub draft_revision: u64,
    /// Empreinte exacte du candidat évalué.
    pub candidate_content_hash: Sha256Digest,
    /// Version qualification-only du workflow généré.
    pub qualification_workflow_version_id: String,
    /// Run d'évaluation dédié (`purpose=evaluation`).
    pub evaluation_run_id: RunId,
    /// Révision de données utilisée si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_revision_id: Option<String>,
    /// Mode d'exécution évalué (`replay` ou `supervised`).
    pub automation_mode: AutomationMode,
    /// Politique modèle dérivée (`forbidden` pour replay, `allowed_bounded` pour supervised).
    pub model_policy: ModelPolicy,
    /// Catégorie de cible (`simulation`, `fixture`, `test_service`, `live`).
    pub target_category: EvaluationTargetCategory,
    /// Référence exacte de la cible.
    pub target_ref: String,
    /// Rapport d'évaluation lié si produit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluation_report_id: Option<String>,
    /// Nombre d'appels modèle effectivement émis (toujours 0 en mode `replay`).
    pub model_dispatch_count: u64,
    /// Nombre de tentatives d'appel modèle refusées.
    pub model_denied_attempt_count: u64,
    /// État de l'évaluation.
    pub state: AutomationEvaluationState,
    /// Limitations explicites de qualification.
    pub limitations: Vec<String>,
    /// Reçu de commande associé.
    pub command_receipt_id: ReceiptId,
    /// Révision courante.
    pub revision: u64,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
    /// Horodatage UTC de fin si terminée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at_ms: Option<i64>,
}

/// Requête fermée `GetAutomationVersion` (F019).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetAutomationVersionQuery {
    /// Identifiant exact de version d'automatisation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_version_id: Option<String>,
    /// Identifiant logique d'automatisation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
    /// Numéro exact de version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
}

/// Mode compilé et épinglé d'une version d'automatisation (`automation_version_modes`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationVersionModeProjection {
    /// Mode (`replay` ou `supervised`).
    pub automation_mode: AutomationMode,
    /// Version de workflow compilée correspondante.
    pub workflow_version_id: String,
    /// Politique modèle dérivée (`forbidden` ou `allowed_bounded`).
    pub model_policy: ModelPolicy,
    /// Empreinte du manifeste driver.
    pub driver_manifest_hash: Sha256Digest,
    /// Empreinte du manifeste contrat.
    pub contract_manifest_hash: Sha256Digest,
}

/// Projection d'une version publiée d'automatisation (`automation_versions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationVersionProjection {
    /// Identifiant unique de version d'automatisation.
    pub automation_version_id: String,
    /// Identifiant de version dans le registre.
    pub registry_version_id: RegistryVersionId,
    /// Empreinte du schéma de paramètres.
    pub parameter_schema_hash: String,
    /// Empreinte SHA-256 du contenu immuable.
    pub content_hash: Sha256Digest,
    /// Modes compilés disponibles pour cette version.
    pub modes: Vec<AutomationVersionModeProjection>,
}

/// Requête fermée `SearchAutomations` (F019).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchAutomationsQuery {
    /// Terme de recherche optionnel (vide = liste complète dans la portée).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Filtre de portée optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<ScopeKind>,
    /// Filtre par mode (`replay` ou `supervised`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<AutomationMode>,
    /// Filtre par statut (`draft`, `published`, `deprecated`, `revoked`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Résumé d'automatisation retourné par `SearchAutomations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationSummaryItem {
    /// Identifiant logique de l'automatisation.
    pub automation_id: String,
    /// Numéro de version exact.
    pub version: u32,
    /// Mode d'exécution principal (`replay` ou `supervised`).
    pub mode: AutomationMode,
    /// Politique modèle associée.
    pub model_policy: ModelPolicy,
    /// Statut de publication.
    pub status: String,
}

/// Réponse fermée `SearchAutomations` (F019).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchAutomationsResponse {
    /// Automatisations visibles dans la portée.
    pub items: Vec<AutomationSummaryItem>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}
