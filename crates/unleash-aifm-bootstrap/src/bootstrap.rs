// SPDX-License-Identifier: Apache-2.0
//! Orchestration de bout en bout du bootstrap worker AIFM C12 (`ADR-24`).
//!
//! Enchaîne prévol local -> `/fetch` -> application/relecture sur `unleashd` (`ClientKind::Cli`) ->
//! persistance `0600` optionnelle -> `/acknowledge` (avec relecture `/acknowledgement` sur perte
//! de réponse) -> vérification stricte du reçu `WORKER_DECLARATION_RECORDED`, sans jamais démarrer
//! d'exécution métier ni créer de run.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_domain::{
    AuthorityGeneration, CommandId, DaemonInstanceId, DraftId, ProjectId, RequestId, Revision,
    Sha256Digest,
};
use unleash_platform::{
    MAX_UNIX_SOCKET_PATH_BYTES, SOCKET_FILENAME, assert_not_under_claude,
    validate_unix_socket_path_len, write_private_file_atomic,
};
use unleash_protocol::dto::WorkflowVersionProjection;
use unleash_protocol::workflow_validation::WorkflowValidationStatus;
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, CreateRunSource, ErrorCode, ProtocolVersion,
    QueryEnvelope, ReceiptState, WorkflowDraftProjection, WorkflowValidationProjection,
    from_json_str_strict,
};
use uuid::Uuid;

use crate::client::{AifmHttpClient, EndpointOutcome};
use crate::config::{AifmBootstrapConfig, ValidatedAifmBootstrapConfig, WorkerBootstrapConfig};
use crate::error::BootstrapError;
use crate::journal::{
    BootstrapStage, JournalLock, PersistedBootstrapState, SCHEMA_BOOTSTRAP_STATE_V1,
    acquire_lock_blocking, load_bootstrap_state, save_bootstrap_state,
};
use crate::wire::{
    AppliedWorkflowReport, SCHEMA_ACK_RECEIPT_V1, STATUS_WORKER_DECLARATION_RECORDED,
    VerifiedAssignment, WorkerAcknowledgementReadRequest, WorkerAcknowledgementReceipt,
    WorkerAcknowledgementRequest, WorkerMissionManifest, WorkerMissionRequest, WorkerModelPolicy,
    WorkerWebhookAttachmentPageRequest, WorkflowExecutionBundleV1, parse_canonical_uuid,
};
use crate::workspace_scope::{DataWorkspaceScope, DataWorkspaceSource};

/// Nombre maximal de rejeux `/acknowledge` sur coupure avant persistance serveur (`/acknowledgement` = `409`).
const MAX_PRE_COMMIT_DROP_REPLAYS: u32 = 1;

/// Version de schéma de la sortie structurée `BootstrapOutcome`.
pub const SCHEMA_BOOTSTRAP_OUTCOME_V1: &str = "unleash.aifm-bootstrap-outcome.v1";

/// Nombre maximal par défaut de retries sur HTTP `503 MISSION_UNAVAILABLE`.
const DEFAULT_MAX_503_RETRIES: u32 = 3;

/// Plafond maximal d'attente sur un seul en-tête `Retry-After` (secondes).
const DEFAULT_MAX_RETRY_AFTER_SECS: u64 = 10;

/// Délai maximal par défaut d'observation de l'état initial/terminal du run local (`unleashd`).
pub const DEFAULT_RUN_OBSERVE_TIMEOUT: Duration = Duration::from_secs(5);

/// Options réglables du pipeline de bootstrap (délais IPC et bornes de reprise `503`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootstrapOptions {
    /// Délai maximal par requête IPC vers `unleashd`.
    pub ipc_timeout: Duration,
    /// Nombre maximal de nouvelles tentatives après un `503 MISSION_UNAVAILABLE`.
    pub max_503_retries: u32,
    /// Plafond par pause `Retry-After` (secondes).
    pub max_retry_after_secs: u64,
    /// Délai maximal d'observation d'un état terminal du run local (`GetRun`).
    pub run_observe_timeout: Duration,
}

impl Default for BootstrapOptions {
    fn default() -> Self {
        Self {
            ipc_timeout: Duration::from_secs(30),
            max_503_retries: DEFAULT_MAX_503_RETRIES,
            max_retry_after_secs: DEFAULT_MAX_RETRY_AFTER_SECS,
            run_observe_timeout: DEFAULT_RUN_OBSERVE_TIMEOUT,
        }
    }
}

/// Identité locale du daemon observée via `Hello` (`ADR-24`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonBootstrapIdentity {
    /// Lignée d'autorité active du daemon.
    pub authority_generation: AuthorityGeneration,
    /// Époque monotone du daemon (`>= 1`).
    pub daemon_epoch: i64,
    /// Incarnation courante du daemon.
    pub daemon_instance_id: DaemonInstanceId,
}

/// Coordonnées locales exactes du workflow validé, publié et relu dans `unleashd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedWorkflowBinding {
    /// Identifiant du projet local de publication.
    pub project_id: ProjectId,
    /// Identifiant logique du workflow (`workflow.name`).
    pub workflow_id: String,
    /// Version locale épinglée dans `unleashd` (ex. `1` sur un daemon vierge).
    pub local_version: u32,
    /// UUID de la version publiée (`workflow_version_id`).
    pub workflow_version_id: Uuid,
    /// Identifiant du brouillon texte relu.
    pub draft_id: DraftId,
    /// Identifiant du rapport de validation relu.
    pub validation_report_id: Uuid,
    /// Empreinte SHA-256 des octets bruts AIFM (`draft_digest`).
    pub raw_digest: Sha256Digest,
    /// Empreinte SHA-256 canonique JCS normalisée (`content_hash`).
    pub normalized_digest: Sha256Digest,
}

impl PinnedWorkflowBinding {
    /// Construit la référence [`CreateRunSource`] épinglée pour un futur `CreateRun` après
    /// confirmation explicite d'admission au démarrage.
    #[must_use]
    pub fn create_run_source(&self) -> CreateRunSource {
        CreateRunSource::WorkflowVersion {
            id: self.workflow_id.clone(),
            version: self.local_version,
            digest: self.normalized_digest,
        }
    }
}

/// Synthèse de l'acquittement durable enregistré auprès d'AIFM C12.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcknowledgementSummary {
    /// UUID de l'acquittement déterministe persisté.
    pub acknowledgement_id: Uuid,
    /// Statut confirmé (`"WORKER_DECLARATION_RECORDED"`).
    pub status: String,
    /// Horodatage serveur Unix de l'enregistrement.
    pub recorded_at: i64,
    /// `true` si le reçu a été retrouvé via `POST /acknowledgement` après perte de réponse.
    pub recovered_via_read: bool,
    /// Reçu complet et vérifié retourné par AIFM C12.
    pub receipt: WorkerAcknowledgementReceipt,
}

/// Page PNG assainie matérialisée localement après vérification cryptographique SHA-256.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterializedSanitizedPageV1 {
    /// Numéro de page 1-indexé.
    pub page_number: u32,
    /// Type MIME vérifié (`image/png` ou `image/webp`).
    pub mime: String,
    /// Empreinte SHA-256 vérifiée contre le bundle `aifm.workflow-execution.v1`.
    pub sha256: String,
    /// Largeur en pixels.
    pub width: u32,
    /// Hauteur en pixels.
    pub height: u32,
    /// Taille vérifiée en octets.
    pub size_bytes: u64,
    /// Chemin local confiné (`0600`) du fichier PNG vérifié dans l'espace de travail worker.
    pub local_path: PathBuf,
}

/// Pièce jointe assainie CDR / `trusted` matérialisée dans l'espace de travail du worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterializedWebhookAttachmentV1 {
    /// Identifiant UUID canonique de la pièce jointe.
    pub attachment_id: String,
    /// Nom de fichier assaini.
    pub filename: String,
    /// Type MIME réel détecté par magic bytes.
    pub detected_mime: String,
    /// Politique de confiance appliquée (`untrusted` ou `trusted`).
    pub trust_mode: String,
    /// Verdict CDR (`SANITIZED` ou `DIRECT_TRUSTED`).
    pub cdr_status: String,
    /// Texte OCR ou statique assaini (jamais d'octets binaires bruts non désarmés).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sanitized_text: Option<String>,
    /// Chemin local confiné (`0600`) du texte assaini, si présent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sanitized_text_path: Option<PathBuf>,
    /// Pages PNG rasterisées vérifiées et matérialisées localement.
    #[serde(default)]
    pub pages: Vec<MaterializedSanitizedPageV1>,
}

/// Bundle `aifm.workflow-execution.v1` matérialisé dans l'espace de travail confiné du worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterializedWorkflowBundleV1 {
    /// Identifiant UUID de l'événement webhook AIFM.
    pub event_uid: String,
    /// Identifiant UUID du trigger webhook AIFM.
    pub trigger_id: String,
    /// Mode de confiance des pièces jointes (`untrusted` ou `trusted`).
    pub trust_mode: String,
    /// Empreinte SHA-256 vérifiée du workflow publié.
    pub workflow_sha256: String,
    /// Variables d'entrée mappées déclarativement vers le workflow.
    pub inputs: Value,
    /// Pièces jointes assainies matérialisées (zéro original brut).
    pub attachments: Vec<MaterializedWebhookAttachmentV1>,
    /// Répertoire confiné (`0700`) contenant `inputs.json` et les pages PNG assainies.
    pub workspace_dir: PathBuf,
}

impl MaterializedWorkflowBundleV1 {
    /// Construit les entrées de `CreateRun` pour la publication admise.
    ///
    /// # Errors
    /// Refuse un bundle divergent ou des entrées non structurées.
    pub fn pinned_run_inputs(
        bundle: Option<&Self>,
        raw_digest: Sha256Digest,
    ) -> Result<Option<serde_json::Map<String, Value>>, BootstrapError> {
        let Some(bundle) = bundle else {
            return Ok(None);
        };
        if bundle.workflow_sha256 != raw_digest.as_prefixed_str() {
            return Err(BootstrapError::IntegrityViolation {
                reason: "Le bundle matérialisé diverge de la publication acquittée".into(),
            });
        }
        match &bundle.inputs {
            Value::Null => Ok(None),
            Value::Object(inputs) => Ok(Some(inputs.clone())),
            _ => Err(BootstrapError::IntegrityViolation {
                reason: "Le champ inputs du bundle doit être un objet JSON".into(),
            }),
        }
    }
}

/// Matérialise dans `target_root` les seules pièces jointes assainies d'un bundle
/// `aifm.workflow-execution.v1` en téléchargeant chaque page PNG depuis AIFM C12 via
/// [`AifmHttpClient::fetch_webhook_attachment_page`] et en vérifiant son empreinte SHA-256
/// avant toute écriture disque (`0600`, zéro original brut).
///
/// # Errors
/// Retourne [`BootstrapError`] en cas d'invariant CDR/Zero-Secret violé, chemin `.claude/`
/// interdit, échec réseau C12, signature PNG invalide ou divergence SHA-256 (fail-closed).
pub async fn materialize_workflow_execution_bundle(
    client: &AifmHttpClient,
    mission_id: Uuid,
    attempt_id: Uuid,
    bundle: &WorkflowExecutionBundleV1,
    target_root: &Path,
) -> Result<MaterializedWorkflowBundleV1, BootstrapError> {
    bundle
        .validate()
        .map_err(|reason| BootstrapError::IntegrityViolation { reason })?;
    assert_not_under_claude(target_root)?;

    let event_uuid = parse_canonical_uuid(&bundle.event_uid).map_err(|reason| {
        BootstrapError::IntegrityViolation {
            reason: format!("event_uid invalide dans le bundle : {reason}"),
        }
    })?;
    let workspace_dir = target_root.join(format!("webhook-bundle-{}", event_uuid.hyphenated()));
    assert_not_under_claude(&workspace_dir)?;

    let mut materialized_attachments = Vec::with_capacity(bundle.attachments.len());
    let mut staged_files: Vec<(PathBuf, Vec<u8>)> = Vec::new();

    for att in &bundle.attachments {
        let att_uuid = parse_canonical_uuid(&att.attachment_id).map_err(|reason| {
            BootstrapError::IntegrityViolation {
                reason: format!("attachment_id invalide dans le bundle : {reason}"),
            }
        })?;
        let att_dir = workspace_dir.join(att_uuid.hyphenated().to_string());
        let mut pages = Vec::with_capacity(att.sanitized_pages.len());

        for page in &att.sanitized_pages {
            let req = WorkerWebhookAttachmentPageRequest::new(
                mission_id,
                attempt_id,
                att_uuid,
                page.page_number,
            );
            let (resp, verified_png) = client.fetch_webhook_attachment_page(&req, bundle).await?;
            let local_path = att_dir.join(format!("page-{:03}.png", page.page_number));
            staged_files.push((local_path.clone(), verified_png));
            pages.push(MaterializedSanitizedPageV1 {
                page_number: resp.page_number,
                mime: resp.mime,
                sha256: resp.sha256,
                width: resp.width,
                height: resp.height,
                size_bytes: page.size_bytes,
                local_path,
            });
        }

        let sanitized_text_path = if let Some(ref txt) = att.sanitized_text {
            let txt_path = att_dir.join("sanitized.txt");
            staged_files.push((txt_path.clone(), txt.as_bytes().to_vec()));
            Some(txt_path)
        } else {
            None
        };

        materialized_attachments.push(MaterializedWebhookAttachmentV1 {
            attachment_id: att.attachment_id.clone(),
            filename: att.filename.clone(),
            detected_mime: att.detected_mime.clone(),
            trust_mode: att.trust_mode.clone(),
            cdr_status: att.cdr_status.clone(),
            sanitized_text: att.sanitized_text.clone(),
            sanitized_text_path,
            pages,
        });
    }

    // Write verified files ONLY after every single page across the entire bundle passed SHA-256 verification.
    let materialized = MaterializedWorkflowBundleV1 {
        event_uid: bundle.event_uid.clone(),
        trigger_id: bundle.trigger_id.clone(),
        trust_mode: bundle.trust_mode.clone(),
        workflow_sha256: bundle.workflow_sha256.clone(),
        inputs: bundle.inputs.clone(),
        attachments: materialized_attachments,
        workspace_dir: workspace_dir.clone(),
    };
    let manifest_bytes = serde_json::to_vec_pretty(&materialized).map_err(|err| {
        BootstrapError::IntegrityViolation {
            reason: format!("sérialisation du bundle matérialisé impossible : {err}"),
        }
    })?;
    staged_files.push((workspace_dir.join("inputs.json"), manifest_bytes));

    for (path, bytes) in &staged_files {
        if let Some(parent) = path.parent() {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                builder.mode(0o700);
            }
            builder
                .create(parent)
                .map_err(|err| BootstrapError::StatePersistence {
                    path: parent.display().to_string(),
                    reason: format!("création répertoire bundle assaini échouée : {err}"),
                })?;
        }
        write_private_file_atomic(path, bytes).map_err(|err| BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!("écriture atomique fichier assaini échouée : {err}"),
        })?;
    }

    Ok(materialized)
}

/// Résultat structuré complet du bootstrap worker AIFM (`0` run métier lancé).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapOutcome {
    /// Version du format de sortie (`unleash.aifm-bootstrap-outcome.v1`).
    pub schema_version: String,
    /// Statut nominal (`"bootstrapped"`).
    pub status: String,
    /// UUID de la mission attribuée.
    pub mission_id: Uuid,
    /// UUID de la tentative attribuée.
    pub attempt_id: Uuid,
    /// UUID de l'admission Guard rapprochée.
    pub admission_id: Uuid,
    /// Révision immuable AIFM attribuée (ex. `7` pour `abc@7`).
    pub aifm_revision: i64,
    /// Nombre d'exécutions métier lancées par le bootstrap (strictement `0`).
    pub business_runs_started: u64,
    /// Confirme qu'une confirmation explicite de départ reste exigée avant `CreateRun`/`StartRun`.
    pub start_admission_required: bool,
    /// Coordonnées locales exactes prêtes pour un démarrage épinglé ultérieur.
    pub pinned_workflow: PinnedWorkflowBinding,
    /// Identité du daemon local utilisée et acquittée.
    pub daemon: DaemonBootstrapIdentity,
    /// Preuve vérifiée de l'acquittement AIFM.
    pub acknowledgement: AcknowledgementSummary,
    /// Bundle webhook `aifm.workflow-execution.v1` matérialisé (pages PNG assainies + entrées), si présent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub materialized_bundle: Option<Box<MaterializedWorkflowBundleV1>>,
}

impl BootstrapOutcome {
    /// Raccourci vers [`PinnedWorkflowBinding::create_run_source`].
    #[must_use]
    pub fn create_run_source(&self) -> CreateRunSource {
        self.pinned_workflow.create_run_source()
    }
}

/// Exécute la séquence complète de bootstrap AIFM -> `unleashd` avec options par défaut.
///
/// Ne démarre jamais de run métier (`business_runs_started == 0`).
///
/// # Errors
/// Retourne [`BootstrapError`] au moindre défaut de confiance, stockage, transport, intégrité,
/// conflit, état incertain ou refus d'admission/validation.
pub async fn run_worker_bootstrap(
    cfg: &AifmBootstrapConfig,
    clock_now_secs: impl Fn() -> i64,
) -> Result<BootstrapOutcome, BootstrapError> {
    run_worker_bootstrap_with_options(cfg, BootstrapOptions::default(), clock_now_secs).await
}

/// Exécute la séquence de bootstrap AIFM -> `unleashd` avec options explicites.
///
/// # Errors
/// Retourne [`BootstrapError`] en cas d'échec de prévol, pull, application/relecture IPC,
/// persistance, état postérieur déjà engagé (`UncertainStartState`) ou acquittement.
pub async fn run_worker_bootstrap_with_options(
    cfg: &AifmBootstrapConfig,
    options: BootstrapOptions,
    clock_now_secs: impl Fn() -> i64,
) -> Result<BootstrapOutcome, BootstrapError> {
    let unified = WorkerBootstrapConfig::V1(cfg.clone());
    run_worker_bootstrap_v2_with_options(&unified, options, clock_now_secs).await
}

/// Exécute la séquence de bootstrap AIFM `v1`/`v2` -> `unleashd` avec options explicites, en
/// appliquant la souveraineté `allow_external` / `model_policy` dès le manifeste `/fetch`.
///
/// Ne démarre jamais de run métier (`business_runs_started == 0`).
///
/// # Errors
/// Retourne [`BootstrapError`] en cas d'échec de prévol, souveraineté, pull, application/relecture
/// IPC, persistance, état postérieur déjà engagé (`UncertainStartState`) ou acquittement.
pub async fn run_worker_bootstrap_v2_with_options(
    cfg: &WorkerBootstrapConfig,
    options: BootstrapOptions,
    clock_now_secs: impl Fn() -> i64,
) -> Result<BootstrapOutcome, BootstrapError> {
    let (validated, material) = cfg.validate_and_load()?;
    let http_client = AifmHttpClient::new(&validated.trust, &material)?;
    drop(material);

    let mut ipc = connect_and_preflight_daemon(&validated, &options, &clock_now_secs).await?;
    let daemon_identity = extract_daemon_identity(&ipc)?;

    let _lock: Option<JournalLock> = match validated.daemon.state_file_path {
        Some(ref state_path) => Some(acquire_lock_blocking(state_path).await?),
        None => None,
    };

    let existing_state = match validated.daemon.state_file_path {
        Some(ref state_path) => load_bootstrap_state(
            state_path,
            validated.mission.mission_id,
            validated.mission.attempt_id,
        )?,
        None => None,
    };
    if let Some(ref existing) = existing_state
        && matches!(
            existing.effective_stage(),
            BootstrapStage::Claiming | BootstrapStage::Starting | BootstrapStage::Finished
        )
    {
        return Err(BootstrapError::UncertainStartState {
            stage: existing.effective_stage().as_str().to_owned(),
            reason: String::from(
                "démarrage déjà engagé pour cette tentative ; aucun redémarrage bootstrap implicite autorisé",
            ),
        });
    }

    let (outcome, _state, _manifest) = execute_bootstrap_to_ack_confirmed_with_manifest(
        &validated,
        &http_client,
        &mut ipc,
        &daemon_identity,
        existing_state.as_ref(),
        &options,
        &clock_now_secs,
    )
    .await?;

    Ok(outcome)
}

pub(crate) async fn connect_and_preflight_daemon(
    validated: &ValidatedAifmBootstrapConfig,
    options: &BootstrapOptions,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<UnleashClient, BootstrapError> {
    let now_preflight = clock_now_secs();
    if now_preflight <= 0 {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("horloge locale invalide ({now_preflight} <= 0)"),
        });
    }

    let socket_path = validated.daemon.rendezvous_dir.join(SOCKET_FILENAME);
    validate_unix_socket_path_len(&socket_path).map_err(|err| {
        BootstrapError::ConfigValidation {
            reason: format!(
                "chemin socket '{socket}' invalide (limite {MAX_UNIX_SOCKET_PATH_BYTES} octets) : {err}",
                socket = socket_path.display()
            ),
        }
    })?;

    let ipc_cfg = ClientConfig::new(socket_path, ClientKind::Cli, env!("CARGO_PKG_VERSION"))
        .with_timeouts(options.ipc_timeout, options.ipc_timeout);
    let mut ipc = UnleashClient::connect(ipc_cfg).await?;
    let _daemon_identity = extract_daemon_identity(&ipc)?;
    verify_daemon_ready(&mut ipc, validated.mission.mission_id).await?;
    Ok(ipc)
}

#[expect(
    clippy::too_many_lines,
    reason = "Chaîne séquentielle bootstrap -> fetch -> relectures IPC -> ack sans règle cachée"
)]
pub(crate) async fn execute_bootstrap_to_ack_confirmed_with_manifest(
    validated: &ValidatedAifmBootstrapConfig,
    http_client: &AifmHttpClient,
    ipc: &mut UnleashClient,
    daemon_identity: &DaemonBootstrapIdentity,
    existing_state: Option<&PersistedBootstrapState>,
    options: &BootstrapOptions,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<
    (
        BootstrapOutcome,
        PersistedBootstrapState,
        Option<WorkerMissionManifest>,
    ),
    BootstrapError,
> {
    let workspace_id_for_log = validated
        .trust
        .data_workspace_scope
        .as_ref()
        .map(DataWorkspaceScope::workspace_id_str);
    tracing::info!(
        mission_id = %validated.mission.mission_id,
        attempt_id = %validated.mission.attempt_id,
        daemon_epoch = daemon_identity.daemon_epoch,
        workspace_id = ?workspace_id_for_log,
        "Prévol bootstrap worker AIFM terminé (zéro exécution métier lancée)"
    );

    // AIFM-001 : lorsqu'un état persisté porte déjà un rapport émis/confirmé, vérifier d'abord
    // localement le daemon courant (y compris après redémarrage sur le même data_root) puis
    // sonder `POST /acknowledgement` en priorité avant tout `/fetch` ou nouvel `/acknowledge`.
    if let Some(existing) = existing_state
        && let Some((outcome, state)) = try_recover_persisted_acknowledgement(
            validated,
            http_client,
            ipc,
            daemon_identity,
            existing,
            options,
            clock_now_secs,
        )
        .await?
    {
        return Ok((outcome, state, None));
    }

    // Étape 2 : fetch borné et vérifié auprès d'AIFM C12.
    let fetch_req =
        WorkerMissionRequest::new(validated.mission.mission_id, validated.mission.attempt_id);
    let manifest = fetch_with_retry(http_client, &fetch_req, options, clock_now_secs).await?;
    verify_manifest_against_config(&manifest, validated, clock_now_secs)?;

    let (workflow_text_utf8, raw_workflow_digest) = manifest.decode_and_verify_workflow_utf8()?;
    let local_doc_version =
        extract_and_verify_workflow_version(&workflow_text_utf8, &manifest.workflow.name)?;

    // Étape 2b (Mandat 08) : si le manifeste transporte un bundle `aifm.workflow-execution.v1`,
    // vérifier que `workflow_sha256` correspond exactement au digest du workflow publié et
    // matérialiser uniquement les pages PNG assainies vérifiées SHA-256 (zéro original brut).
    let materialized_bundle = if let Some(ref bundle) = manifest.workflow_execution_bundle {
        if bundle.workflow_sha256 != manifest.workflow.digest {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "divergence workflow_sha256 entre le bundle ({}) et le manifeste ({})",
                    bundle.workflow_sha256, manifest.workflow.digest
                ),
            });
        }
        let bundle_root = validated
            .daemon
            .state_file_path
            .as_deref()
            .and_then(Path::parent)
            .unwrap_or(validated.daemon.rendezvous_dir.as_path())
            .join("sanitized-bundles");
        Some(Box::new(
            Box::pin(materialize_workflow_execution_bundle(
                http_client,
                validated.mission.mission_id,
                validated.mission.attempt_id,
                bundle,
                &bundle_root,
            ))
            .await?,
        ))
    } else {
        None
    };

    // Étape 3 : application et relecture complètes sur le daemon local via IPC public.
    let applied = apply_and_reread_workflow(
        ipc,
        validated,
        &manifest,
        &workflow_text_utf8,
        raw_workflow_digest,
        local_doc_version,
    )
    .await?;

    if clock_now_secs() >= manifest.mission.expires_at {
        return Err(BootstrapError::AifmRejected {
            status: 403,
            code: String::from("MISSION_EXPIRED_BEFORE_ACK"),
            retryable: false,
            retry_after_secs: None,
        });
    }

    let admission_uuid = parse_canonical_uuid(&manifest.admission_id).map_err(|reason| {
        BootstrapError::IntegrityViolation {
            reason: format!("admission_id invalide : {reason}"),
        }
    })?;
    let acknowledgement_id = resolve_acknowledgement_id(
        existing_state,
        validated.mission.mission_id,
        validated.mission.attempt_id,
        admission_uuid,
    )?;

    let report = AppliedWorkflowReport {
        revision: manifest.mission.revision,
        digest: manifest.workflow.digest.clone(),
        admission_id: manifest.admission_id.clone(),
        generation: manifest.mission.generation,
        expires_at: manifest.mission.expires_at,
        unleash_revision: validated.trust.unleash_revision.clone(),
        authority_generation: daemon_identity
            .authority_generation
            .as_uuid()
            .hyphenated()
            .to_string(),
        daemon_epoch: daemon_identity.daemon_epoch,
        daemon_instance_id: daemon_identity
            .daemon_instance_id
            .as_uuid()
            .hyphenated()
            .to_string(),
        workflow_id: manifest.workflow.name.clone(),
        workflow_version_id: applied.workflow_version_id.hyphenated().to_string(),
        version: applied.local_version,
        visibility: String::from("published"),
        draft_digest: applied.raw_digest.as_prefixed_str().clone(),
        normalized_digest: applied.normalized_digest.as_prefixed_str().clone(),
        content_hash: applied.normalized_digest.as_prefixed_str().clone(),
        validation_report_id: applied.validation_report_id.hyphenated().to_string(),
        publication_project_id: applied.project_id.as_uuid().hyphenated().to_string(),
    };

    if let Some(existing) = existing_state
        && let Some(ref previous_report) = existing.report
    {
        verify_report_compatible_with_existing(
            previous_report,
            &report,
            validated.daemon.state_file_path.as_deref(),
        )?;
    }

    let probe_acknowledgement_first =
        existing_state.is_some_and(|s| s.ack_dispatched && !s.ack_confirmed && s.report.is_none());

    let resolved_manifest_workspace_id = manifest
        .workflow_execution_bundle
        .as_ref()
        .and_then(|b| b.data_workspace_id.clone())
        .or_else(|| manifest.mission.data_workspace_id.clone())
        .or_else(|| {
            validated
                .trust
                .data_workspace_scope
                .as_ref()
                .map(DataWorkspaceScope::workspace_id_str)
        });

    let dispatched_state = PersistedBootstrapState {
        schema_version: String::from(SCHEMA_BOOTSTRAP_STATE_V1),
        mission_id: validated.mission.mission_id.hyphenated().to_string(),
        attempt_id: validated.mission.attempt_id.hyphenated().to_string(),
        admission_id: admission_uuid.hyphenated().to_string(),
        acknowledgement_id: acknowledgement_id.hyphenated().to_string(),
        ack_dispatched: true,
        ack_confirmed: false,
        report: Some(report.clone()),
        stage: Some(BootstrapStage::AckDispatched),
        run_id: Some(manifest.mission.run_id.clone()),
        tenant_id: Some(manifest.mission.tenant_id.clone()),
        policy_digest: Some(manifest.mission.policy_digest.clone()),
        claim_id: None,
        pinned_workflow: Some(applied.clone()),
        local_run_started: false,
        mission_kind: Some(manifest.effective_mission_kind()),
        manifest_is_v2: Some(manifest.is_v2()),
        manifest_allow_external: manifest.allow_external,
        manifest_model_policy: manifest.model_policy,
        manifest_egress_profile: manifest.egress_profile.clone(),
        materialized_bundle: materialized_bundle.clone(),
        data_workspace_id: resolved_manifest_workspace_id,
    };
    if let Some(ref state_path) = validated.daemon.state_file_path {
        save_bootstrap_state(state_path, &dispatched_state)?;
    }

    // Étape 4 : acquittement durable avec reprise sur perte de réponse via /acknowledgement.
    let ack_req = WorkerAcknowledgementRequest::new(
        validated.mission.mission_id,
        validated.mission.attempt_id,
        acknowledgement_id,
        report.clone(),
    );
    let read_req = WorkerAcknowledgementReadRequest::new(
        validated.mission.mission_id,
        validated.mission.attempt_id,
    );

    let (receipt, recovered_via_read) = acknowledge_with_recovery(
        http_client,
        &ack_req,
        &read_req,
        probe_acknowledgement_first,
        manifest.mission.expires_at,
        options,
        clock_now_secs,
    )
    .await?;

    verify_acknowledgement_receipt(&receipt, &manifest, validated, acknowledgement_id, &report)?;

    let confirmed_state = PersistedBootstrapState {
        ack_confirmed: true,
        stage: Some(BootstrapStage::AckConfirmed),
        ..dispatched_state
    };
    if let Some(ref state_path) = validated.daemon.state_file_path {
        save_bootstrap_state(state_path, &confirmed_state)?;
    }

    let outcome = BootstrapOutcome {
        schema_version: String::from(SCHEMA_BOOTSTRAP_OUTCOME_V1),
        status: String::from("bootstrapped"),
        mission_id: validated.mission.mission_id,
        attempt_id: validated.mission.attempt_id,
        admission_id: admission_uuid,
        aifm_revision: manifest.mission.revision,
        business_runs_started: 0,
        start_admission_required: true,
        pinned_workflow: applied,
        daemon: *daemon_identity,
        acknowledgement: AcknowledgementSummary {
            acknowledgement_id,
            status: receipt.status.clone(),
            recorded_at: receipt.recorded_at,
            recovered_via_read,
            receipt,
        },
        materialized_bundle,
    };
    Ok((outcome, confirmed_state, Some(manifest)))
}

/// Relit directement `GetDaemonStatus`, `GetWorkflowValidation` et `GetWorkflowVersion` sur
/// `unleashd` et impose une égalité stricte avec l'`AppliedWorkflowReport` acquitté avant
/// d'engager `/claim-start` (`ADR-24`).
pub(crate) async fn verify_pinned_workflow_readback_matches_report(
    ipc: &mut UnleashClient,
    validated: &ValidatedAifmBootstrapConfig,
    daemon_identity: &DaemonBootstrapIdentity,
    report: &AppliedWorkflowReport,
) -> Result<PinnedWorkflowBinding, BootstrapError> {
    verify_daemon_identity_against_report(validated, daemon_identity, report)?;
    verify_daemon_ready(ipc, validated.mission.mission_id).await?;

    let project_uuid = parse_canonical_uuid(&report.publication_project_id).map_err(|reason| {
        BootstrapError::IntegrityViolation {
            reason: format!("publication_project_id invalide : {reason}"),
        }
    })?;
    let project_id = ProjectId::from_uuid(project_uuid);
    let validation_report_id =
        parse_canonical_uuid(&report.validation_report_id).map_err(|reason| {
            BootstrapError::IntegrityViolation {
                reason: format!("validation_report_id invalide : {reason}"),
            }
        })?;
    let workflow_version_id =
        parse_canonical_uuid(&report.workflow_version_id).map_err(|reason| {
            BootstrapError::IntegrityViolation {
                reason: format!("workflow_version_id invalide : {reason}"),
            }
        })?;

    let val_proj = reread_and_verify_validation(
        ipc,
        validated,
        project_id,
        validation_report_id,
        workflow_version_id,
        report,
    )
    .await?;
    let ver_proj =
        reread_and_verify_version(ipc, validated, project_id, workflow_version_id, report).await?;

    Ok(PinnedWorkflowBinding {
        project_id,
        workflow_id: ver_proj.workflow_id,
        local_version: ver_proj.version,
        workflow_version_id,
        draft_id: val_proj.draft_id,
        validation_report_id,
        raw_digest: val_proj.draft_digest,
        normalized_digest: ver_proj.content_hash,
    })
}

fn verify_daemon_identity_against_report(
    validated: &ValidatedAifmBootstrapConfig,
    daemon_identity: &DaemonBootstrapIdentity,
    report: &AppliedWorkflowReport,
) -> Result<(), BootstrapError> {
    if report.unleash_revision != validated.trust.unleash_revision {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "unleash_revision du rapport acquitté diverge de la configuration",
            ),
        });
    }
    let expected_auth_gen = daemon_identity
        .authority_generation
        .as_uuid()
        .hyphenated()
        .to_string();
    let expected_daemon_id = daemon_identity
        .daemon_instance_id
        .as_uuid()
        .hyphenated()
        .to_string();
    if report.authority_generation != expected_auth_gen {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("identité Hello du daemon local diverge du rapport acquitté"),
        });
    }
    if daemon_identity.daemon_epoch < report.daemon_epoch
        || (daemon_identity.daemon_epoch == report.daemon_epoch
            && report.daemon_instance_id != expected_daemon_id)
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("identité Hello du daemon local diverge du rapport acquitté"),
        });
    }
    Ok(())
}

async fn try_recover_persisted_acknowledgement(
    validated: &ValidatedAifmBootstrapConfig,
    http_client: &AifmHttpClient,
    ipc: &mut UnleashClient,
    daemon_identity: &DaemonBootstrapIdentity,
    existing: &PersistedBootstrapState,
    options: &BootstrapOptions,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<Option<(BootstrapOutcome, PersistedBootstrapState)>, BootstrapError> {
    if !(existing.ack_dispatched || existing.ack_confirmed) {
        return Ok(None);
    }
    let Some(ref prev_report) = existing.report else {
        return Ok(None);
    };

    let (admission_uuid, acknowledgement_id) =
        validate_persisted_recovery_inputs(validated, existing, prev_report)?;

    // Vérifier d'abord auprès du daemon courant (même authority_generation, époque >= et exacte relecture
    // validation/version) avant tout échange réseau ou confirmation.
    let reread_pinned = verify_pinned_workflow_readback_matches_report(
        ipc,
        validated,
        daemon_identity,
        prev_report,
    )
    .await?;
    if let Some(ref saved_pinned) = existing.pinned_workflow
        && saved_pinned != &reread_pinned
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "pinned_workflow persisté diverge de la relecture fraîche sur unleashd",
            ),
        });
    }

    if clock_now_secs() >= prev_report.expires_at {
        return Err(BootstrapError::AifmRejected {
            status: 403,
            code: String::from("MISSION_EXPIRED_BEFORE_ACK"),
            retryable: false,
            retry_after_secs: None,
        });
    }

    let read_req = WorkerAcknowledgementReadRequest::new(
        validated.mission.mission_id,
        validated.mission.attempt_id,
    );
    let receipt = match read_acknowledgement_with_retry(
        http_client,
        &read_req,
        prev_report.expires_at,
        options,
        clock_now_secs,
    )
    .await?
    {
        ReadAckOutcome::Recovered(receipt) => *receipt,
        ReadAckOutcome::NotRecordedYet => return Ok(None),
    };

    verify_recovered_acknowledgement_receipt(
        &receipt,
        validated,
        existing,
        prev_report,
        acknowledgement_id,
    )?;

    Ok(Some(persist_recovered_acknowledgement_outcome(
        validated,
        daemon_identity,
        existing,
        prev_report,
        admission_uuid,
        acknowledgement_id,
        reread_pinned,
        receipt,
    )?))
}

fn validate_persisted_recovery_inputs(
    validated: &ValidatedAifmBootstrapConfig,
    existing: &PersistedBootstrapState,
    prev_report: &AppliedWorkflowReport,
) -> Result<(Uuid, Uuid), BootstrapError> {
    let state_path_str = validated
        .daemon
        .state_file_path
        .as_ref()
        .map_or_else(String::new, |p| p.display().to_string());

    let admission_uuid = parse_canonical_uuid(&existing.admission_id).map_err(|reason| {
        BootstrapError::StatePersistence {
            path: state_path_str.clone(),
            reason: format!("admission_id persisté invalide : {reason}"),
        }
    })?;
    let acknowledgement_id =
        parse_canonical_uuid(&existing.acknowledgement_id).map_err(|reason| {
            BootstrapError::StatePersistence {
                path: state_path_str.clone(),
                reason: format!("acknowledgement_id persisté invalide : {reason}"),
            }
        })?;
    if prev_report.admission_id != existing.admission_id
        || prev_report.draft_digest != prev_report.digest
        || prev_report.normalized_digest != prev_report.content_hash
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "rapport déjà persisté incohérent sur admission_id ou empreintes workflow",
            ),
        });
    }
    if let Some(ref persisted_policy) = existing.policy_digest
        && persisted_policy.as_str() != validated.trust.expected_policy_digest.as_prefixed_str()
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "policy_digest persisté diverge de la configuration d'installation",
            ),
        });
    }
    if let Some(ref persisted_run_id) = existing.run_id {
        let _ = parse_canonical_uuid(persisted_run_id).map_err(|reason| {
            BootstrapError::StatePersistence {
                path: state_path_str.clone(),
                reason: format!("run_id persisté invalide : {reason}"),
            }
        })?;
    }
    if let Some(ref persisted_tenant_id) = existing.tenant_id {
        let _ = parse_canonical_uuid(persisted_tenant_id).map_err(|reason| {
            BootstrapError::StatePersistence {
                path: state_path_str,
                reason: format!("tenant_id persisté invalide : {reason}"),
            }
        })?;
    }
    Ok((admission_uuid, acknowledgement_id))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Assemble le BootstrapOutcome et le PersistedBootstrapState confirmé après vérification complète"
)]
fn persist_recovered_acknowledgement_outcome(
    validated: &ValidatedAifmBootstrapConfig,
    daemon_identity: &DaemonBootstrapIdentity,
    existing: &PersistedBootstrapState,
    prev_report: &AppliedWorkflowReport,
    admission_uuid: Uuid,
    acknowledgement_id: Uuid,
    reread_pinned: PinnedWorkflowBinding,
    receipt: WorkerAcknowledgementReceipt,
) -> Result<(BootstrapOutcome, PersistedBootstrapState), BootstrapError> {
    let confirmed_state = PersistedBootstrapState {
        schema_version: String::from(SCHEMA_BOOTSTRAP_STATE_V1),
        mission_id: validated.mission.mission_id.hyphenated().to_string(),
        attempt_id: validated.mission.attempt_id.hyphenated().to_string(),
        admission_id: prev_report.admission_id.clone(),
        acknowledgement_id: acknowledgement_id.hyphenated().to_string(),
        ack_dispatched: true,
        ack_confirmed: true,
        report: Some(prev_report.clone()),
        stage: Some(BootstrapStage::AckConfirmed),
        run_id: existing
            .run_id
            .clone()
            .or_else(|| Some(receipt.server_verified.assignment.run_id.clone())),
        tenant_id: existing
            .tenant_id
            .clone()
            .or_else(|| Some(receipt.server_verified.assignment.scope[0].clone())),
        policy_digest: existing
            .policy_digest
            .clone()
            .or_else(|| Some(receipt.server_verified.assignment.policy_digest.clone())),
        claim_id: None,
        pinned_workflow: Some(reread_pinned.clone()),
        local_run_started: false,
        mission_kind: existing.mission_kind,
        manifest_is_v2: existing.manifest_is_v2,
        manifest_allow_external: existing.manifest_allow_external,
        manifest_model_policy: existing.manifest_model_policy,
        manifest_egress_profile: existing.manifest_egress_profile.clone(),
        materialized_bundle: existing.materialized_bundle.clone(),
        data_workspace_id: existing.data_workspace_id.clone().or_else(|| {
            validated
                .trust
                .data_workspace_scope
                .as_ref()
                .map(DataWorkspaceScope::workspace_id_str)
        }),
    };
    if let Some(ref state_path) = validated.daemon.state_file_path {
        save_bootstrap_state(state_path, &confirmed_state)?;
    }

    let outcome = BootstrapOutcome {
        schema_version: String::from(SCHEMA_BOOTSTRAP_OUTCOME_V1),
        status: String::from("bootstrapped"),
        mission_id: validated.mission.mission_id,
        attempt_id: validated.mission.attempt_id,
        admission_id: admission_uuid,
        aifm_revision: prev_report.revision,
        business_runs_started: 0,
        start_admission_required: true,
        pinned_workflow: reread_pinned,
        daemon: *daemon_identity,
        acknowledgement: AcknowledgementSummary {
            acknowledgement_id,
            status: receipt.status.clone(),
            recorded_at: receipt.recorded_at,
            recovered_via_read: !existing.ack_confirmed,
            receipt,
        },
        materialized_bundle: existing.materialized_bundle.clone(),
    };
    Ok((outcome, confirmed_state))
}

fn verify_report_compatible_with_existing(
    previous: &AppliedWorkflowReport,
    current: &AppliedWorkflowReport,
    state_file_path: Option<&std::path::Path>,
) -> Result<(), BootstrapError> {
    let immutable_match = previous.revision == current.revision
        && previous.digest == current.digest
        && previous.admission_id == current.admission_id
        && previous.generation == current.generation
        && previous.expires_at == current.expires_at
        && previous.unleash_revision == current.unleash_revision
        && previous.authority_generation == current.authority_generation
        && previous.workflow_id == current.workflow_id
        && previous.workflow_version_id == current.workflow_version_id
        && previous.version == current.version
        && previous.visibility == current.visibility
        && previous.draft_digest == current.draft_digest
        && previous.normalized_digest == current.normalized_digest
        && previous.content_hash == current.content_hash
        && previous.validation_report_id == current.validation_report_id
        && previous.publication_project_id == current.publication_project_id;
    let epoch_compatible = current.daemon_epoch > previous.daemon_epoch
        || (current.daemon_epoch == previous.daemon_epoch
            && current.daemon_instance_id == previous.daemon_instance_id);
    if !immutable_match || !epoch_compatible {
        return Err(BootstrapError::StatePersistence {
            path: state_file_path.map_or_else(String::new, |p| p.display().to_string()),
            reason: String::from(
                "le rapport déjà persisté pour cette admission diffère de la déclaration courante",
            ),
        });
    }
    Ok(())
}

fn verify_recovered_acknowledgement_receipt(
    receipt: &WorkerAcknowledgementReceipt,
    cfg: &ValidatedAifmBootstrapConfig,
    existing: &PersistedBootstrapState,
    expected_report: &AppliedWorkflowReport,
    expected_ack_id: Uuid,
) -> Result<(), BootstrapError> {
    let asg = &receipt.server_verified.assignment;
    let expected_mission = cfg.mission.mission_id.hyphenated().to_string();
    let expected_attempt = cfg.mission.attempt_id.hyphenated().to_string();
    let expected_installation = cfg.trust.expected_installation_id.hyphenated().to_string();
    let expected_policy = cfg.trust.expected_policy_digest.as_prefixed_str();
    let expected_image = cfg.trust.expected_image_digest.as_prefixed_str();
    if asg.mission_id != expected_mission
        || asg.attempt_id != expected_attempt
        || asg.installation_id != expected_installation
        || asg.policy_digest != *expected_policy
        || asg.image_digest != *expected_image
        || asg.workflow != expected_report.workflow_id
        || asg.revision != expected_report.revision
        || asg.generation != expected_report.generation
        || asg.expires_at != expected_report.expires_at
        || asg.scope[1] != expected_report.publication_project_id
        || existing
            .tenant_id
            .as_ref()
            .is_some_and(|t| asg.scope[0] != *t)
        || existing.run_id.as_ref().is_some_and(|r| asg.run_id != *r)
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "server_verified.assignment divergent de l'état acquitté ou de la configuration",
            ),
        });
    }
    verify_receipt_envelope(
        receipt,
        expected_ack_id,
        &expected_report.admission_id,
        &expected_report.digest,
        &asg.scope[0],
        &expected_installation,
        expected_report,
    )
}

async fn reread_and_verify_validation(
    ipc: &mut UnleashClient,
    validated: &ValidatedAifmBootstrapConfig,
    project_id: ProjectId,
    validation_report_id: Uuid,
    workflow_version_id: Uuid,
    report: &AppliedWorkflowReport,
) -> Result<WorkflowValidationProjection, BootstrapError> {
    let val_query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(derive_uuid(
            "req-recheck-validation",
            &[
                validated.mission.mission_id.as_bytes(),
                validated.mission.attempt_id.as_bytes(),
                workflow_version_id.as_bytes(),
            ],
        )),
        query_type: String::from("GetWorkflowValidation"),
        project_id: Some(project_id),
        payload: object_from_value(json!({ "validation_report_id": validation_report_id }))?,
    };
    let val_resp = ipc.query(&val_query).await?;
    let val_proj: WorkflowValidationProjection =
        serde_json::from_value(val_resp.result).map_err(|err| {
            BootstrapError::IntegrityViolation {
                reason: format!(
                    "relecture GetWorkflowValidation avant claim-start invalide : {err}"
                ),
            }
        })?;
    if val_proj.project_id != project_id
        || val_proj.validation_report_id != validation_report_id
        || val_proj.status != WorkflowValidationStatus::Valid
        || val_proj.draft_digest.as_prefixed_str() != report.draft_digest
        || val_proj.draft_digest.as_prefixed_str() != report.digest
        || val_proj
            .normalized_digest
            .as_ref()
            .is_none_or(|d| d.as_prefixed_str() != report.normalized_digest)
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "relecture fraîche GetWorkflowValidation divergente du rapport acquitté",
            ),
        });
    }
    Ok(val_proj)
}

async fn reread_and_verify_version(
    ipc: &mut UnleashClient,
    validated: &ValidatedAifmBootstrapConfig,
    project_id: ProjectId,
    workflow_version_id: Uuid,
    report: &AppliedWorkflowReport,
) -> Result<WorkflowVersionProjection, BootstrapError> {
    let ver_query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(derive_uuid(
            "req-recheck-version",
            &[
                validated.mission.mission_id.as_bytes(),
                validated.mission.attempt_id.as_bytes(),
                workflow_version_id.as_bytes(),
            ],
        )),
        query_type: String::from("GetWorkflowVersion"),
        project_id: Some(project_id),
        payload: object_from_value(json!({ "workflow_version_id": report.workflow_version_id }))?,
    };
    let ver_resp = ipc.query(&ver_query).await?;
    let ver_proj: WorkflowVersionProjection =
        serde_json::from_value(ver_resp.result).map_err(|err| {
            BootstrapError::IntegrityViolation {
                reason: format!("relecture GetWorkflowVersion avant claim-start invalide : {err}"),
            }
        })?;
    if ver_proj.workflow_version_id != report.workflow_version_id
        || ver_proj.workflow_id != report.workflow_id
        || ver_proj.version != report.version
        || ver_proj.visibility != report.visibility
        || ver_proj.content_hash.as_prefixed_str() != report.content_hash
        || ver_proj.content_hash.as_prefixed_str() != report.normalized_digest
        || ver_proj.validation_report_id.as_deref() != Some(report.validation_report_id.as_str())
        || ver_proj.publication_project_id != Some(project_id)
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "relecture fraîche GetWorkflowVersion divergente du rapport acquitté",
            ),
        });
    }
    Ok(ver_proj)
}

pub(crate) fn extract_daemon_identity(
    ipc: &UnleashClient,
) -> Result<DaemonBootstrapIdentity, BootstrapError> {
    let hello = ipc.hello();
    let epoch_u64 = hello.daemon_epoch.as_u64();
    let daemon_epoch =
        i64::try_from(epoch_u64).map_err(|_| BootstrapError::IntegrityViolation {
            reason: format!("daemon_epoch {epoch_u64} hors plage i64"),
        })?;
    if daemon_epoch < 1 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!("daemon_epoch invalide ({daemon_epoch} < 1)"),
        });
    }
    Ok(DaemonBootstrapIdentity {
        authority_generation: hello.authority_generation,
        daemon_epoch,
        daemon_instance_id: hello.daemon_instance_id,
    })
}

async fn verify_daemon_ready(ipc: &mut UnleashClient, seed: Uuid) -> Result<(), BootstrapError> {
    let status = ipc
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_uuid(derive_uuid("req-daemon-status", &[seed.as_bytes()])),
            query_type: String::from("GetDaemonStatus"),
            project_id: None,
            payload: Map::new(),
        })
        .await?;
    let mode = status
        .result
        .get("mode")
        .and_then(Value::as_str)
        .ok_or_else(|| BootstrapError::IntegrityViolation {
            reason: String::from("GetDaemonStatus sans champ 'mode'"),
        })?;
    if mode != "ready" {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!("daemon local dans un état non prêt : '{mode}'"),
        });
    }
    Ok(())
}

pub(crate) struct UnavailableStatus {
    pub(crate) status: u16,
    pub(crate) code: String,
    pub(crate) retry_after_secs: Option<u64>,
    pub(crate) operation: &'static str,
}

pub(crate) async fn wait_before_503_retry(
    attempt: u32,
    unavailable: UnavailableStatus,
    expires_at: Option<i64>,
    options: &BootstrapOptions,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<(), BootstrapError> {
    let max_attempts = options.max_503_retries.saturating_add(1);
    if attempt >= max_attempts {
        return Err(BootstrapError::AifmUnavailable {
            attempts: attempt,
            last_status: Some(unavailable.status),
            code: Some(unavailable.code),
            reason: format!("quota de retries 503 épuisé sur {}", unavailable.operation),
        });
    }
    let wait_secs = unavailable
        .retry_after_secs
        .unwrap_or(1)
        .clamp(1, options.max_retry_after_secs.max(1));
    if let Some(deadline) = expires_at {
        let wait_i64 = i64::try_from(wait_secs).unwrap_or(i64::MAX);
        if clock_now_secs().saturating_add(wait_i64) >= deadline {
            return Err(BootstrapError::AifmUnavailable {
                attempts: attempt,
                last_status: Some(unavailable.status),
                code: Some(unavailable.code),
                reason: format!(
                    "échéance de mission atteinte pendant le backoff {}",
                    unavailable.operation
                ),
            });
        }
    }
    tokio::time::sleep(Duration::from_secs(wait_secs)).await;
    Ok(())
}

async fn fetch_with_retry(
    client: &AifmHttpClient,
    req: &WorkerMissionRequest,
    options: &BootstrapOptions,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<WorkerMissionManifest, BootstrapError> {
    let mut attempt: u32 = 0;
    loop {
        attempt = attempt.saturating_add(1);
        match client.fetch_manifest_attempt(req).await? {
            EndpointOutcome::Ok(manifest) => return Ok(manifest),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            } => {
                wait_before_503_retry(
                    attempt,
                    UnavailableStatus {
                        status,
                        code,
                        retry_after_secs,
                        operation: "/fetch",
                    },
                    None,
                    options,
                    clock_now_secs,
                )
                .await?;
            }
        }
    }
}

fn verify_manifest_against_config(
    manifest: &WorkerMissionManifest,
    cfg: &ValidatedAifmBootstrapConfig,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<(), BootstrapError> {
    let expected_mission = cfg.mission.mission_id.hyphenated().to_string();
    let expected_attempt = cfg.mission.attempt_id.hyphenated().to_string();
    let expected_installation = cfg.trust.expected_installation_id.hyphenated().to_string();

    if manifest.mission.mission_id != expected_mission {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "mission_id du manifeste '{}' != attendu '{expected_mission}'",
                manifest.mission.mission_id
            ),
        });
    }
    if manifest.mission.attempt_id != expected_attempt {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "attempt_id du manifeste '{}' != attendu '{expected_attempt}'",
                manifest.mission.attempt_id
            ),
        });
    }
    if manifest.mission.installation_id != expected_installation {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "installation_id du manifeste '{}' != attendu '{expected_installation}'",
                manifest.mission.installation_id
            ),
        });
    }
    if manifest.mission.policy_digest != cfg.trust.expected_policy_digest.as_prefixed_str() {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("policy_digest du manifeste divergent de la configuration"),
        });
    }
    if manifest.mission.image_digest != cfg.trust.expected_image_digest.as_prefixed_str() {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("image_digest du manifeste divergent de la configuration"),
        });
    }
    if manifest.mission.workflow != manifest.workflow.name {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "workflow mission '{}' != workflow publié '{}'",
                manifest.mission.workflow, manifest.workflow.name
            ),
        });
    }
    if manifest.mission.revision != manifest.workflow.revision {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "révision mission {} != révision publiée {}",
                manifest.mission.revision, manifest.workflow.revision
            ),
        });
    }
    let now = clock_now_secs();
    if manifest.mission.expires_at <= now {
        return Err(BootstrapError::AifmRejected {
            status: 403,
            code: String::from("MISSION_EXPIRED"),
            retryable: false,
            retry_after_secs: None,
        });
    }
    if !cfg.trust.allow_external {
        if manifest.allow_external == Some(true) {
            return Err(BootstrapError::ConfigValidation {
                reason: String::from(
                    "manifeste mission exige allow_external=true alors que la configuration locale impose allow_external=false",
                ),
            });
        }
        if matches!(
            manifest.egress_profile.as_deref(),
            Some("external_cloud" | "cloud" | "aifm_c14_relay")
        ) {
            return Err(BootstrapError::ConfigValidation {
                reason: String::from(
                    "profil egress externe du manifeste refusé lorsque allow_external=false",
                ),
            });
        }
    }
    if cfg.trust.model_policy == Some(WorkerModelPolicy::Forbidden)
        && matches!(
            manifest.model_policy,
            Some(WorkerModelPolicy::LocalOnly | WorkerModelPolicy::AllowedBounded)
        )
    {
        return Err(BootstrapError::ConfigValidation {
            reason: String::from(
                "manifeste mission autorise des modèles alors que model_policy=forbidden local l'interdit",
            ),
        });
    }
    let _ = resolve_manifest_workspace_scope(manifest, cfg)?;
    Ok(())
}

/// Extrait et recoupe le périmètre Workspace métier (`ovpt.workspaces.v1`, Mandat 55)
/// entre le manifeste/bundle C12 et la configuration/environnement AI-Guard verrouillés au démarrage.
pub(crate) fn resolve_manifest_workspace_scope(
    manifest: &WorkerMissionManifest,
    cfg: &ValidatedAifmBootstrapConfig,
) -> Result<Option<DataWorkspaceScope>, BootstrapError> {
    let bundle_ws = manifest
        .workflow_execution_bundle
        .as_ref()
        .map(|b| DataWorkspaceSource {
            data_workspace_id: b.data_workspace_id.clone(),
            data_workspace_slug: b.data_workspace_slug.clone(),
            allow_public_workspace_read: b.allow_public_workspace_read,
            public_workspace_id: b.public_workspace_id.clone(),
        });
    let mission_ws = DataWorkspaceSource {
        data_workspace_id: manifest.mission.data_workspace_id.clone(),
        data_workspace_slug: manifest.mission.data_workspace_slug.clone(),
        allow_public_workspace_read: manifest.mission.allow_public_workspace_read,
        public_workspace_id: manifest.mission.public_workspace_id.clone(),
    };

    // Cohérence interne manifeste.mission vs bundle C12 si les deux portent un workspace.
    if let (Some(b), Some(m_id)) = (&bundle_ws, &mission_ws.data_workspace_id)
        && let Some(ref b_id) = b.data_workspace_id
        && b_id != m_id
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "divergence data_workspace_id entre manifest.mission ({m_id}) et workflow_execution_bundle ({b_id})"
            ),
        });
    }

    let c12_source = DataWorkspaceSource {
        data_workspace_id: bundle_ws
            .as_ref()
            .and_then(|b| b.data_workspace_id.clone())
            .or(mission_ws.data_workspace_id),
        data_workspace_slug: bundle_ws
            .as_ref()
            .and_then(|b| b.data_workspace_slug.clone())
            .or(mission_ws.data_workspace_slug),
        allow_public_workspace_read: bundle_ws
            .as_ref()
            .and_then(|b| b.allow_public_workspace_read)
            .or(mission_ws.allow_public_workspace_read),
        public_workspace_id: bundle_ws
            .as_ref()
            .and_then(|b| b.public_workspace_id.clone())
            .or(mission_ws.public_workspace_id),
    };

    let has_c12_ws = c12_source.data_workspace_id.is_some();
    if let Some(ref locked) = cfg.trust.data_workspace_scope {
        if let Some(ref raw_id) = c12_source.data_workspace_id {
            let parsed =
                Uuid::parse_str(raw_id.trim()).map_err(|_| BootstrapError::IntegrityViolation {
                    reason: String::from(
                        "data_workspace_id du bundle C12 n'est pas un UUID valide",
                    ),
                })?;
            if parsed != locked.data_workspace_id {
                return Err(BootstrapError::IntegrityViolation {
                    reason: format!(
                        "divergence data_workspace_id entre le bundle C12 ({parsed}) et l'environnement AI-Guard verrouillé ({})",
                        locked.data_workspace_id
                    ),
                });
            }
        }
        if let Some(ref slug) = c12_source.data_workspace_slug {
            let valid_slug = crate::workspace_scope::validate_workspace_slug(slug)?;
            if locked.data_workspace_slug != "workspace" && valid_slug != locked.data_workspace_slug
            {
                return Err(BootstrapError::IntegrityViolation {
                    reason: format!(
                        "divergence data_workspace_slug entre le bundle C12 ('{valid_slug}') et l'environnement AI-Guard ('{}')",
                        locked.data_workspace_slug
                    ),
                });
            }
        }
        if let Some(bundle_pub) = c12_source.allow_public_workspace_read
            && bundle_pub != locked.allow_public_workspace_read
        {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "divergence allow_public_workspace_read entre le bundle C12 ({bundle_pub}) et le périmètre verrouillé ({})",
                    locked.allow_public_workspace_read
                ),
            });
        }
        return Ok(Some(locked.clone()));
    }

    if has_c12_ws {
        return DataWorkspaceScope::resolve_from_process_env(Some(&c12_source), true);
    }
    Ok(None)
}

fn extract_and_verify_workflow_version(
    workflow_text_utf8: &str,
    expected_workflow_id: &str,
) -> Result<u32, BootstrapError> {
    let parsed: Value = from_json_str_strict(workflow_text_utf8).map_err(|err| {
        BootstrapError::IntegrityViolation {
            reason: format!("définition JSON du workflow décodée invalide : {err}"),
        }
    })?;
    let doc_wf_id = parsed
        .get("workflow_id")
        .and_then(Value::as_str)
        .ok_or_else(|| BootstrapError::IntegrityViolation {
            reason: String::from("champ workflow_id absent du document workflow"),
        })?;
    if doc_wf_id != expected_workflow_id {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "workflow_id du document '{doc_wf_id}' != workflow manifeste '{expected_workflow_id}'"
            ),
        });
    }
    let version_u64 = parsed
        .get("version")
        .and_then(Value::as_u64)
        .ok_or_else(|| BootstrapError::IntegrityViolation {
            reason: String::from("champ version absent ou non entier positif dans le workflow"),
        })?;
    let version_u32 =
        u32::try_from(version_u64).map_err(|_| BootstrapError::IntegrityViolation {
            reason: format!("version du workflow {version_u64} hors plage u32"),
        })?;
    if version_u32 < 1 {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("version du workflow doit être >= 1"),
        });
    }
    Ok(version_u32)
}

#[expect(
    clippy::too_many_lines,
    reason = "Chaîne IPC atomique CreateProject/Draft/Validate/Publish et leurs 3 relectures obligatoires"
)]
async fn apply_and_reread_workflow(
    ipc: &mut UnleashClient,
    cfg: &ValidatedAifmBootstrapConfig,
    manifest: &WorkerMissionManifest,
    workflow_text_utf8: &str,
    raw_workflow_digest: Sha256Digest,
    local_doc_version: u32,
) -> Result<PinnedWorkflowBinding, BootstrapError> {
    let m_bytes = cfg.mission.mission_id.as_bytes();
    let a_bytes = cfg.mission.attempt_id.as_bytes();
    let adm_uuid = parse_canonical_uuid(&manifest.admission_id).map_err(|reason| {
        BootstrapError::IntegrityViolation {
            reason: format!("admission_id invalide : {reason}"),
        }
    })?;
    let adm_bytes = adm_uuid.as_bytes();
    let authority_generation = ipc.hello().authority_generation;

    let project_uuid = parse_canonical_uuid(&manifest.mission.project_id).map_err(|reason| {
        BootstrapError::IntegrityViolation {
            reason: format!("mission.project_id invalide : {reason}"),
        }
    })?;
    let project_id = ProjectId::from_uuid(project_uuid);

    ensure_project_exists(
        ipc,
        authority_generation,
        project_id,
        &manifest.workflow.name,
        m_bytes,
        a_bytes,
    )
    .await?;

    // 3a. CreateWorkflowDraft + GetWorkflowDraft readback
    let draft_id = DraftId::from_uuid(derive_uuid(
        "workflow-draft",
        &[m_bytes, a_bytes, adm_bytes],
    ));
    let create_draft_cmd = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(derive_uuid(
            "req-create-draft",
            &[m_bytes, a_bytes, adm_bytes],
        )),
        command_id: CommandId::from_uuid(derive_uuid(
            "cmd-create-draft",
            &[m_bytes, a_bytes, adm_bytes],
        )),
        authority_generation,
        actor_ref: None,
        project_id: Some(project_id),
        aggregate_id: draft_id.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: String::from("CreateWorkflowDraft"),
        payload: object_from_value(json!({
            "source": {
                "kind": "text",
                "text": workflow_text_utf8,
            }
        }))?,
    };
    let draft_rcpt = send_checked_command(ipc, &create_draft_cmd, "CreateWorkflowDraft").await?;

    let draft_query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(derive_uuid(
            "req-get-draft",
            &[m_bytes, a_bytes, adm_bytes],
        )),
        query_type: String::from("GetWorkflowDraft"),
        project_id: Some(project_id),
        payload: object_from_value(json!({ "draft_id": draft_id }))?,
    };
    let draft_resp = ipc.query(&draft_query).await?;
    let draft_proj: WorkflowDraftProjection =
        serde_json::from_value(draft_resp.result).map_err(|err| {
            BootstrapError::IntegrityViolation {
                reason: format!("projection GetWorkflowDraft invalide : {err}"),
            }
        })?;
    if draft_proj.project_id != project_id
        || draft_proj.draft_id != draft_id
        || draft_proj.revision != draft_rcpt.new_revision
        || draft_proj.text != workflow_text_utf8
        || draft_proj.text_hash != raw_workflow_digest
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "relecture GetWorkflowDraft divergente des octets ou du digest AIFM",
            ),
        });
    }

    // 3b. ValidateWorkflowDraft + GetWorkflowValidation readback
    let validation_report_id = derive_uuid("validation-report", &[m_bytes, a_bytes, adm_bytes]);
    let validate_cmd = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(derive_uuid(
            "req-validate-draft",
            &[m_bytes, a_bytes, adm_bytes],
        )),
        command_id: CommandId::from_uuid(derive_uuid(
            "cmd-validate-draft",
            &[m_bytes, a_bytes, adm_bytes],
        )),
        authority_generation,
        actor_ref: None,
        project_id: Some(project_id),
        aggregate_id: validation_report_id,
        expected_revision: Revision::INITIAL,
        command_type: String::from("ValidateWorkflowDraft"),
        payload: object_from_value(json!({
            "draft_id": draft_id,
            "draft_revision": draft_proj.revision,
            "catalogue_snapshot_ref": null,
        }))?,
    };
    let _val_rcpt = send_checked_command(ipc, &validate_cmd, "ValidateWorkflowDraft").await?;

    let val_query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(derive_uuid(
            "req-get-validation",
            &[m_bytes, a_bytes, adm_bytes],
        )),
        query_type: String::from("GetWorkflowValidation"),
        project_id: Some(project_id),
        payload: object_from_value(json!({ "validation_report_id": validation_report_id }))?,
    };
    let val_resp = ipc.query(&val_query).await?;
    let val_proj: WorkflowValidationProjection =
        serde_json::from_value(val_resp.result).map_err(|err| {
            BootstrapError::IntegrityViolation {
                reason: format!("projection GetWorkflowValidation invalide : {err}"),
            }
        })?;
    if val_proj.project_id != project_id
        || val_proj.validation_report_id != validation_report_id
        || val_proj.draft_id != draft_id
        || val_proj.draft_revision != draft_proj.revision
        || val_proj.draft_digest != raw_workflow_digest
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("rapport GetWorkflowValidation incohérent avec le brouillon relu"),
        });
    }
    if val_proj.status != WorkflowValidationStatus::Valid {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "validation workflow invalide ({} diagnostic(s))",
                val_proj.diagnostics.len()
            ),
        });
    }
    let normalized_digest =
        val_proj
            .normalized_digest
            .ok_or_else(|| BootstrapError::IntegrityViolation {
                reason: String::from("normalized_digest absent du rapport de validation valide"),
            })?;

    // 3c. PublishWorkflowVersion + GetWorkflowVersion readback
    let expected_previous_version =
        local_doc_version
            .checked_sub(1)
            .ok_or_else(|| BootstrapError::IntegrityViolation {
                reason: String::from("version locale du document workflow doit être >= 1"),
            })?;
    let publish_cmd = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(derive_uuid(
            "req-publish-version",
            &[m_bytes, a_bytes, adm_bytes],
        )),
        command_id: CommandId::from_uuid(derive_uuid(
            "cmd-publish-version",
            &[m_bytes, a_bytes, adm_bytes],
        )),
        authority_generation,
        actor_ref: None,
        project_id: Some(project_id),
        aggregate_id: draft_id.as_uuid(),
        expected_revision: draft_proj.revision,
        command_type: String::from("PublishWorkflowVersion"),
        payload: object_from_value(json!({
            "draft_id": draft_id,
            "draft_revision": draft_proj.revision,
            "validation_report_id": validation_report_id,
            "normalized_digest": normalized_digest,
            "workflow_id": manifest.workflow.name,
            "expected_previous_version": expected_previous_version,
        }))?,
    };
    let pub_rcpt = send_checked_command(ipc, &publish_cmd, "PublishWorkflowVersion").await?;
    let raw_wvid = pub_rcpt
        .result_ref
        .as_deref()
        .and_then(|r| r.strip_prefix("workflow-version:"))
        .ok_or_else(|| BootstrapError::IntegrityViolation {
            reason: String::from(
                "result_ref workflow-version:<uuid> absent du reçu de publication",
            ),
        })?;
    let workflow_version_id =
        parse_canonical_uuid(raw_wvid).map_err(|reason| BootstrapError::IntegrityViolation {
            reason: format!("workflow_version_id du reçu invalide : {reason}"),
        })?;

    let ver_query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(derive_uuid(
            "req-get-version",
            &[m_bytes, a_bytes, adm_bytes],
        )),
        query_type: String::from("GetWorkflowVersion"),
        project_id: Some(project_id),
        payload: object_from_value(json!({ "workflow_version_id": raw_wvid }))?,
    };
    let ver_resp = ipc.query(&ver_query).await?;
    let ver_proj: WorkflowVersionProjection =
        serde_json::from_value(ver_resp.result).map_err(|err| {
            BootstrapError::IntegrityViolation {
                reason: format!("projection GetWorkflowVersion invalide : {err}"),
            }
        })?;

    let expected_report_str = validation_report_id.hyphenated().to_string();
    if ver_proj.workflow_version_id != raw_wvid
        || ver_proj.workflow_id != manifest.workflow.name
        || ver_proj.version != local_doc_version
        || ver_proj.visibility != "published"
        || ver_proj.content_hash != normalized_digest
        || ver_proj.validation_report_id.as_deref() != Some(expected_report_str.as_str())
        || ver_proj.publication_project_id != Some(project_id)
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "relecture GetWorkflowVersion divergente de la publication ou du rapport de validation",
            ),
        });
    }

    Ok(PinnedWorkflowBinding {
        project_id,
        workflow_id: manifest.workflow.name.clone(),
        local_version: ver_proj.version,
        workflow_version_id,
        draft_id,
        validation_report_id,
        raw_digest: raw_workflow_digest,
        normalized_digest,
    })
}

async fn ensure_project_exists(
    ipc: &mut UnleashClient,
    authority_generation: AuthorityGeneration,
    project_id: ProjectId,
    workflow_name: &str,
    mission_bytes: &[u8],
    attempt_bytes: &[u8],
) -> Result<(), BootstrapError> {
    let get_project = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(derive_uuid(
            "req-get-project",
            &[
                project_id.as_uuid().as_bytes(),
                mission_bytes,
                attempt_bytes,
            ],
        )),
        query_type: String::from("GetProject"),
        project_id: Some(project_id),
        payload: Map::new(),
    };
    match ipc.query(&get_project).await {
        Ok(_) => return Ok(()),
        Err(ClientError::Remote(err)) if err.code == ErrorCode::NotFoundOrHidden => {}
        Err(other) => return Err(BootstrapError::Client(other)),
    }

    let create_cmd = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(derive_uuid(
            "req-create-project",
            &[
                project_id.as_uuid().as_bytes(),
                mission_bytes,
                attempt_bytes,
            ],
        )),
        command_id: CommandId::from_uuid(derive_uuid(
            "cmd-create-project",
            &[project_id.as_uuid().as_bytes()],
        )),
        authority_generation,
        actor_ref: None,
        project_id: Some(project_id),
        aggregate_id: project_id.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: String::from("CreateProject"),
        payload: object_from_value(json!({
            "name": format!("aifm-{workflow_name}"),
            "weight": 1,
        }))?,
    };
    let _rcpt = send_checked_command(ipc, &create_cmd, "CreateProject").await?;
    let _confirm = ipc.query(&get_project).await?;
    Ok(())
}

pub(crate) async fn send_checked_command(
    ipc: &mut UnleashClient,
    envelope: &CommandEnvelope,
    operation: &'static str,
) -> Result<CommandReceipt, BootstrapError> {
    let receipt = ipc.send_command(envelope).await?;
    if !matches!(
        receipt.state,
        ReceiptState::Completed | ReceiptState::Accepted
    ) {
        return Err(BootstrapError::DaemonCommandRejected {
            operation,
            detail: format!("reçu dans l'état {:?}", receipt.state),
        });
    }
    Ok(receipt)
}

enum ReadAckOutcome {
    Recovered(Box<WorkerAcknowledgementReceipt>),
    NotRecordedYet,
}

async fn read_acknowledgement_with_retry(
    client: &AifmHttpClient,
    read_req: &WorkerAcknowledgementReadRequest,
    expires_at: i64,
    options: &BootstrapOptions,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<ReadAckOutcome, BootstrapError> {
    let mut attempt: u32 = 0;
    loop {
        attempt = attempt.saturating_add(1);
        match client.read_acknowledgement_attempt(read_req).await {
            Ok(EndpointOutcome::Ok(receipt)) => {
                return Ok(ReadAckOutcome::Recovered(Box::new(receipt)));
            }
            Ok(EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            }) => {
                wait_before_503_retry(
                    attempt,
                    UnavailableStatus {
                        status,
                        code,
                        retry_after_secs,
                        operation: "/acknowledgement",
                    },
                    Some(expires_at),
                    options,
                    clock_now_secs,
                )
                .await?;
            }
            Err(BootstrapError::AifmConflict { .. }) => {
                return Ok(ReadAckOutcome::NotRecordedYet);
            }
            Err(err) => return Err(err),
        }
    }
}

async fn acknowledge_with_recovery(
    client: &AifmHttpClient,
    ack_req: &WorkerAcknowledgementRequest,
    read_req: &WorkerAcknowledgementReadRequest,
    probe_acknowledgement_first: bool,
    expires_at: i64,
    options: &BootstrapOptions,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<(WorkerAcknowledgementReceipt, bool), BootstrapError> {
    if probe_acknowledgement_first
        && let ReadAckOutcome::Recovered(receipt) =
            read_acknowledgement_with_retry(client, read_req, expires_at, options, clock_now_secs)
                .await?
    {
        return Ok((*receipt, true));
    }

    if clock_now_secs() >= expires_at {
        return Err(BootstrapError::AifmRejected {
            status: 403,
            code: String::from("MISSION_EXPIRED_BEFORE_ACK"),
            retryable: false,
            retry_after_secs: None,
        });
    }

    let mut availability_attempts: u32 = 0;
    let mut drop_replays: u32 = 0;
    loop {
        match client.acknowledge_attempt(ack_req).await {
            Ok(EndpointOutcome::Ok(receipt)) => return Ok((receipt, false)),
            Ok(EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            }) => {
                availability_attempts = availability_attempts.saturating_add(1);
                wait_before_503_retry(
                    availability_attempts,
                    UnavailableStatus {
                        status,
                        code,
                        retry_after_secs,
                        operation: "/acknowledge",
                    },
                    Some(expires_at),
                    options,
                    clock_now_secs,
                )
                .await?;
            }
            Err(
                err @ BootstrapError::HttpTransport {
                    timed_out: true, ..
                },
            ) => {
                // Perte de réponse ou coupure après envoi : relire le reçu avec le même couple
                // (mission_id, attempt_id) sans jamais régénérer un nouvel acknowledgement_id.
                match read_acknowledgement_with_retry(
                    client,
                    read_req,
                    expires_at,
                    options,
                    clock_now_secs,
                )
                .await?
                {
                    ReadAckOutcome::Recovered(receipt) => return Ok((*receipt, true)),
                    ReadAckOutcome::NotRecordedYet => {
                        if drop_replays >= MAX_PRE_COMMIT_DROP_REPLAYS {
                            return Err(err);
                        }
                        if clock_now_secs() >= expires_at {
                            return Err(BootstrapError::AifmRejected {
                                status: 403,
                                code: String::from("MISSION_EXPIRED_BEFORE_ACK"),
                                retryable: false,
                                retry_after_secs: None,
                            });
                        }
                        drop_replays = drop_replays.saturating_add(1);
                    }
                }
            }
            Err(err) => return Err(err),
        }
    }
}

fn verify_acknowledgement_receipt(
    receipt: &WorkerAcknowledgementReceipt,
    manifest: &WorkerMissionManifest,
    cfg: &ValidatedAifmBootstrapConfig,
    expected_ack_id: Uuid,
    sent_report: &AppliedWorkflowReport,
) -> Result<(), BootstrapError> {
    let expected_assignment = VerifiedAssignment::from_manifest(&manifest.mission);
    if receipt.server_verified.assignment != expected_assignment {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("server_verified.assignment divergent du manifeste attribué"),
        });
    }
    let expected_installation = cfg.trust.expected_installation_id.hyphenated().to_string();
    verify_receipt_envelope(
        receipt,
        expected_ack_id,
        &manifest.admission_id,
        &manifest.workflow.digest,
        &manifest.mission.tenant_id,
        &expected_installation,
        sent_report,
    )
}

fn verify_receipt_envelope(
    receipt: &WorkerAcknowledgementReceipt,
    expected_ack_id: Uuid,
    expected_admission_id: &str,
    expected_publication_digest: &str,
    expected_tenant_id: &str,
    expected_installation_id: &str,
    expected_report: &AppliedWorkflowReport,
) -> Result<(), BootstrapError> {
    if receipt.schema_version != SCHEMA_ACK_RECEIPT_V1 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version du reçu '{}' != '{SCHEMA_ACK_RECEIPT_V1}'",
                receipt.schema_version
            ),
        });
    }
    if receipt.status != STATUS_WORKER_DECLARATION_RECORDED {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "statut du reçu '{}' != '{STATUS_WORKER_DECLARATION_RECORDED}'",
                receipt.status
            ),
        });
    }
    let expected_ack_str = expected_ack_id.hyphenated().to_string();
    if receipt.acknowledgement_id != expected_ack_str {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "acknowledgement_id du reçu '{}' != attendu '{expected_ack_str}'",
                receipt.acknowledgement_id
            ),
        });
    }
    if receipt.server_verified.admission_id != expected_admission_id {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("server_verified.admission_id divergent"),
        });
    }
    if receipt.server_verified.publication_digest != expected_publication_digest {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("server_verified.publication_digest divergent"),
        });
    }
    if receipt.server_verified.identity.tenant_id != expected_tenant_id
        || receipt.server_verified.identity.installation_id != expected_installation_id
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "server_verified.identity divergent du tenant ou de l'installation",
            ),
        });
    }
    if receipt.worker_report != *expected_report {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("worker_report retourné divergent du rapport émis"),
        });
    }
    Ok(())
}

fn resolve_acknowledgement_id(
    existing: Option<&PersistedBootstrapState>,
    mission_id: Uuid,
    attempt_id: Uuid,
    admission_id: Uuid,
) -> Result<Uuid, BootstrapError> {
    let deterministic = derive_uuid(
        "acknowledgement-id",
        &[
            mission_id.as_bytes(),
            attempt_id.as_bytes(),
            admission_id.as_bytes(),
        ],
    );
    if let Some(prev) = existing {
        let prev_adm = parse_canonical_uuid(&prev.admission_id).map_err(|reason| {
            BootstrapError::StatePersistence {
                path: String::from("state_file_path"),
                reason: format!("admission_id persisté invalide : {reason}"),
            }
        })?;
        if prev_adm != admission_id && prev.ack_dispatched {
            return Err(BootstrapError::StatePersistence {
                path: String::from("state_file_path"),
                reason: String::from(
                    "state_file_path déjà engagé pour une autre admission_id (refus d'écrasement)",
                ),
            });
        }
        let prev_ack = parse_canonical_uuid(&prev.acknowledgement_id).map_err(|reason| {
            BootstrapError::StatePersistence {
                path: String::from("state_file_path"),
                reason: format!("acknowledgement_id persisté invalide : {reason}"),
            }
        })?;
        return Ok(prev_ack);
    }
    Ok(deterministic)
}

pub(crate) fn derive_uuid(tag: &str, parts: &[&[u8]]) -> Uuid {
    let mut hasher = Sha256::new();
    hasher.update(b"unleash.aifm.bootstrap.v1:");
    hasher.update(tag.as_bytes());
    hasher.update([0u8]);
    for part in parts {
        let len_bytes = u64::try_from(part.len()).unwrap_or(u64::MAX).to_be_bytes();
        hasher.update(len_bytes);
        hasher.update(part);
    }
    let digest = hasher.finalize();
    let mut raw = [0u8; 16];
    for (dst, src) in raw.iter_mut().zip(digest.iter().copied()) {
        *dst = src;
    }
    uuid::Builder::from_random_bytes(raw).into_uuid()
}

pub(crate) fn object_from_value(value: Value) -> Result<Map<String, Value>, BootstrapError> {
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(BootstrapError::IntegrityViolation {
            reason: String::from("objet JSON attendu"),
        }),
    }
}

/// Formate un résumé humain concis du résultat de bootstrap (zéro secret affiché).
#[must_use]
pub fn format_human_summary(outcome: &BootstrapOutcome) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "AIFM bootstrap ok: mission={} attempt={} aifm_revision={} local_version={} workflow_version_id={} runs_started={}",
        outcome.mission_id,
        outcome.attempt_id,
        outcome.aifm_revision,
        outcome.pinned_workflow.local_version,
        outcome.pinned_workflow.workflow_version_id,
        outcome.business_runs_started,
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::MAX_STATE_FILE_BYTES;

    #[test]
    fn deterministic_uuid_is_stable_and_domain_separated() {
        let m = Uuid::from_u128(0x1111);
        let a = Uuid::from_u128(0x2222);
        let adm = Uuid::from_u128(0x3333);

        let one = derive_uuid(
            "acknowledgement-id",
            &[m.as_bytes(), a.as_bytes(), adm.as_bytes()],
        );
        let two = derive_uuid(
            "acknowledgement-id",
            &[m.as_bytes(), a.as_bytes(), adm.as_bytes()],
        );
        let other = derive_uuid(
            "workflow-draft",
            &[m.as_bytes(), a.as_bytes(), adm.as_bytes()],
        );

        assert_eq!(one, two);
        assert_ne!(one, other);
        assert_eq!(
            parse_canonical_uuid(&one.hyphenated().to_string()).unwrap(),
            one
        );
    }

    #[test]
    fn workflow_version_extraction_validates_id_and_positive_version() {
        let ok = r#"{"workflow_id":"abc","version":1}"#;
        assert_eq!(extract_and_verify_workflow_version(ok, "abc").unwrap(), 1);
        assert!(extract_and_verify_workflow_version(ok, "other").is_err());
        assert!(
            extract_and_verify_workflow_version(r#"{"workflow_id":"abc","version":0}"#, "abc")
                .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn load_existing_state_enforces_nofollow_uid_0600_and_size_before_read() {
        use std::os::unix::fs::PermissionsExt as _;
        use unleash_testkit::local_test_dir;

        let dir = local_test_dir("aifm-state-fstat").unwrap();
        let mission_id = Uuid::from_u128(0xAA01);
        let attempt_id = Uuid::from_u128(0xBB01);
        let admission_id = Uuid::from_u128(0xCC01);
        let ack_id = Uuid::from_u128(0xDD01);

        let missing = dir.path().join("missing-state.json");
        assert!(
            load_bootstrap_state(&missing, mission_id, attempt_id)
                .unwrap()
                .is_none()
        );

        let state = PersistedBootstrapState {
            schema_version: String::from(SCHEMA_BOOTSTRAP_STATE_V1),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            admission_id: admission_id.hyphenated().to_string(),
            acknowledgement_id: ack_id.hyphenated().to_string(),
            ack_dispatched: true,
            ack_confirmed: false,
            report: None,
            stage: Some(BootstrapStage::AckDispatched),
            run_id: None,
            tenant_id: None,
            policy_digest: None,
            claim_id: None,
            pinned_workflow: None,
            local_run_started: false,
            mission_kind: None,
            manifest_is_v2: None,
            manifest_allow_external: None,
            manifest_model_policy: None,
            manifest_egress_profile: None,
            materialized_bundle: None,
            data_workspace_id: None,
        };
        let state_path = dir.path().join("state.json");
        save_bootstrap_state(&state_path, &state).unwrap();
        let loaded = load_bootstrap_state(&state_path, mission_id, attempt_id)
            .unwrap()
            .expect("valid state loaded");
        assert!(loaded.ack_dispatched && !loaded.ack_confirmed);

        // Symlink refusé via O_NOFOLLOW même vers un fichier 0600 légitime.
        let symlink_path = dir.path().join("state-link.json");
        std::os::unix::fs::symlink(&state_path, &symlink_path).unwrap();
        assert!(matches!(
            load_bootstrap_state(&symlink_path, mission_id, attempt_id).unwrap_err(),
            BootstrapError::StatePersistence { .. }
        ));

        // Permissions 0644 refusées avant lecture.
        std::fs::set_permissions(&state_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            load_bootstrap_state(&state_path, mission_id, attempt_id).unwrap_err(),
            BootstrapError::StatePersistence { .. }
        ));

        // Taille > 256 KiB refusée sur fstat avant allocation/lecture complète.
        let oversized = dir.path().join("oversized.json");
        std::fs::write(&oversized, vec![b' '; MAX_STATE_FILE_BYTES + 1]).unwrap();
        std::fs::set_permissions(&oversized, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(
            load_bootstrap_state(&oversized, mission_id, attempt_id).unwrap_err(),
            BootstrapError::StatePersistence { .. }
        ));
    }
}
