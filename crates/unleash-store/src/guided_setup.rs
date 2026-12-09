// SPDX-License-Identifier: Apache-2.0
//! Persistance F004/Q-20 de la préparation guidée (`guided_setup_drafts`, `guided_setup_validations`,
//! `guided_setup_applications`) et catalogue déterministe des six templates intégrés.
//!
//! Couvre les 8 opérations : `CreateGuidedSetupDraft`, `SaveGuidedSetupDraft`,
//! `ValidateGuidedSetup`, `ApplyGuidedSetup`, `ListGuidedTemplates`, `GetGuidedSetupDraft`,
//! `GetGuidedSetupValidation` et `GetSetupPreview`.

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{
    ActorId, AuthorityGeneration, CommandId, DraftId, GoalId, MissionId, ProjectId, ReceiptId,
    RequestId, Revision, RunId, Sha256Digest, TimestampMs,
};
use unleash_protocol::{CommandReceipt, ReasonCode, ReceiptState, Sensitivity, canonical_sha256};
use uuid::Uuid;

use crate::config::{StoreConfig, WriteCriticality};
use crate::conversations::{
    CompletionPolicy, StagedCasObject, TxCommandMeta, bounded_limit, check_command_replay_conn,
    check_command_replay_tx, commit_event_and_receipt_tx, compute_next_offset,
    compute_request_command_digest, parse_prefixed_uuid, parse_uuid, publish_staged_cas_tx,
    release_staged_pin, require_active_principal_tx, stage_cas_bytes,
};
use crate::objects::read_verified_object_bytes_conn;
use crate::{SnapshotProjection, StoreError, UnleashStore};

const DEFAULT_PAGE_LIMIT: u32 = 20;
const MAX_PAGE_LIMIT: u32 = 100;

/// Politique modèle d'une préparation guidée (`forbidden` ou `allowed_bounded`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuidedModelPolicy {
    /// Aucun appel modèle transitif autorisé (replay mécanique).
    Forbidden,
    /// Usage modèle borné et supervisé aux points prévus.
    AllowedBounded,
}

impl GuidedModelPolicy {
    /// Représentation SQL/canonique.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Forbidden => "forbidden",
            Self::AllowedBounded => "allowed_bounded",
        }
    }
}

/// Document structuré conservé dans le CAS pour un brouillon de préparation guidée.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidedSetupDocument {
    /// Intitulé métier de l'objectif visé.
    pub goal_title: String,
    /// Critères explicites de fin.
    pub goal_criteria: Vec<String>,
    /// Sources sélectionnées (fichiers CSV, dossiers, connecteurs autorisés).
    pub sources: Vec<String>,
    /// Paramètres typés du template.
    pub parameters: Value,
    /// Politique modèle demandée.
    pub model_policy: GuidedModelPolicy,
    /// Politique de clôture demandée.
    pub completion_policy: CompletionPolicy,
    /// Référence optionnelle de profil fournisseur (requise seulement si modèle actif).
    pub provider_profile_ref: Option<String>,
    /// Plafond budgétaire optionnel en micro-unités.
    pub budget_limit_micros: Option<u64>,
    /// Références de politiques et permissions retenues.
    pub policy_refs: Vec<String>,
    /// Demande (interdite par F004) d'un juge qualité LLM universel.
    #[serde(default)]
    pub universal_llm_judge_requested: bool,
    /// Brouillon source éventuel en cas de copie pour un nouveau travail.
    pub source_draft_id: Option<DraftId>,
}

/// Descripteur d'un template du catalogue guidé Q-20 (`ListGuidedTemplates`).
#[expect(
    clippy::struct_excessive_bools,
    reason = "Descripteur plat Q-20 portant les drapeaux indépendants de prérequis et recommandation"
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidedTemplateDescriptor {
    /// Identifiant logique du template (ex: `template.reconcile-csv`).
    pub template_id: String,
    /// Identifiant versionné exact (ex: `template.reconcile-csv@1`).
    pub template_version_id: String,
    /// Version numérique du template.
    pub version: u32,
    /// Empreinte canonique `SHA-256` du template.
    pub digest: Sha256Digest,
    /// Portée (`global`).
    pub scope: String,
    /// Lecture seule dans le catalogue de release.
    pub read_only: bool,
    /// Titre affichable.
    pub title: String,
    /// Résumé d'usage.
    pub summary: String,
    /// Référence de workflow ou de procédure associée.
    pub workflow_ref: String,
    /// Politique modèle par défaut.
    pub default_model_policy: GuidedModelPolicy,
    /// Politique de clôture par défaut.
    pub default_completion_policy: CompletionPolicy,
    /// Indique si un dépôt enregistré est requis.
    pub requires_repository: bool,
    /// Indique si un fournisseur modèle actif est requis.
    pub requires_provider: bool,
    /// Indique si un runtime navigateur préparé est requis.
    pub requires_browser_runtime: bool,
    /// Recommandé de manière déterministe pour l'état courant du profil.
    pub recommended: bool,
    /// Toujours accessible même si non recommandé.
    pub accessible: bool,
    /// Prérequis actuellement manquants dans le profil observé.
    pub missing_prerequisites: Vec<String>,
}

/// Requête de lecture `ListGuidedTemplates`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListGuidedTemplatesQuery {
    /// Filtre optionnel par politique modèle (`forbidden` ou `allowed_bounded`).
    pub model_policy: Option<GuidedModelPolicy>,
    /// Nombre maximal d'éléments.
    pub limit: Option<u32>,
    /// Décalage de pagination.
    pub offset: Option<u32>,
}

/// Page paginée de templates guidés (`ListGuidedTemplates`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidedTemplatePage {
    /// Templates triés par recommandation déterministe sans appel modèle.
    pub items: Vec<GuidedTemplateDescriptor>,
    /// Empreinte canonique du catalogue courant.
    pub catalogue_digest: Sha256Digest,
    /// Nombre total correspondant au filtre.
    pub total: u64,
    /// Décalage suivant s'il existe.
    pub next_offset: Option<u32>,
}

/// Diagnostic structuré produit par `ValidateGuidedSetup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidedSetupDiagnostic {
    /// Code machine du diagnostic.
    pub code: String,
    /// Chemin du champ concerné.
    pub path: String,
    /// Sévérité (`error` ou `warning`).
    pub severity: String,
    /// Message explicatif.
    pub message: String,
}

/// Statut persisté dans `guided_setup_validations.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuidedValidationStatus {
    /// Prêt à être appliqué.
    Valid,
    /// Erreurs bloquantes dans le document.
    Invalid,
    /// Document cohérent mais prérequis d'environnement manquants.
    NeedsPrerequisites,
}

impl GuidedValidationStatus {
    /// Représentation SQL canonique.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::Invalid => "invalid",
            Self::NeedsPrerequisites => "needs_prerequisites",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "valid" => Ok(Self::Valid),
            "invalid" => Ok(Self::Invalid),
            "needs_prerequisites" => Ok(Self::NeedsPrerequisites),
            other => Err(StoreError::InvariantViolation(format!(
                "statut guided_setup_validations inconnu : '{other}'"
            ))),
        }
    }
}

/// Requête de commande `CreateGuidedSetupDraft`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateGuidedSetupDraftRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Identifiant optionnel imposé pour le brouillon.
    pub draft_id: Option<DraftId>,
    /// Nom affichable de la préparation.
    pub name: String,
    /// Projet existant optionnel (aucun requis sur profil vierge).
    pub project_id: Option<ProjectId>,
    /// Identifiant versionné exact du template (ex: `template.reconcile-csv@1`).
    pub template_version_id: String,
    /// Document structuré initial.
    pub document: GuidedSetupDocument,
}

/// Requête de commande `SaveGuidedSetupDraft`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveGuidedSetupDraftRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Brouillon ciblé.
    pub draft_id: DraftId,
    /// Révision attendue pour contrôle optimiste.
    pub expected_revision: Revision,
    /// Nouveau nom optionnel.
    pub name: Option<String>,
    /// Nouveau projet optionnel.
    pub project_id: Option<ProjectId>,
    /// Nouveau document (y compris invalide ; aucun effet métier).
    pub document: GuidedSetupDocument,
}

/// Requête de commande `ValidateGuidedSetup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateGuidedSetupRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Brouillon exact à valider.
    pub draft_id: DraftId,
    /// Révision exacte du brouillon à valider.
    pub expected_revision: Revision,
}

/// Requête de commande `ApplyGuidedSetup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyGuidedSetupRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Brouillon exact à appliquer.
    pub draft_id: DraftId,
    /// Révision exacte du brouillon validé.
    pub expected_revision: Revision,
    /// Identifiant de la validation applicable.
    pub validation_id: Uuid,
    /// Empreinte exacte de l'aperçu vérifié par l'appelant.
    pub preview_digest: Sha256Digest,
    /// Principal actif appliquant le setup (devient owner humain initial).
    pub applied_by_principal_id: String,
}

/// Projection persistée d'un brouillon (`guided_setup_drafts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidedSetupDraftRecord {
    /// Identifiant du brouillon.
    pub draft_id: DraftId,
    /// Nom affichable.
    pub name: String,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// Version exacte du template.
    pub template_version_id: String,
    /// Empreinte `SHA-256` du contenu CAS.
    pub content_hash: Sha256Digest,
    /// État (`draft` ou `applied`).
    pub state: String,
    /// Révision courante.
    pub revision: Revision,
    /// Dernier reçu de validation attaché.
    pub validation_receipt_id: Option<ReceiptId>,
    /// Empreinte d'aperçu connue.
    pub preview_hash: Option<Sha256Digest>,
    /// Reçu d'application une fois figé (`state = 'applied'`).
    pub applied_receipt_id: Option<ReceiptId>,
    /// Acteur créateur.
    pub created_by_actor: String,
    /// Horodatage de création (ms UTC).
    pub created_at_ms: TimestampMs,
    /// Horodatage de dernière sauvegarde (ms UTC).
    pub saved_at_ms: TimestampMs,
}

/// Vue complète d'un brouillon (`GetGuidedSetupDraft`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidedSetupDraftDetail {
    /// Métadonnées persistées.
    pub draft: GuidedSetupDraftRecord,
    /// Document exact lu depuis le CAS.
    pub document: GuidedSetupDocument,
    /// Identifiant d'application si déjà appliqué.
    pub application_id: Option<Uuid>,
    /// Dernière validation enregistrée sur ce brouillon éventuelle.
    pub latest_validation: Option<GuidedSetupValidationRecord>,
}

/// Résultat durable de `CreateGuidedSetupDraft` / `SaveGuidedSetupDraft`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidedSetupDraftResult {
    /// Reçu de commande canonique.
    pub receipt: CommandReceipt,
    /// Brouillon résultant.
    pub draft: GuidedSetupDraftRecord,
    /// Empreinte déterministe d'aperçu recalculée.
    pub preview_digest: Sha256Digest,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Enregistrement append-only d'une validation (`guided_setup_validations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidedSetupValidationRecord {
    /// Identifiant unique de la validation.
    pub validation_id: Uuid,
    /// Brouillon évalué.
    pub draft_id: DraftId,
    /// Révision exacte du brouillon évalué.
    pub draft_revision: Revision,
    /// Empreinte du document évalué.
    pub content_hash: Sha256Digest,
    /// Version de template évaluée.
    pub template_version_id: String,
    /// Empreinte du catalogue au moment de la validation.
    pub catalogue_digest: Sha256Digest,
    /// Verdict (`valid`, `invalid`, `needs_prerequisites`).
    pub status: GuidedValidationStatus,
    /// Diagnostics détaillés.
    pub diagnostics: Vec<GuidedSetupDiagnostic>,
    /// Prérequis manquants observés.
    pub missing_prerequisites: Vec<String>,
    /// Empreinte déterministe d'aperçu liée à cette validation.
    pub preview_digest: Sha256Digest,
    /// Reçu de commande causal.
    pub command_receipt_id: ReceiptId,
    /// Horodatage de validation (ms UTC).
    pub validated_at_ms: TimestampMs,
}

/// Résultat durable de `ValidateGuidedSetup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidedSetupValidationResult {
    /// Reçu de commande canonique.
    pub receipt: CommandReceipt,
    /// Validation immuable persistée.
    pub validation: GuidedSetupValidationRecord,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Enregistrement append-only d'une application (`guided_setup_applications`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidedSetupApplicationRecord {
    /// Identifiant unique de l'application (`draft_id -> application_id`).
    pub application_id: Uuid,
    /// Brouillon appliqué (unique).
    pub draft_id: DraftId,
    /// Révision exacte du brouillon appliqué.
    pub draft_revision: Revision,
    /// Empreinte du document appliqué.
    pub content_hash: Sha256Digest,
    /// Validation exacte utilisée.
    pub validation_id: Uuid,
    /// Empreinte d'aperçu vérifiée à l'application.
    pub preview_digest: Sha256Digest,
    /// Projet créé ou réutilisé.
    pub project_id: Option<ProjectId>,
    /// Goal créé.
    pub goal_id: Option<GoalId>,
    /// Mission créée (en état `ready`, jamais démarrée automatiquement).
    pub mission_id: Option<MissionId>,
    /// Run préparé éventuel (jamais `StartRun` implicite).
    pub prepared_run_id: Option<RunId>,
    /// Références nouvellement créées.
    pub created_refs: Vec<String>,
    /// Références existantes réutilisées.
    pub reused_refs: Vec<String>,
    /// Étapes explicites restantes (ex: `start_run`).
    pub remaining_steps: Vec<String>,
    /// Principal ayant appliqué la préparation.
    pub applied_by_principal_id: String,
    /// Reçu de commande d'origine.
    pub command_receipt_id: ReceiptId,
    /// Horodatage d'application (ms UTC).
    pub applied_at_ms: TimestampMs,
}

/// Résultat durable de `ApplyGuidedSetup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidedSetupApplicationResult {
    /// Reçu de commande canonique.
    pub receipt: CommandReceipt,
    /// Application unique associée au brouillon.
    pub application: GuidedSetupApplicationRecord,
    /// Vrai si rejeu idempotent sur même `command_id`.
    pub replayed: bool,
    /// Vrai si un second `command_id` compatible a retrouvé l'application existante sans recréation.
    pub already_applied_reused: bool,
}

/// Projection déterministe calculée sans mutation ni appel externe (`GetSetupPreview`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupPreview {
    /// Brouillon prévisualisé.
    pub draft_id: DraftId,
    /// Révision exacte prévisualisée.
    pub draft_revision: Revision,
    /// Version de template.
    pub template_version_id: String,
    /// Empreinte du contenu CAS.
    pub content_hash: Sha256Digest,
    /// Empreinte déterministe `SHA-256` de l'aperçu.
    pub preview_digest: Sha256Digest,
    /// Politique modèle effective.
    pub model_policy: GuidedModelPolicy,
    /// Politique de clôture effective.
    pub completion_policy: CompletionPolicy,
    /// Créations prévues lors de `ApplyGuidedSetup`.
    pub planned_creations: Vec<String>,
    /// Réutilisations prévues lors de `ApplyGuidedSetup`.
    pub planned_reuses: Vec<String>,
    /// Sources réellement choisies.
    pub selected_sources: Vec<String>,
    /// Prérequis manquants observés.
    pub missing_prerequisites: Vec<String>,
    /// Étapes qui resteront explicites après `ApplyGuidedSetup` (jamais de `StartRun` implicite).
    pub post_apply_remaining_steps: Vec<String>,
}

struct EnvFacts {
    has_active_provider: bool,
    has_registered_repo: bool,
    has_browser_runtime: bool,
    requested_provider_profile_missing: Option<String>,
}

struct StaticTemplateSpec {
    template_id: &'static str,
    version: u32,
    title: &'static str,
    summary: &'static str,
    workflow_ref: &'static str,
    default_model_policy: GuidedModelPolicy,
    default_completion_policy: CompletionPolicy,
    requires_repository: bool,
    requires_provider: bool,
    requires_browser_runtime: bool,
}

const Q20_TEMPLATES: [StaticTemplateSpec; 6] = [
    StaticTemplateSpec {
        template_id: "template.reconcile-csv",
        version: 1,
        title: "Rapprocher deux exports CSV",
        summary: "Rapprochement déterministe sans modèle, sans dépôt ni agent préalable (GEN-03).",
        workflow_ref: "demo.reconcile.csv",
        default_model_policy: GuidedModelPolicy::Forbidden,
        default_completion_policy: CompletionPolicy::Mechanical,
        requires_repository: false,
        requires_provider: false,
        requires_browser_runtime: false,
    },
    StaticTemplateSpec {
        template_id: "template.replay-rows",
        version: 1,
        title: "Rejouer une procédure publiée ligne par ligne",
        summary: "Rejeu mécanique for_each avec un nouveau CSV (GEN-02/06).",
        workflow_ref: "fixture.rows-replay",
        default_model_policy: GuidedModelPolicy::Forbidden,
        default_completion_policy: CompletionPolicy::Mechanical,
        requires_repository: false,
        requires_provider: false,
        requires_browser_runtime: false,
    },
    StaticTemplateSpec {
        template_id: "template.supervised-report",
        version: 1,
        title: "Rapport avec revue de bloc supervisée",
        summary: "Supervision bornée (au plus 1 appel et 1 USD) sur points de contrôle (GEN-05).",
        workflow_ref: "demo.supervised.report",
        default_model_policy: GuidedModelPolicy::AllowedBounded,
        default_completion_policy: CompletionPolicy::Human,
        requires_repository: false,
        requires_provider: true,
        requires_browser_runtime: false,
    },
    StaticTemplateSpec {
        template_id: "template.learn-browser",
        version: 1,
        title: "Préparer une procédure navigateur",
        summary: "LearnAutomation sous mandat (budget conception 2 USD, GEN-01/02).",
        workflow_ref: "learn.browser",
        default_model_policy: GuidedModelPolicy::AllowedBounded,
        default_completion_policy: CompletionPolicy::Human,
        requires_repository: false,
        requires_provider: true,
        requires_browser_runtime: true,
    },
    StaticTemplateSpec {
        template_id: "template.dev-merge-only",
        version: 1,
        title: "Développer puis intégrer",
        summary: "Parcours développement sans test ni audit imposé (workflow.merge-only).",
        workflow_ref: "workflow.merge-only",
        default_model_policy: GuidedModelPolicy::AllowedBounded,
        default_completion_policy: CompletionPolicy::Human,
        requires_repository: true,
        requires_provider: true,
        requires_browser_runtime: false,
    },
    StaticTemplateSpec {
        template_id: "template.dev-feature",
        version: 1,
        title: "Feature parallèle et intégration décidée",
        summary: "Développement de feature en parallèle avec intégration explicite (workflow.feature).",
        workflow_ref: "workflow.feature",
        default_model_policy: GuidedModelPolicy::AllowedBounded,
        default_completion_policy: CompletionPolicy::Human,
        requires_repository: true,
        requires_provider: true,
        requires_browser_runtime: false,
    },
];

impl UnleashStore {
    /// Crée un brouillon de préparation guidée (`CreateGuidedSetupDraft`).
    ///
    /// # Errors
    /// Refuse un template inconnu, un projet absent, une lignée obsolète ou un conflit d'idempotence.
    pub fn create_guided_setup_draft(
        &self,
        req: CreateGuidedSetupDraftRequest,
    ) -> Result<GuidedSetupDraftResult, StoreError> {
        if find_template_spec(&req.template_version_id).is_none() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!("template guidé inconnu : '{}'", req.template_version_id),
            });
        }
        let command_digest = compute_request_command_digest("CreateGuidedSetupDraft", &req)?;
        if let Some(replayed) = self.try_replay_guided_draft(
            &req.actor_id,
            req.command_id,
            req.authority_generation,
            command_digest,
        )? {
            return Ok(replayed);
        }

        let draft_id = req
            .draft_id
            .unwrap_or_else(|| DraftId::from_uuid(self.config().id_generator.new_uuid()));
        let doc_bytes = unleash_protocol::canonicalize_to_vec(&req.document)?;
        let staged = stage_cas_bytes(
            self,
            &doc_bytes,
            "application/json",
            "guided_setup_draft",
            &draft_id.to_string(),
            "content_hash",
        )?;

        let config = self.config().clone();
        let staged_tx = staged.clone();
        let outcome = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_create_guided_setup_draft(
                tx,
                &config,
                now_ms,
                &req,
                draft_id,
                &staged_tx,
                command_digest,
            )
        });
        match &outcome {
            Ok(res) if !res.replayed => {}
            _ => release_staged_pin(self, &staged),
        }
        outcome
    }

    /// Sauvegarde une nouvelle révision d'un brouillon guidé (`SaveGuidedSetupDraft`).
    ///
    /// Refuse toute modification si le brouillon est déjà appliqué (`APPLIED_DRAFT_IMMUTABLE`).
    ///
    /// # Errors
    /// Retourne `ContractViolation/APPLIED_DRAFT_IMMUTABLE` sur un brouillon appliqué,
    /// [`StoreError::RevisionConflict`] si la révision diverge, ou [`StoreError::NotFound`].
    pub fn save_guided_setup_draft(
        &self,
        req: SaveGuidedSetupDraftRequest,
    ) -> Result<GuidedSetupDraftResult, StoreError> {
        let command_digest = compute_request_command_digest("SaveGuidedSetupDraft", &req)?;
        if let Some(replayed) = self.try_replay_guided_draft(
            &req.actor_id,
            req.command_id,
            req.authority_generation,
            command_digest,
        )? {
            return Ok(replayed);
        }

        // Vérification préliminaire de l'état `applied` avant écriture CAS inutile.
        self.read_snapshot(|conn, _| {
            let existing = read_draft_record_conn(conn, req.draft_id)?;
            if existing.state == "applied" {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::AppliedDraftImmutable),
                    message: format!(
                        "le brouillon guidé {} est déjà appliqué et immuable",
                        req.draft_id
                    ),
                });
            }
            Ok(())
        })?;

        let doc_bytes = unleash_protocol::canonicalize_to_vec(&req.document)?;
        let staged = stage_cas_bytes(
            self,
            &doc_bytes,
            "application/json",
            "guided_setup_draft",
            &req.draft_id.to_string(),
            "content_hash",
        )?;

        let config = self.config().clone();
        let staged_tx = staged.clone();
        let outcome = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_save_guided_setup_draft(tx, &config, now_ms, req, &staged_tx, command_digest)
        });
        match &outcome {
            Ok(res) if !res.replayed => {}
            _ => release_staged_pin(self, &staged),
        }
        outcome
    }

    /// Valide de manière déterministe un brouillon guidé et append `guided_setup_validations` (`ValidateGuidedSetup`).
    ///
    /// # Errors
    /// Refuse un brouillon introuvable, une révision obsolète ou une lignée/idempotence invalide.
    pub fn validate_guided_setup(
        &self,
        req: ValidateGuidedSetupRequest,
    ) -> Result<GuidedSetupValidationResult, StoreError> {
        let command_digest = compute_request_command_digest("ValidateGuidedSetup", &req)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_validate_guided_setup(tx, &config, now_ms, &req, command_digest)
        })
    }

    /// Applique atomiquement un brouillon guidé validé sans jamais lancer `StartRun` (`ApplyGuidedSetup`).
    ///
    /// Garantit l'unicité métier `draft_id -> application_id` : un second `command_id` compatible
    /// retrouve l'application existante sans recréation ; un digest incompatible retourne
    /// `ContractViolation/APPLIED_DRAFT_CONFLICT`.
    ///
    /// # Errors
    /// Refuse un brouillon non validé, un `preview_digest` divergent (`APPLIED_DRAFT_CONFLICT`),
    /// une révision obsolète ou un principal inactif.
    pub fn apply_guided_setup(
        &self,
        req: ApplyGuidedSetupRequest,
    ) -> Result<GuidedSetupApplicationResult, StoreError> {
        let command_digest = compute_request_command_digest("ApplyGuidedSetup", &req)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_apply_guided_setup(tx, &config, now_ms, &req, command_digest)
        })
    }

    /// Liste le catalogue Q-20 des templates guidés avec recommandation déterministe (`ListGuidedTemplates`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture échoue.
    pub fn list_guided_templates(
        &self,
        query: ListGuidedTemplatesQuery,
    ) -> Result<SnapshotProjection<GuidedTemplatePage>, StoreError> {
        self.project_snapshot(move |conn| list_guided_templates_conn(conn, &query))
    }

    /// Lit un brouillon guidé exact, son document CAS et son état d'application (`GetGuidedSetupDraft`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si absent ou [`StoreError::EvidenceUnavailable`] si le CAS manque.
    pub fn get_guided_setup_draft(
        &self,
        draft_id: DraftId,
    ) -> Result<SnapshotProjection<GuidedSetupDraftDetail>, StoreError> {
        let config = self.config().clone();
        self.project_snapshot(move |conn| read_draft_detail_conn(conn, &config, draft_id))
    }

    /// Lit un rapport de validation guidée exact (`GetGuidedSetupValidation`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si absent.
    pub fn get_guided_setup_validation(
        &self,
        validation_id: Uuid,
    ) -> Result<SnapshotProjection<GuidedSetupValidationRecord>, StoreError> {
        self.project_snapshot(move |conn| read_validation_conn(conn, validation_id))
    }

    /// Calcule en lecture seule un aperçu déterministe et son `preview_digest` (`GetSetupPreview`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si le brouillon est absent.
    pub fn get_setup_preview(
        &self,
        draft_id: DraftId,
    ) -> Result<SnapshotProjection<SetupPreview>, StoreError> {
        let config = self.config().clone();
        self.project_snapshot(move |conn| compute_setup_preview_conn(conn, &config, draft_id))
    }

    fn try_replay_guided_draft(
        &self,
        actor_id: &ActorId,
        command_id: CommandId,
        authority_generation: AuthorityGeneration,
        command_digest: Sha256Digest,
    ) -> Result<Option<GuidedSetupDraftResult>, StoreError> {
        let config = self.config().clone();
        self.read_snapshot(|conn, _| {
            let Some(receipt) = check_command_replay_conn(
                conn,
                actor_id,
                command_id,
                authority_generation,
                command_digest,
            )?
            else {
                return Ok(None);
            };
            let draft_uuid = parse_prefixed_uuid(receipt.result_ref.as_deref(), "guided-draft:")?;
            let draft_id = DraftId::from_uuid(draft_uuid);
            let draft = read_draft_record_conn(conn, draft_id)?;
            let preview = compute_setup_preview_conn(conn, &config, draft_id)?;
            Ok(Some(GuidedSetupDraftResult {
                receipt,
                draft,
                preview_digest: preview.preview_digest,
                replayed: true,
            }))
        })
    }
}

fn tx_create_guided_setup_draft(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    req: &CreateGuidedSetupDraftRequest,
    draft_id: DraftId,
    staged: &StagedCasObject,
    command_digest: Sha256Digest,
) -> Result<GuidedSetupDraftResult, StoreError> {
    if let Some(receipt) = check_command_replay_tx(
        tx,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        command_digest,
    )? {
        let id = DraftId::from_uuid(parse_prefixed_uuid(
            receipt.result_ref.as_deref(),
            "guided-draft:",
        )?);
        let draft = read_draft_record_conn(tx, id)?;
        let preview = compute_setup_preview_conn(tx, config, id)?;
        return Ok(GuidedSetupDraftResult {
            receipt,
            draft,
            preview_digest: preview.preview_digest,
            replayed: true,
        });
    }

    if let Some(project_id) = req.project_id {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE project_id = ?1)",
            [project_id.to_string()],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(StoreError::NotFound(format!(
                "projet {project_id} introuvable"
            )));
        }
    }

    let content_hash = publish_staged_cas_tx(tx, config, now_ms, staged)?;
    let env = read_env_facts_for_doc_conn(tx, Some(&req.document))?;
    let preview = build_setup_preview(
        draft_id,
        Revision::new(1),
        &req.template_version_id,
        req.project_id,
        &req.document,
        content_hash,
        &env,
    )?;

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
            command_type: "CreateGuidedSetupDraft",
            aggregate_type: "guided_setup_draft",
            aggregate_id: draft_id.as_uuid(),
            project_id: req.project_id,
            new_revision: Revision::new(1),
            event_type: "GuidedSetupDraftCreated",
            event_payload: json!({
                "draft_id": draft_id,
                "template_version_id": req.template_version_id,
                "content_hash": content_hash.as_prefixed_str(),
                "preview_digest": preview.preview_digest.as_prefixed_str(),
            }),
            sensitivity: Sensitivity::Project,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(format!("guided-draft:{draft_id}")),
        },
    )?;

    tx.execute(
        "INSERT INTO guided_setup_drafts(
            draft_id, name, project_id, template_version_id, content_hash,
            state, revision, validation_receipt_id, preview_hash, applied_receipt_id,
            created_by_actor, created_at_ms, saved_at_ms
         ) VALUES(?1, ?2, ?3, ?4, ?5, 'draft', 1, NULL, ?6, NULL, ?7, ?8, ?8)",
        params![
            draft_id.to_string(),
            req.name,
            req.project_id.map(|id| id.to_string()),
            req.template_version_id,
            content_hash.as_prefixed_str(),
            preview.preview_digest.as_prefixed_str(),
            req.actor_id.as_str(),
            now_ms.as_i64(),
        ],
    )?;

    let draft = read_draft_record_conn(tx, draft_id)?;
    Ok(GuidedSetupDraftResult {
        receipt: committed.receipt,
        draft,
        preview_digest: preview.preview_digest,
        replayed: false,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique SaveGuidedSetupDraft : garde applied, révision optimiste et invalidation validation"
)]
fn tx_save_guided_setup_draft(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    req: SaveGuidedSetupDraftRequest,
    staged: &StagedCasObject,
    command_digest: Sha256Digest,
) -> Result<GuidedSetupDraftResult, StoreError> {
    if let Some(receipt) = check_command_replay_tx(
        tx,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        command_digest,
    )? {
        let draft = read_draft_record_conn(tx, req.draft_id)?;
        let preview = compute_setup_preview_conn(tx, config, req.draft_id)?;
        return Ok(GuidedSetupDraftResult {
            receipt,
            draft,
            preview_digest: preview.preview_digest,
            replayed: true,
        });
    }

    let current = read_draft_record_conn(tx, req.draft_id)?;
    if current.state == "applied" {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::AppliedDraftImmutable),
            message: format!(
                "le brouillon guidé {} est déjà appliqué et immuable",
                req.draft_id
            ),
        });
    }
    if current.revision != req.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: current.revision,
            expected_revision: req.expected_revision,
            command_id: Some(req.command_id),
        });
    }

    let next_name = req.name.unwrap_or(current.name);
    let next_project = req.project_id.or(current.project_id);
    if let Some(project_id) = next_project {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE project_id = ?1)",
            [project_id.to_string()],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(StoreError::NotFound(format!(
                "projet {project_id} introuvable"
            )));
        }
    }

    let content_hash = publish_staged_cas_tx(tx, config, now_ms, staged)?;
    let next_rev = Revision::new(current.revision.as_u64().saturating_add(1));
    let env = read_env_facts_for_doc_conn(tx, Some(&req.document))?;
    let preview = build_setup_preview(
        req.draft_id,
        next_rev,
        &current.template_version_id,
        next_project,
        &req.document,
        content_hash,
        &env,
    )?;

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
            command_type: "SaveGuidedSetupDraft",
            aggregate_type: "guided_setup_draft",
            aggregate_id: req.draft_id.as_uuid(),
            project_id: next_project,
            new_revision: next_rev,
            event_type: "GuidedSetupDraftSaved",
            event_payload: json!({
                "draft_id": req.draft_id,
                "revision": next_rev,
                "content_hash": content_hash.as_prefixed_str(),
                "preview_digest": preview.preview_digest.as_prefixed_str(),
            }),
            sensitivity: Sensitivity::Project,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(format!("guided-draft:{}", req.draft_id)),
        },
    )?;

    tx.execute(
        "UPDATE guided_setup_drafts
            SET name = ?1, project_id = ?2, content_hash = ?3, revision = ?4,
                validation_receipt_id = NULL, preview_hash = ?5, saved_at_ms = ?6
          WHERE draft_id = ?7",
        params![
            next_name,
            next_project.map(|id| id.to_string()),
            content_hash.as_prefixed_str(),
            i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
            preview.preview_digest.as_prefixed_str(),
            now_ms.as_i64(),
            req.draft_id.to_string(),
        ],
    )?;

    let draft = read_draft_record_conn(tx, req.draft_id)?;
    Ok(GuidedSetupDraftResult {
        receipt: committed.receipt,
        draft,
        preview_digest: preview.preview_digest,
        replayed: false,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique ValidateGuidedSetup : contrôles déterministes Q-20 et append guided_setup_validations"
)]
fn tx_validate_guided_setup(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    req: &ValidateGuidedSetupRequest,
    command_digest: Sha256Digest,
) -> Result<GuidedSetupValidationResult, StoreError> {
    if let Some(receipt) = check_command_replay_tx(
        tx,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        command_digest,
    )? {
        let val_id = parse_prefixed_uuid(receipt.result_ref.as_deref(), "guided-validation:")?;
        let validation = read_validation_conn(tx, val_id)?;
        return Ok(GuidedSetupValidationResult {
            receipt,
            validation,
            replayed: true,
        });
    }

    let draft = read_draft_record_conn(tx, req.draft_id)?;
    if draft.revision != req.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: draft.revision,
            expected_revision: req.expected_revision,
            command_id: Some(req.command_id),
        });
    }

    let document = read_draft_document_conn(tx, config, draft.content_hash)?;
    let env = read_env_facts_for_doc_conn(tx, Some(&document))?;
    let preview = build_setup_preview(
        draft.draft_id,
        draft.revision,
        &draft.template_version_id,
        draft.project_id,
        &document,
        draft.content_hash,
        &env,
    )?;

    let mut diagnostics = Vec::new();
    let missing_prereqs = preview.missing_prerequisites.clone();
    if document.goal_title.trim().is_empty() {
        diagnostics.push(GuidedSetupDiagnostic {
            code: "GOAL_TITLE_REQUIRED".to_owned(),
            path: "document.goal_title".to_owned(),
            severity: "error".to_owned(),
            message: "l'intitulé de l'objectif ne peut pas être vide".to_owned(),
        });
    }
    if document.goal_criteria.is_empty() {
        diagnostics.push(GuidedSetupDiagnostic {
            code: "GOAL_CRITERIA_REQUIRED".to_owned(),
            path: "document.goal_criteria".to_owned(),
            severity: "error".to_owned(),
            message: "au moins un critère de fin explicite est requis".to_owned(),
        });
    }
    if document.model_policy == GuidedModelPolicy::Forbidden
        && document.completion_policy == CompletionPolicy::OwnerAgent
    {
        diagnostics.push(GuidedSetupDiagnostic {
            code: "AUTOMATION_MODE_POLICY_MISMATCH".to_owned(),
            path: "document.completion_policy".to_owned(),
            severity: "error".to_owned(),
            message: "le mode forbidden interdit completion_policy=owner_agent".to_owned(),
        });
    } else if document.completion_policy == CompletionPolicy::OwnerAgent {
        diagnostics.push(GuidedSetupDiagnostic {
            code: "OWNER_AGENT_REQUIRED".to_owned(),
            path: "document.completion_policy".to_owned(),
            severity: "error".to_owned(),
            message: "la préparation guidée crée des objectifs/missions propriété utilisateur (sans owner_agent_id) et interdit completion_policy=owner_agent".to_owned(),
        });
    }
    if document.universal_llm_judge_requested {
        diagnostics.push(GuidedSetupDiagnostic {
            code: "UNIVERSAL_LLM_JUDGE_FORBIDDEN".to_owned(),
            path: "document.universal_llm_judge_requested".to_owned(),
            severity: "error".to_owned(),
            message: "un template ne peut ajouter un juge qualité LLM universel".to_owned(),
        });
    }

    let has_errors = diagnostics.iter().any(|d| d.severity == "error");
    let status = if has_errors {
        GuidedValidationStatus::Invalid
    } else if !missing_prereqs.is_empty() {
        GuidedValidationStatus::NeedsPrerequisites
    } else {
        GuidedValidationStatus::Valid
    };

    let catalogue_digest = compute_catalogue_digest()?;
    let validation_id = config.id_generator.new_uuid();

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
            command_type: "ValidateGuidedSetup",
            aggregate_type: "guided_setup_draft",
            aggregate_id: draft.draft_id.as_uuid(),
            project_id: draft.project_id,
            new_revision: draft.revision,
            event_type: "GuidedSetupValidated",
            event_payload: json!({
                "validation_id": validation_id,
                "draft_id": draft.draft_id,
                "draft_revision": draft.revision,
                "status": status.as_str(),
                "preview_digest": preview.preview_digest.as_prefixed_str(),
            }),
            sensitivity: Sensitivity::Project,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(format!("guided-validation:{validation_id}")),
        },
    )?;

    tx.execute(
        "INSERT INTO guided_setup_validations(
            validation_id, draft_id, draft_revision, content_hash, template_version_id,
            catalogue_digest, status, diagnostics_json, missing_prerequisites_json,
            preview_digest, command_receipt_id, validated_at_ms
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            validation_id.to_string(),
            draft.draft_id.to_string(),
            i64::try_from(draft.revision.as_u64()).unwrap_or(i64::MAX),
            draft.content_hash.as_prefixed_str(),
            draft.template_version_id,
            catalogue_digest.as_prefixed_str(),
            status.as_str(),
            serde_json::to_string(&diagnostics)?,
            serde_json::to_string(&missing_prereqs)?,
            preview.preview_digest.as_prefixed_str(),
            committed.receipt.receipt_id.to_string(),
            now_ms.as_i64(),
        ],
    )?;

    if draft.state == "draft" {
        tx.execute(
            "UPDATE guided_setup_drafts
                SET validation_receipt_id = ?1, preview_hash = ?2
              WHERE draft_id = ?3 AND state = 'draft'",
            params![
                committed.receipt.receipt_id.to_string(),
                preview.preview_digest.as_prefixed_str(),
                draft.draft_id.to_string(),
            ],
        )?;
    }

    let validation = read_validation_conn(tx, validation_id)?;
    Ok(GuidedSetupValidationResult {
        receipt: committed.receipt,
        validation,
        replayed: false,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique ApplyGuidedSetup : unicité draft->application, vérification preview_digest et matérialisation sans StartRun"
)]
fn tx_apply_guided_setup(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    req: &ApplyGuidedSetupRequest,
    command_digest: Sha256Digest,
) -> Result<GuidedSetupApplicationResult, StoreError> {
    if let Some(receipt) = check_command_replay_tx(
        tx,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        command_digest,
    )? {
        let app_id = parse_prefixed_uuid(receipt.result_ref.as_deref(), "guided-application:")?;
        let application = read_application_by_id_conn(tx, app_id)?;
        return Ok(GuidedSetupApplicationResult {
            receipt,
            application,
            replayed: true,
            already_applied_reused: false,
        });
    }

    let draft = read_draft_record_conn(tx, req.draft_id)?;
    let _ = require_active_principal_tx(tx, &req.applied_by_principal_id)?;

    // Unicité métier `draft_id -> application_id` (F004 R6).
    if let Some(existing_app) = read_application_by_draft_conn(tx, req.draft_id)? {
        if existing_app.draft_revision == req.expected_revision
            && existing_app.preview_digest == req.preview_digest
            && existing_app.validation_id == req.validation_id
        {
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
                    command_type: "ApplyGuidedSetup",
                    aggregate_type: "guided_setup_draft",
                    aggregate_id: draft.draft_id.as_uuid(),
                    project_id: existing_app.project_id,
                    new_revision: draft.revision,
                    event_type: "GuidedSetupApplicationReused",
                    event_payload: json!({
                        "application_id": existing_app.application_id,
                        "draft_id": req.draft_id,
                        "preview_digest": existing_app.preview_digest.as_prefixed_str(),
                    }),
                    sensitivity: Sensitivity::Project,
                    receipt_state: ReceiptState::Completed,
                    result_ref: Some(format!(
                        "guided-application:{}",
                        existing_app.application_id
                    )),
                },
            )?;
            return Ok(GuidedSetupApplicationResult {
                receipt: committed.receipt,
                application: existing_app,
                replayed: false,
                already_applied_reused: true,
            });
        }
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::AppliedDraftConflict),
            message: format!(
                "le brouillon {} est déjà appliqué sous l'application {} avec un digest/révision différent",
                req.draft_id, existing_app.application_id
            ),
        });
    }

    if draft.revision != req.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: draft.revision,
            expected_revision: req.expected_revision,
            command_id: Some(req.command_id),
        });
    }

    let validation = read_validation_conn(tx, req.validation_id)?;
    if validation.draft_id != draft.draft_id
        || validation.draft_revision != draft.revision
        || validation.content_hash != draft.content_hash
        || validation.status != GuidedValidationStatus::Valid
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ValidationMissing),
            message: format!(
                "la validation {} n'est pas valide pour la révision {} du brouillon {}",
                req.validation_id, draft.revision, draft.draft_id
            ),
        });
    }

    let document = read_draft_document_conn(tx, config, draft.content_hash)?;
    let env = read_env_facts_for_doc_conn(tx, Some(&document))?;
    let recomputed = build_setup_preview(
        draft.draft_id,
        draft.revision,
        &draft.template_version_id,
        draft.project_id,
        &document,
        draft.content_hash,
        &env,
    )?;
    if recomputed.preview_digest != req.preview_digest
        || validation.preview_digest != req.preview_digest
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::AppliedDraftConflict),
            message: "le preview_digest fourni ne correspond pas à l'aperçu recalculé".to_owned(),
        });
    }

    let mut created_refs = Vec::new();
    let mut reused_refs = Vec::new();

    let project_id = if let Some(pid) = draft.project_id {
        reused_refs.push(format!("project:{pid}"));
        pid
    } else {
        let new_pid = ProjectId::from_uuid(config.id_generator.new_uuid());
        let proj_name = if draft.name.trim().is_empty() {
            document.goal_title.clone()
        } else {
            draft.name.clone()
        };
        tx.execute(
            "INSERT INTO projects(
                project_id, name, weight, state, revision, created_at_ms,
                description, primary_root_path, sources_json, repositories_json,
                settings_json, updated_at_ms
             ) VALUES(?1, ?2, 1, 'active', 1, ?3, ?4, NULL, ?5, '[]', '{}', ?3)",
            params![
                new_pid.to_string(),
                proj_name,
                now_ms.as_i64(),
                document.goal_title,
                serde_json::to_string(&document.sources)?,
            ],
        )?;
        created_refs.push(format!("project:{new_pid}"));
        new_pid
    };

    let goal_id = GoalId::from_uuid(config.id_generator.new_uuid());
    tx.execute(
        "INSERT INTO goals(
            goal_id, project_id, owner_kind, owner_user_id, owner_agent_id,
            owner_epoch, completion_policy, state, definition_ref, revision, created_at_ms
         ) VALUES(?1, ?2, 'user', ?3, NULL, 0, ?4, 'active', ?5, 1, ?6)",
        params![
            goal_id.to_string(),
            project_id.to_string(),
            req.applied_by_principal_id,
            document.completion_policy.as_str(),
            draft.content_hash.as_prefixed_str(),
            now_ms.as_i64(),
        ],
    )?;
    created_refs.push(format!("goal:{goal_id}"));

    let mission_id = MissionId::from_uuid(config.id_generator.new_uuid());
    tx.execute(
        "INSERT INTO missions(
            mission_id, goal_id, project_id, owner_kind, owner_user_id, owner_agent_id,
            completion_policy, leader_agent_id, worktree_id, state, revision
         ) VALUES(?1, ?2, ?3, 'user', ?4, NULL, ?5, NULL, NULL, 'ready', 1)",
        params![
            mission_id.to_string(),
            goal_id.to_string(),
            project_id.to_string(),
            req.applied_by_principal_id,
            document.completion_policy.as_str(),
        ],
    )?;
    created_refs.push(format!("mission:{mission_id}"));

    // Jamais de `StartRun` implicite : la préparation laisse explicitement `start_run` à l'utilisateur.
    let remaining_steps = recomputed.post_apply_remaining_steps;
    let application_id = config.id_generator.new_uuid();
    let next_draft_rev = Revision::new(draft.revision.as_u64().saturating_add(1));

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
            command_type: "ApplyGuidedSetup",
            aggregate_type: "guided_setup_draft",
            aggregate_id: draft.draft_id.as_uuid(),
            project_id: Some(project_id),
            new_revision: next_draft_rev,
            event_type: "GuidedSetupApplied",
            event_payload: json!({
                "application_id": application_id,
                "draft_id": draft.draft_id,
                "project_id": project_id,
                "goal_id": goal_id,
                "mission_id": mission_id,
                "prepared_run_id": Value::Null,
                "preview_digest": req.preview_digest.as_prefixed_str(),
                "remaining_steps": remaining_steps,
            }),
            sensitivity: Sensitivity::Project,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(format!("guided-application:{application_id}")),
        },
    )?;

    tx.execute(
        "INSERT INTO guided_setup_applications(
            application_id, draft_id, draft_revision, content_hash, validation_id,
            preview_digest, project_id, goal_id, mission_id, prepared_run_id,
            created_refs_json, reused_refs_json, remaining_steps_json,
            applied_by_principal_id, command_receipt_id, applied_at_ms
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![
            application_id.to_string(),
            draft.draft_id.to_string(),
            i64::try_from(draft.revision.as_u64()).unwrap_or(i64::MAX),
            draft.content_hash.as_prefixed_str(),
            req.validation_id.to_string(),
            req.preview_digest.as_prefixed_str(),
            project_id.to_string(),
            goal_id.to_string(),
            mission_id.to_string(),
            serde_json::to_string(&created_refs)?,
            serde_json::to_string(&reused_refs)?,
            serde_json::to_string(&remaining_steps)?,
            req.applied_by_principal_id,
            committed.receipt.receipt_id.to_string(),
            now_ms.as_i64(),
        ],
    )?;

    tx.execute(
        "UPDATE guided_setup_drafts
            SET state = 'applied', applied_receipt_id = ?1, preview_hash = ?2,
                project_id = ?3, revision = ?4, saved_at_ms = ?5
          WHERE draft_id = ?6",
        params![
            committed.receipt.receipt_id.to_string(),
            req.preview_digest.as_prefixed_str(),
            project_id.to_string(),
            i64::try_from(next_draft_rev.as_u64()).unwrap_or(i64::MAX),
            now_ms.as_i64(),
            draft.draft_id.to_string(),
        ],
    )?;

    let application = read_application_by_id_conn(tx, application_id)?;
    Ok(GuidedSetupApplicationResult {
        receipt: committed.receipt,
        application,
        replayed: false,
        already_applied_reused: false,
    })
}

fn list_guided_templates_conn(
    conn: &Connection,
    query: &ListGuidedTemplatesQuery,
) -> Result<GuidedTemplatePage, StoreError> {
    let env = read_env_facts_conn(conn)?;
    let mut templates = Vec::with_capacity(Q20_TEMPLATES.len());
    for spec in &Q20_TEMPLATES {
        if let Some(filter_policy) = query.model_policy
            && spec.default_model_policy != filter_policy
        {
            continue;
        }
        templates.push(build_template_descriptor(spec, &env)?);
    }

    // Recommandation déterministe Q-20 sans appel modèle :
    // 1) `template.reconcile-csv` toujours en tête sur profil vierge ;
    // 2) sans fournisseur actif, `forbidden` avant les autres ;
    // 3) sans dépôt enregistré, les templates dev restent accessibles mais non recommandés.
    templates.sort_by_key(|tpl| {
        let virgin_first = u8::from(tpl.template_id != "template.reconcile-csv");
        let rec_rank = u8::from(!tpl.recommended);
        let forbidden_rank = if env.has_active_provider {
            0
        } else {
            u8::from(tpl.default_model_policy != GuidedModelPolicy::Forbidden)
        };
        let missing_count = tpl.missing_prerequisites.len();
        (
            virgin_first,
            rec_rank,
            forbidden_rank,
            missing_count,
            tpl.template_id.clone(),
        )
    });

    let total = templates.len();
    let offset = usize::try_from(query.offset.unwrap_or(0)).unwrap_or(0);
    let limit = usize::try_from(bounded_limit(
        query.limit,
        DEFAULT_PAGE_LIMIT,
        MAX_PAGE_LIMIT,
    ))
    .unwrap_or(usize::from(u16::MAX));
    let paged: Vec<GuidedTemplateDescriptor> =
        templates.into_iter().skip(offset).take(limit).collect();
    let next_offset = compute_next_offset(
        i64::try_from(offset).unwrap_or(0),
        paged.len(),
        i64::try_from(total).unwrap_or(0),
    );
    Ok(GuidedTemplatePage {
        items: paged,
        catalogue_digest: compute_catalogue_digest()?,
        total: u64::try_from(total).unwrap_or(0),
        next_offset,
    })
}

fn build_template_descriptor(
    spec: &StaticTemplateSpec,
    env: &EnvFacts,
) -> Result<GuidedTemplateDescriptor, StoreError> {
    let mut missing = Vec::new();
    if spec.requires_provider && !env.has_active_provider {
        missing.push("active_provider_profile".to_owned());
    }
    if spec.requires_repository && !env.has_registered_repo {
        missing.push("registered_repository".to_owned());
    }
    if spec.requires_browser_runtime && !env.has_browser_runtime {
        missing.push("browser_runtime_prepared".to_owned());
    }
    let recommended = if spec.requires_repository && !env.has_registered_repo {
        false
    } else if !env.has_active_provider {
        spec.default_model_policy == GuidedModelPolicy::Forbidden
    } else {
        missing.is_empty()
    };
    let digest = canonical_sha256(&json!({
        "template_id": spec.template_id,
        "version": spec.version,
        "workflow_ref": spec.workflow_ref,
        "default_model_policy": spec.default_model_policy.as_str(),
        "default_completion_policy": spec.default_completion_policy.as_str(),
        "requires_repository": spec.requires_repository,
        "requires_provider": spec.requires_provider,
        "requires_browser_runtime": spec.requires_browser_runtime,
    }))?;
    Ok(GuidedTemplateDescriptor {
        template_id: spec.template_id.to_owned(),
        template_version_id: format!("{}@{}", spec.template_id, spec.version),
        version: spec.version,
        digest,
        scope: "global".to_owned(),
        read_only: true,
        title: spec.title.to_owned(),
        summary: spec.summary.to_owned(),
        workflow_ref: spec.workflow_ref.to_owned(),
        default_model_policy: spec.default_model_policy,
        default_completion_policy: spec.default_completion_policy,
        requires_repository: spec.requires_repository,
        requires_provider: spec.requires_provider,
        requires_browser_runtime: spec.requires_browser_runtime,
        recommended,
        accessible: true,
        missing_prerequisites: missing,
    })
}

fn compute_catalogue_digest() -> Result<Sha256Digest, StoreError> {
    let ids: Vec<String> = Q20_TEMPLATES
        .iter()
        .map(|s| format!("{}@{}", s.template_id, s.version))
        .collect();
    Ok(canonical_sha256(&json!({ "q20_templates": ids }))?)
}

fn find_template_spec(template_version_id: &str) -> Option<&'static StaticTemplateSpec> {
    Q20_TEMPLATES.iter().find(|spec| {
        template_version_id == spec.template_id
            || template_version_id == format!("{}@{}", spec.template_id, spec.version)
    })
}

fn read_env_facts_conn(conn: &Connection) -> Result<EnvFacts, StoreError> {
    read_env_facts_for_doc_conn(conn, None)
}

fn read_env_facts_for_doc_conn(
    conn: &Connection,
    doc: Option<&GuidedSetupDocument>,
) -> Result<EnvFacts, StoreError> {
    let has_active_provider: bool =
        conn.query_row("SELECT EXISTS(SELECT 1 FROM provider_profiles)", [], |r| {
            r.get(0)
        })?;
    let has_registered_repo: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM projects
             WHERE state = 'active'
               AND json_valid(repositories_json)
               AND json_array_length(repositories_json) > 0
         )",
        [],
        |r| r.get(0),
    )?;
    let has_browser_runtime: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM registry_versions
             WHERE entry_kind = 'technical_resource'
               AND entry_id LIKE 'browser.runtime%'
               AND publication_state = 'published'
         )",
        [],
        |r| r.get(0),
    )?;
    let requested_provider_profile_missing = if let Some(d) = doc
        && d.model_policy == GuidedModelPolicy::AllowedBounded
        && let Some(ref prof_ref) = d.provider_profile_ref
    {
        let prof_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM provider_profiles WHERE profile_version_ref = ?1)",
            [prof_ref.as_str()],
            |r| r.get(0),
        )?;
        if prof_exists {
            None
        } else {
            Some(prof_ref.clone())
        }
    } else {
        None
    };
    Ok(EnvFacts {
        has_active_provider,
        has_registered_repo,
        has_browser_runtime,
        requested_provider_profile_missing,
    })
}

fn build_setup_preview(
    draft_id: DraftId,
    draft_revision: Revision,
    template_version_id: &str,
    project_id: Option<ProjectId>,
    document: &GuidedSetupDocument,
    content_hash: Sha256Digest,
    env: &EnvFacts,
) -> Result<SetupPreview, StoreError> {
    let spec =
        find_template_spec(template_version_id).ok_or_else(|| StoreError::InvalidArgument {
            reason: None,
            message: format!("template guidé inconnu : '{template_version_id}'"),
        })?;
    let mut planned_creations = Vec::new();
    let mut planned_reuses = Vec::new();
    if let Some(pid) = project_id {
        planned_reuses.push(format!("project:{pid}"));
    } else {
        planned_creations.push("project:new".to_owned());
    }
    planned_creations.push("goal:new".to_owned());
    planned_creations.push("mission:new".to_owned());

    let mut missing_prerequisites = Vec::new();
    if (spec.requires_provider || document.model_policy == GuidedModelPolicy::AllowedBounded)
        && !env.has_active_provider
    {
        missing_prerequisites.push("active_provider_profile".to_owned());
    }
    if let Some(ref prof_ref) = env.requested_provider_profile_missing {
        missing_prerequisites.push(format!("provider_profile:{prof_ref}"));
    }
    if spec.requires_repository && !env.has_registered_repo {
        missing_prerequisites.push("registered_repository".to_owned());
    }
    if spec.requires_browser_runtime && !env.has_browser_runtime {
        missing_prerequisites.push("browser_runtime_prepared".to_owned());
    }
    missing_prerequisites.sort();
    missing_prerequisites.dedup();

    let post_apply_remaining_steps = vec![
        "create_run_from_published_source".to_owned(),
        "start_run".to_owned(),
    ];

    let preview_digest = canonical_sha256(&json!({
        "draft_id": draft_id,
        "draft_revision": draft_revision,
        "template_version_id": template_version_id,
        "content_hash": content_hash.as_prefixed_str(),
        "project_id": project_id,
        "model_policy": document.model_policy.as_str(),
        "completion_policy": document.completion_policy.as_str(),
        "planned_creations": planned_creations,
        "planned_reuses": planned_reuses,
        "selected_sources": document.sources,
        "missing_prerequisites": missing_prerequisites,
        "post_apply_remaining_steps": post_apply_remaining_steps,
    }))?;

    Ok(SetupPreview {
        draft_id,
        draft_revision,
        template_version_id: template_version_id.to_owned(),
        content_hash,
        preview_digest,
        model_policy: document.model_policy,
        completion_policy: document.completion_policy,
        planned_creations,
        planned_reuses,
        selected_sources: document.sources.clone(),
        missing_prerequisites,
        post_apply_remaining_steps,
    })
}

fn compute_setup_preview_conn(
    conn: &Connection,
    config: &StoreConfig,
    draft_id: DraftId,
) -> Result<SetupPreview, StoreError> {
    let draft = read_draft_record_conn(conn, draft_id)?;
    let document = read_draft_document_conn(conn, config, draft.content_hash)?;
    let env = read_env_facts_for_doc_conn(conn, Some(&document))?;
    build_setup_preview(
        draft.draft_id,
        draft.revision,
        &draft.template_version_id,
        draft.project_id,
        &document,
        draft.content_hash,
        &env,
    )
}

fn read_draft_document_conn(
    conn: &Connection,
    config: &StoreConfig,
    content_hash: Sha256Digest,
) -> Result<GuidedSetupDocument, StoreError> {
    let bytes = read_verified_object_bytes_conn(conn, config, content_hash)?;
    serde_json::from_slice(&bytes).map_err(StoreError::from)
}

fn read_draft_record_conn(
    conn: &Connection,
    draft_id: DraftId,
) -> Result<GuidedSetupDraftRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT draft_id, name, project_id, template_version_id, content_hash,
                    state, revision, validation_receipt_id, preview_hash, applied_receipt_id,
                    created_by_actor, created_at_ms, saved_at_ms
               FROM guided_setup_drafts
              WHERE draft_id = ?1",
            [draft_id.to_string()],
            map_draft_row,
        )
        .optional()?;
    match row {
        Some(Ok(rec)) => Ok(rec),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!(
            "brouillon guidé {draft_id} introuvable"
        ))),
    }
}

fn read_draft_detail_conn(
    conn: &Connection,
    config: &StoreConfig,
    draft_id: DraftId,
) -> Result<GuidedSetupDraftDetail, StoreError> {
    let draft = read_draft_record_conn(conn, draft_id)?;
    let document = read_draft_document_conn(conn, config, draft.content_hash)?;
    let application_id = read_application_by_draft_conn(conn, draft_id)?.map(|a| a.application_id);
    let latest_val_id: Option<String> = conn
        .query_row(
            "SELECT validation_id FROM guided_setup_validations
              WHERE draft_id = ?1
              ORDER BY validated_at_ms DESC, validation_id DESC
              LIMIT 1",
            [draft_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    let latest_validation = match latest_val_id {
        Some(id_str) => Some(read_validation_conn(conn, parse_uuid(&id_str)?)?),
        None => None,
    };
    Ok(GuidedSetupDraftDetail {
        draft,
        document,
        application_id,
        latest_validation,
    })
}

fn read_validation_conn(
    conn: &Connection,
    validation_id: Uuid,
) -> Result<GuidedSetupValidationRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT validation_id, draft_id, draft_revision, content_hash, template_version_id,
                    catalogue_digest, status, diagnostics_json, missing_prerequisites_json,
                    preview_digest, command_receipt_id, validated_at_ms
               FROM guided_setup_validations
              WHERE validation_id = ?1",
            [validation_id.to_string()],
            map_validation_row,
        )
        .optional()?;
    match row {
        Some(Ok(rec)) => Ok(rec),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!(
            "validation guidée {validation_id} introuvable"
        ))),
    }
}

fn read_application_by_draft_conn(
    conn: &Connection,
    draft_id: DraftId,
) -> Result<Option<GuidedSetupApplicationRecord>, StoreError> {
    let row = conn
        .query_row(
            "SELECT application_id, draft_id, draft_revision, content_hash, validation_id,
                    preview_digest, project_id, goal_id, mission_id, prepared_run_id,
                    created_refs_json, reused_refs_json, remaining_steps_json,
                    applied_by_principal_id, command_receipt_id, applied_at_ms
               FROM guided_setup_applications
              WHERE draft_id = ?1",
            [draft_id.to_string()],
            map_application_row,
        )
        .optional()?;
    row.transpose()
}

fn read_application_by_id_conn(
    conn: &Connection,
    application_id: Uuid,
) -> Result<GuidedSetupApplicationRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT application_id, draft_id, draft_revision, content_hash, validation_id,
                    preview_digest, project_id, goal_id, mission_id, prepared_run_id,
                    created_refs_json, reused_refs_json, remaining_steps_json,
                    applied_by_principal_id, command_receipt_id, applied_at_ms
               FROM guided_setup_applications
              WHERE application_id = ?1",
            [application_id.to_string()],
            map_application_row,
        )
        .optional()?;
    match row {
        Some(Ok(rec)) => Ok(rec),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!(
            "application guidée {application_id} introuvable"
        ))),
    }
}

fn map_draft_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<GuidedSetupDraftRecord, StoreError>> {
    let draft_id: String = row.get(0)?;
    let name: String = row.get(1)?;
    let project_id: Option<String> = row.get(2)?;
    let template_version_id: String = row.get(3)?;
    let content_hash: String = row.get(4)?;
    let state: String = row.get(5)?;
    let revision: i64 = row.get(6)?;
    let val_receipt: Option<String> = row.get(7)?;
    let preview_hash: Option<String> = row.get(8)?;
    let app_receipt: Option<String> = row.get(9)?;
    let created_by_actor: String = row.get(10)?;
    let created_at_ms: i64 = row.get(11)?;
    let saved_at_ms: i64 = row.get(12)?;

    Ok((|| -> Result<GuidedSetupDraftRecord, StoreError> {
        Ok(GuidedSetupDraftRecord {
            draft_id: draft_id.parse()?,
            name,
            project_id: project_id.map(|s| s.parse::<ProjectId>()).transpose()?,
            template_version_id,
            content_hash: content_hash.parse()?,
            state,
            revision: Revision::new(u64::try_from(revision).unwrap_or(0)),
            validation_receipt_id: val_receipt.map(|s| s.parse::<ReceiptId>()).transpose()?,
            preview_hash: preview_hash
                .map(|s| s.parse::<Sha256Digest>())
                .transpose()?,
            applied_receipt_id: app_receipt.map(|s| s.parse::<ReceiptId>()).transpose()?,
            created_by_actor,
            created_at_ms: TimestampMs::new(created_at_ms),
            saved_at_ms: TimestampMs::new(saved_at_ms),
        })
    })())
}

fn map_validation_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<GuidedSetupValidationRecord, StoreError>> {
    let validation_id: String = row.get(0)?;
    let draft_id: String = row.get(1)?;
    let draft_revision: i64 = row.get(2)?;
    let content_hash: String = row.get(3)?;
    let template_version_id: String = row.get(4)?;
    let catalogue_digest: String = row.get(5)?;
    let status: String = row.get(6)?;
    let diagnostics_json: String = row.get(7)?;
    let missing_json: String = row.get(8)?;
    let preview_digest: String = row.get(9)?;
    let receipt_id: String = row.get(10)?;
    let validated_at_ms: i64 = row.get(11)?;

    Ok((|| -> Result<GuidedSetupValidationRecord, StoreError> {
        Ok(GuidedSetupValidationRecord {
            validation_id: parse_uuid(&validation_id)?,
            draft_id: draft_id.parse()?,
            draft_revision: Revision::new(u64::try_from(draft_revision).unwrap_or(0)),
            content_hash: content_hash.parse()?,
            template_version_id,
            catalogue_digest: catalogue_digest.parse()?,
            status: GuidedValidationStatus::parse(&status)?,
            diagnostics: serde_json::from_str(&diagnostics_json)?,
            missing_prerequisites: serde_json::from_str(&missing_json)?,
            preview_digest: preview_digest.parse()?,
            command_receipt_id: receipt_id.parse()?,
            validated_at_ms: TimestampMs::new(validated_at_ms),
        })
    })())
}

fn map_application_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<GuidedSetupApplicationRecord, StoreError>> {
    let application_id: String = row.get(0)?;
    let draft_id: String = row.get(1)?;
    let draft_revision: i64 = row.get(2)?;
    let content_hash: String = row.get(3)?;
    let validation_id: String = row.get(4)?;
    let preview_digest: String = row.get(5)?;
    let project_id: Option<String> = row.get(6)?;
    let goal_id: Option<String> = row.get(7)?;
    let mission_id: Option<String> = row.get(8)?;
    let prepared_run_id: Option<String> = row.get(9)?;
    let created_refs_json: String = row.get(10)?;
    let reused_refs_json: String = row.get(11)?;
    let remaining_steps_json: String = row.get(12)?;
    let applied_by_principal_id: String = row.get(13)?;
    let receipt_id: String = row.get(14)?;
    let applied_at_ms: i64 = row.get(15)?;

    Ok((|| -> Result<GuidedSetupApplicationRecord, StoreError> {
        Ok(GuidedSetupApplicationRecord {
            application_id: parse_uuid(&application_id)?,
            draft_id: draft_id.parse()?,
            draft_revision: Revision::new(u64::try_from(draft_revision).unwrap_or(0)),
            content_hash: content_hash.parse()?,
            validation_id: parse_uuid(&validation_id)?,
            preview_digest: preview_digest.parse()?,
            project_id: project_id.map(|s| s.parse::<ProjectId>()).transpose()?,
            goal_id: goal_id.map(|s| s.parse::<GoalId>()).transpose()?,
            mission_id: mission_id.map(|s| s.parse::<MissionId>()).transpose()?,
            prepared_run_id: prepared_run_id.map(|s| s.parse::<RunId>()).transpose()?,
            created_refs: serde_json::from_str(&created_refs_json)?,
            reused_refs: serde_json::from_str(&reused_refs_json)?,
            remaining_steps: serde_json::from_str(&remaining_steps_json)?,
            applied_by_principal_id,
            command_receipt_id: receipt_id.parse()?,
            applied_at_ms: TimestampMs::new(applied_at_ms),
        })
    })())
}
