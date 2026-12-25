// SPDX-License-Identifier: Apache-2.0
//! Exécution Tranche 2 AIFM C12 (`ADR-24`) : `claim-start` atomique, `CreateRun`/`StartRun`
//! épinglés, récupération `review-context` et réconciliation durable `review-report` / `/read`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use unleash_client::UnleashClient;
use unleash_domain::{CommandId, MissionId, RequestId, Revision, RunId, Sha256Digest};
use unleash_platform::assert_not_under_claude;
use unleash_protocol::{
    CommandEnvelope, CreateRunPayload, CreateRunPurpose, ProtocolVersion, QueryEnvelope,
};
use uuid::Uuid;

use crate::bootstrap::{
    BootstrapOptions, DaemonBootstrapIdentity, MaterializedWorkflowBundleV1, PinnedWorkflowBinding,
    UnavailableStatus, connect_and_preflight_daemon, derive_uuid,
    execute_bootstrap_to_ack_confirmed_with_manifest, extract_daemon_identity, object_from_value,
    resolve_manifest_workspace_scope, send_checked_command,
    verify_pinned_workflow_readback_matches_report, wait_before_503_retry,
};
use crate::client::{AifmHttpClient, EndpointOutcome};
use crate::config::{
    AifmBootstrapConfig, ValidatedAifmBootstrapConfig, WorkerBootstrapConfig,
    normalize_strict_https_origin,
};
use crate::error::BootstrapError;
use crate::journal::{
    BootstrapStage, CheckpointJournalStage, PersistedBootstrapState, PersistedCheckpointState,
    PersistedPendingBatchReportEnvelope, PersistedResumeDispatchState, PersistedReviewState,
    ResumeDispatchStage, ReviewStage, SCHEMA_CHECKPOINT_JOURNAL_V2, SCHEMA_RESUME_JOURNAL_V2,
    SCHEMA_REVIEW_JOURNAL_V1, acquire_lock_blocking, default_checkpoint_journal_path,
    default_resume_journal_path, default_review_journal_path, load_bootstrap_state,
    load_checkpoint_state, load_pending_batch_report_envelope, load_resume_dispatch_state,
    load_review_state, remove_pending_batch_report_envelope, save_bootstrap_state,
    save_checkpoint_state, save_pending_batch_report_envelope, save_resume_dispatch_state,
    save_review_state,
};
use crate::v2::{
    BatchItemOutcome, BatchShardItem, BatchShardReport, ItemDisposition,
    MAX_BATCH_REPORT_REQUEST_BYTES, WorkerAttemptReceiptStatus, WorkerAttemptReceiptStatusResponse,
    WorkerBatchReportReceipt, WorkerBatchReportRequest, WorkerItemCommitReceipt,
    WorkerItemCommitRequest, WorkerShardContextRequest,
};
use crate::wire::{
    AppliedWorkflowReport, ERR_REVIEW_REPORT_CONFLICT, ERR_REVIEW_REPORT_NOT_RECORDED, MissionKind,
    SCHEMA_REVIEW_REPORT_V1, STATUS_WORKER_REVIEW_RECORDED, StartClaimDisposition,
    WorkerMissionManifest, WorkerModelPolicy, WorkerReviewContext, WorkerReviewContextRequest,
    WorkerReviewReportReadRequest, WorkerReviewReportReceipt, WorkerReviewReportRequest,
    WorkerStartClaim, WorkerStartClaimRequest, canonical_ascii_json_bytes,
    encode_bounded_utf8_request_with_limit, parse_canonical_uuid, prefixed_sha256,
    validate_git_revision_40, validate_report_markdown,
};
use crate::wire_v2::{
    ApprovalResolutionV1_1, ArtifactKind, ArtifactProvenance,
    CHECKPOINT_STATE_WAITING_HUMAN_APPROVAL, CheckpointState, ERR_APPROVAL_DENIED_OR_REVOKED,
    ERR_MISSION_REVOKED, LlmRelayCapability, SuspendedCheckpointBlob, ToolExecutionOutcome,
    ToolProxyExecuteRequest, WorkerArtifactReceipt, WorkerArtifactRequest, WorkerCheckpointReceipt,
    WorkerCheckpointRequest, WorkerEventKind, WorkerEventReceipt, WorkerEventRequest,
    WorkerLlmRelayRequest, WorkerLlmRelayResponse, WorkerResumeContext, WorkerResumeContextRequest,
    checked_next_event_sequence, require_canonical_uuid, sanitize_empty_action_payload,
    validate_connector_id, validate_pod_uid, validate_sanitized_action_payload,
    validate_step_identifier, validate_strict_https_endpoint_url,
};
use crate::workspace_scope::DataWorkspaceScope;

/// Version de schéma de la sortie structurée `ClaimStartOutcome`.
pub const SCHEMA_CLAIM_START_OUTCOME_V1: &str = "unleash.aifm-claim-start-outcome.v1";

/// Version de schéma de la sortie structurée `WorkerRunOutcome`.
pub const SCHEMA_WORKER_RUN_OUTCOME_V1: &str = "unleash.aifm-worker-run-outcome.v1";

/// Version de schéma du rapport structuré de suspension propre Pod 1 (`WAITING_HUMAN_APPROVAL`).
pub const SCHEMA_CHECKPOINT_SUSPEND_REPORT_V2: &str = "unleash.aifm-checkpoint-suspend-report.v2";

/// Version de schéma du rapport structuré d'achèvement `worker-missions.v2`.
pub const SCHEMA_WORKER_V2_COMPLETION_V2: &str = "unleash.aifm-worker-v2-completion.v2";

/// Version de schéma de la sortie structurée de reprise Pod 2 (`unleash worker resume`).
pub const SCHEMA_WORKER_RESUME_OUTCOME_V2: &str = "unleash.aifm-worker-resume-outcome.v2";

/// Version de schéma de la sortie structurée du relais LLM Zero-Secret (`unleash worker llm-relay`).
pub const SCHEMA_WORKER_LLM_RELAY_OUTCOME_V2: &str = "unleash.aifm-worker-llm-relay-outcome.v2";

/// Version de schéma de la sortie structurée d'un shard batch ADR-26 (`unleash worker batch`).
pub const SCHEMA_WORKER_BATCH_OUTCOME_V2: &str = "unleash.aifm-worker-batch-outcome.v2";

/// Intervalle de scrutation `GetRun` sur `unleashd`.
const RUN_OBSERVE_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Retourne `true` uniquement si l'état terminal observé du run local correspond à une exécution
/// réussie (`"completed"` ou `"succeeded"` émis par `RunState::Succeeded` du daemon).
#[must_use]
pub fn is_terminal_completed_run_state(local_run_state: &str) -> bool {
    matches!(local_run_state, "completed" | "succeeded")
}

/// Valide qu'une étape `worker-missions.v2` n'est autorisée à émettre [`WorkerStepDecision::Complete`]
/// que si le run local du daemon s'est terminé sur un état terminal réussi (`completed`/`succeeded`).
///
/// # Errors
/// Retourne [`BootstrapError::DaemonCommandRejected`] pour `failed`/`cancelled`/`aborted` et
/// [`BootstrapError::UncertainStartState`] pour tout autre état non complété ou expiré.
pub fn validate_worker_step_completion_state(local_run_state: &str) -> Result<(), BootstrapError> {
    if is_terminal_completed_run_state(local_run_state) {
        return Ok(());
    }
    if matches!(local_run_state, "failed" | "cancelled" | "aborted") {
        return Err(BootstrapError::DaemonCommandRejected {
            operation: "StartRun",
            detail: format!(
                "refus de clôture Complete : le run local s'est terminé en état '{local_run_state}'"
            ),
        });
    }
    Err(BootstrapError::UncertainStartState {
        stage: String::from("timed_out"),
        reason: format!(
            "refus de clôture Complete : état local non terminal ou expiré '{local_run_state}'"
        ),
    })
}

/// Résultat structuré d'un démarrage atomique `claim-start` + `CreateRun`/`StartRun` épinglé.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimStartOutcome {
    /// Identifiant de contrat (`unleash.aifm-claim-start-outcome.v1`).
    pub schema_version: String,
    /// Statut nominal (`"started"`).
    pub status: String,
    /// UUID de la mission attribuée.
    pub mission_id: Uuid,
    /// UUID de la tentative attribuée.
    pub attempt_id: Uuid,
    /// UUID de l'admission Guard rapprochée.
    pub admission_id: Uuid,
    /// UUID de l'acquittement durable enregistré.
    pub acknowledgement_id: Uuid,
    /// UUID de la réclamation atomique `emit_once`.
    pub claim_id: Uuid,
    /// Disposition retournée par `/claim-start` (toujours `emit_once`).
    pub disposition: StartClaimDisposition,
    /// Révision immuable AIFM attribuée (ex. `7` pour `abc@7`).
    pub aifm_revision: i64,
    /// Nombre d'exécutions métier lancées par cette commande (strictement `1`).
    pub business_runs_started: u64,
    /// UUID du run local créé et démarré sur `unleashd`.
    pub run_id: Uuid,
    /// État observé via `GetRun` juste après `StartRun`.
    pub local_run_state: String,
    /// Nombre d'actions/étapes DAG réellement achevées observées sur `GetRun` (`HYP-UNL-050`).
    #[serde(default)]
    pub dag_actions_completed: u64,
    /// Nombre total d'actions/étapes DAG observées sur `GetRun` (`HYP-UNL-050`).
    #[serde(default)]
    pub dag_actions_total: u64,
    /// Empreinte de définition observée via `GetRun`.
    pub definition_hash: Sha256Digest,
    /// Coordonnées locales exactes du workflow épinglé.
    pub pinned_workflow: PinnedWorkflowBinding,
    /// Identité du daemon local utilisée.
    pub daemon: DaemonBootstrapIdentity,
    /// Déclaration acquittée auprès d'AIFM C12.
    pub aifm_report: AppliedWorkflowReport,
}

/// Entrée fermée retournée par la fonction métier locale de revue (`review_worker.py`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewReportInput {
    /// Commit Git effectivement examiné (doit égaler exactement `context.source_commit`).
    pub source_commit: String,
    /// Rapport Markdown produit (`!trim().is_empty()`, JSON ASCII canonique `<= 32 768`).
    pub report_markdown: String,
}

/// Options réglables pour l'exécution complète `run` et la reprise `--resume-review`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewRunOptions {
    /// Options de transport IPC et backoff `503`.
    pub bootstrap: BootstrapOptions,
    /// Chemin optionnel du journal privé `0600` de revue (défaut : `<state_file_path>.review.json`).
    pub review_journal_path: Option<PathBuf>,
    /// Identifiant attendu optionnel pour `dispatch_operation_id` (si transmis par l'environnement d'installation).
    pub expected_dispatch_operation_id: Option<Uuid>,
}

/// Résultat structuré complet du pipeline Tranche 2 (`claim-start` + `review-report`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerRunOutcome {
    /// Identifiant de contrat (`unleash.aifm-worker-run-outcome.v1`).
    pub schema_version: String,
    /// Statut nominal (`"completed"` ou `"review_reconciled"`).
    pub status: String,
    /// Synthèse du `claim-start` et du run local (`None` lors d'un `--resume-review`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_start: Option<ClaimStartOutcome>,
    /// Reçu durable `WORKER_REVIEW_RECORDED` vérifié.
    pub review_receipt: WorkerReviewReportReceipt,
    /// `true` si le reçu de revue a été récupéré/confirmé via `/review-report/read`.
    pub recovered_via_read: bool,
}

/// Exécute `bootstrap/ack -> relecture fraîche -> claim-start -> CreateRun/StartRun` (at-most-once).
///
/// # Errors
/// Retourne [`BootstrapError`] en cas de refus, d'expiration, de divergence de relecture,
/// d'état incertain (`already_consumed`, `claiming`, `starting`, `finished`) ou de conflit `409`.
pub async fn run_worker_claim_start(
    cfg: &AifmBootstrapConfig,
    clock_now_secs: impl Fn() -> i64,
) -> Result<ClaimStartOutcome, BootstrapError> {
    run_worker_claim_start_with_options(cfg, BootstrapOptions::default(), clock_now_secs).await
}

/// Exécute `claim-start` + démarrage métier unique avec options explicites (`v1`/`v2`).
///
/// # Errors
/// Retourne [`BootstrapError::UncertainStartState`] si le journal est déjà en `claiming`,
/// `starting` ou `finished`, si `/claim-start` retourne `already_consumed` ou subit une issue
/// inconnue, ou si l'échéance expire après `emit_once`.
pub async fn run_worker_claim_start_v2_with_options(
    cfg: &WorkerBootstrapConfig,
    options: BootstrapOptions,
    clock_now_secs: impl Fn() -> i64,
) -> Result<ClaimStartOutcome, BootstrapError> {
    let internal = run_worker_claim_start_internal(cfg, options, &clock_now_secs).await?;
    Ok(internal.claim_outcome)
}

/// Exécute `claim-start` + démarrage métier unique avec options explicites.
///
/// # Errors
/// Retourne [`BootstrapError::UncertainStartState`] si le journal est déjà en `claiming`,
/// `starting` ou `finished`, si `/claim-start` retourne `already_consumed` ou subit une issue
/// inconnue, ou si l'échéance expire après `emit_once`.
pub async fn run_worker_claim_start_with_options(
    cfg: &AifmBootstrapConfig,
    options: BootstrapOptions,
    clock_now_secs: impl Fn() -> i64,
) -> Result<ClaimStartOutcome, BootstrapError> {
    let unified = WorkerBootstrapConfig::V1(cfg.clone());
    run_worker_claim_start_v2_with_options(&unified, options, clock_now_secs).await
}

struct ClaimStartInternal {
    claim_outcome: ClaimStartOutcome,
    http_client: AifmHttpClient,
    mission_kind: MissionKind,
    is_v2_manifest: bool,
    effective_allow_external: bool,
    effective_model_policy: Option<WorkerModelPolicy>,
    effective_egress_profile: Option<String>,
    materialized_bundle: Option<Box<MaterializedWorkflowBundleV1>>,
    tenant_id: Option<String>,
    data_workspace_scope: Option<DataWorkspaceScope>,
}

#[expect(
    clippy::too_many_lines,
    reason = "Machine à états séquentielle stricte at-most-once du bootstrap jusqu'au StartRun"
)]
async fn run_worker_claim_start_internal(
    cfg: &WorkerBootstrapConfig,
    options: BootstrapOptions,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<ClaimStartInternal, BootstrapError> {
    let state_path = require_state_file_path_v2(cfg)?;
    let (validated, material) = cfg.validate_and_load()?;
    let mut http_client = AifmHttpClient::new(&validated.trust, &material)?;
    drop(material);

    let mut ipc = connect_and_preflight_daemon(&validated, &options, clock_now_secs).await?;
    let daemon_identity = extract_daemon_identity(&ipc)?;
    let _lock = acquire_lock_blocking(&state_path).await?;

    let existing = load_bootstrap_state(
        &state_path,
        validated.mission.mission_id,
        validated.mission.attempt_id,
    )?;
    if let Some(ref prev) = existing
        && matches!(
            prev.effective_stage(),
            BootstrapStage::Claiming | BootstrapStage::Starting | BootstrapStage::Finished
        )
    {
        return Err(BootstrapError::UncertainStartState {
            stage: prev.effective_stage().as_str().to_owned(),
            reason: String::from(
                "démarrage déjà engagé ou terminé pour cette tentative ; aucun redémarrage bootstrap implicite autorisé",
            ),
        });
    }

    let (mut state, fetched_manifest): (PersistedBootstrapState, Option<WorkerMissionManifest>) =
        match existing {
            Some(prev)
                if prev.effective_stage() == BootstrapStage::AckConfirmed
                    && prev.report.is_some()
                    && prev.run_id.is_some()
                    && prev.tenant_id.is_some()
                    && prev.policy_digest.is_some() =>
            {
                (prev, None)
            }
            other => {
                let (_outcome, confirmed, manifest) =
                    execute_bootstrap_to_ack_confirmed_with_manifest(
                        &validated,
                        &http_client,
                        &mut ipc,
                        &daemon_identity,
                        other.as_ref(),
                        &options,
                        clock_now_secs,
                    )
                    .await?;
                (confirmed, manifest)
            }
        };

    let mission_kind = fetched_manifest
        .as_ref()
        .map(WorkerMissionManifest::effective_mission_kind)
        .or(state.mission_kind)
        .unwrap_or(MissionKind::CommitReview);
    let is_v2_manifest = fetched_manifest
        .as_ref()
        .map(WorkerMissionManifest::is_v2)
        .or(state.manifest_is_v2)
        .unwrap_or(mission_kind != MissionKind::CommitReview);
    let manifest_allow_external = fetched_manifest
        .as_ref()
        .and_then(|m| m.allow_external)
        .or(state.manifest_allow_external);
    let manifest_model_policy = fetched_manifest
        .as_ref()
        .and_then(|m| m.model_policy)
        .or(state.manifest_model_policy);
    let effective_egress_profile = fetched_manifest
        .as_ref()
        .and_then(|m| m.egress_profile.clone())
        .or_else(|| state.manifest_egress_profile.clone())
        .or_else(|| validated.trust.egress_profile.clone());
    let effective_model_policy =
        merge_model_policy(validated.trust.model_policy, manifest_model_policy);
    let effective_allow_external = resolve_effective_allow_external(
        validated.trust.allow_external,
        manifest_allow_external,
        effective_model_policy,
    );
    let effective_data_workspace_scope = if let Some(ref manifest) = fetched_manifest {
        resolve_manifest_workspace_scope(manifest, &validated)?
    } else if let Some(ref locked) = validated.trust.data_workspace_scope {
        if let Some(ref persisted_ws) = state.data_workspace_id
            && persisted_ws != &locked.workspace_id_str()
        {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "divergence data_workspace_id entre l'état bootstrap persisté ({persisted_ws}) et le périmètre verrouillé ({})",
                    locked.data_workspace_id
                ),
            });
        }
        Some(locked.clone())
    } else {
        None
    };
    http_client = http_client
        .with_allow_external(effective_allow_external)
        .with_data_workspace_scope(effective_data_workspace_scope.clone());

    let report = state
        .report
        .clone()
        .ok_or_else(|| BootstrapError::StatePersistence {
            path: state_path.display().to_string(),
            reason: String::from("rapport acquitté absent de l'état persisté"),
        })?;
    let admission_uuid = parse_canonical_uuid(&state.admission_id).map_err(|reason| {
        BootstrapError::StatePersistence {
            path: state_path.display().to_string(),
            reason: format!("admission_id persisté invalide : {reason}"),
        }
    })?;
    let acknowledgement_uuid =
        parse_canonical_uuid(&state.acknowledgement_id).map_err(|reason| {
            BootstrapError::StatePersistence {
                path: state_path.display().to_string(),
                reason: format!("acknowledgement_id persisté invalide : {reason}"),
            }
        })?;
    let run_id_str = state
        .run_id
        .clone()
        .ok_or_else(|| BootstrapError::StatePersistence {
            path: state_path.display().to_string(),
            reason: String::from("run_id absent de l'état persisté"),
        })?;
    let run_uuid =
        parse_canonical_uuid(&run_id_str).map_err(|reason| BootstrapError::StatePersistence {
            path: state_path.display().to_string(),
            reason: format!("run_id persisté invalide : {reason}"),
        })?;

    // Relecture fraîche obligatoire avant claim-start : GetDaemonStatus + GetWorkflowValidation +
    // GetWorkflowVersion + égalité stricte avec AppliedWorkflowReport acquitté.
    let pinned_workflow = verify_pinned_workflow_readback_matches_report(
        &mut ipc,
        &validated,
        &daemon_identity,
        &report,
    )
    .await?;
    let inputs = MaterializedWorkflowBundleV1::pinned_run_inputs(
        state.materialized_bundle.as_deref(),
        pinned_workflow.raw_digest,
    )?;

    if clock_now_secs() >= report.expires_at {
        return Err(BootstrapError::AifmRejected {
            status: 403,
            code: String::from("MISSION_EXPIRED_BEFORE_CLAIM"),
            retryable: false,
            retry_after_secs: None,
        });
    }

    let claim_id = derive_uuid(
        "start-claim-id",
        &[
            validated.mission.mission_id.as_bytes(),
            validated.mission.attempt_id.as_bytes(),
            admission_uuid.as_bytes(),
            acknowledgement_uuid.as_bytes(),
        ],
    );
    state.stage = Some(BootstrapStage::Claiming);
    state.claim_id = Some(claim_id.hyphenated().to_string());
    state.pinned_workflow = Some(pinned_workflow.clone());
    save_bootstrap_state(&state_path, &state)?;

    let claim_req = WorkerStartClaimRequest::new(
        validated.mission.mission_id,
        validated.mission.attempt_id,
        acknowledgement_uuid,
        claim_id,
    );
    let claim = dispatch_claim_start_once(&http_client, &claim_req).await?;
    verify_claim_start_response(&claim, &claim_req)?;

    if claim.disposition != StartClaimDisposition::EmitOnce {
        return Err(BootstrapError::UncertainStartState {
            stage: BootstrapStage::Claiming.as_str().to_owned(),
            reason: String::from(
                "réponse already_consumed reçue sur /claim-start : tout second départ métier est interdit",
            ),
        });
    }

    // Dernier contrôle d'échéance après emit_once avant le seul départ métier.
    if clock_now_secs() >= report.expires_at {
        return Err(BootstrapError::UncertainStartState {
            stage: BootstrapStage::Claiming.as_str().to_owned(),
            reason: String::from(
                "échéance de mission dépassée après emit_once avant le départ métier ; réconciliation requise",
            ),
        });
    }

    state.stage = Some(BootstrapStage::Starting);
    save_bootstrap_state(&state_path, &state)?;

    let observe_timeout =
        if options.run_observe_timeout == crate::bootstrap::DEFAULT_RUN_OBSERVE_TIMEOUT {
            cfg.run_observe_timeout()
                .unwrap_or(options.run_observe_timeout)
        } else {
            options.run_observe_timeout
        };
    let (local_run_state, definition_hash, dag_actions_completed, dag_actions_total) =
        execute_single_pinned_run(
            &mut ipc,
            &validated,
            &pinned_workflow,
            run_uuid,
            admission_uuid,
            claim_id,
            report.revision,
            observe_timeout,
            inputs,
        )
        .await?;

    state.local_run_started = true;
    state.stage = Some(BootstrapStage::Finished);
    save_bootstrap_state(&state_path, &state)?;

    let claim_outcome = ClaimStartOutcome {
        schema_version: String::from(SCHEMA_CLAIM_START_OUTCOME_V1),
        status: String::from("started"),
        mission_id: validated.mission.mission_id,
        attempt_id: validated.mission.attempt_id,
        admission_id: admission_uuid,
        acknowledgement_id: acknowledgement_uuid,
        claim_id,
        disposition: claim.disposition,
        aifm_revision: report.revision,
        business_runs_started: 1,
        run_id: run_uuid,
        local_run_state,
        dag_actions_completed,
        dag_actions_total,
        definition_hash,
        pinned_workflow,
        daemon: daemon_identity,
        aifm_report: report,
    };

    Ok(ClaimStartInternal {
        claim_outcome,
        http_client,
        mission_kind,
        is_v2_manifest,
        effective_allow_external,
        effective_model_policy,
        effective_egress_profile,
        materialized_bundle: state.materialized_bundle,
        tenant_id: state.tenant_id,
        data_workspace_scope: effective_data_workspace_scope,
    })
}

const fn merge_model_policy(
    local: Option<WorkerModelPolicy>,
    remote: Option<WorkerModelPolicy>,
) -> Option<WorkerModelPolicy> {
    match (local, remote) {
        (Some(WorkerModelPolicy::Forbidden), _) | (_, Some(WorkerModelPolicy::Forbidden)) => {
            Some(WorkerModelPolicy::Forbidden)
        }
        (Some(WorkerModelPolicy::LocalOnly), _) | (_, Some(WorkerModelPolicy::LocalOnly)) => {
            Some(WorkerModelPolicy::LocalOnly)
        }
        (Some(p), None) | (None, Some(p)) => Some(p),
        (Some(_), Some(r)) => Some(r),
        (None, None) => None,
    }
}

/// Exécute le parcours complet Tranche 2 (`claim-start` -> `CreateRun`/`StartRun` épinglés ->
/// `review-context` -> callback de revue unique -> `review-report` + réconciliation `/read`).
///
/// # Errors
/// Retourne [`BootstrapError`] en cas d'erreur de prévol, d'état incertain, de divergence de
/// contexte/commit/digest ou de rejet/conflit AIFM.
pub async fn run_worker_pipeline(
    cfg: &AifmBootstrapConfig,
    review_fn: impl FnOnce(&WorkerReviewContext) -> Result<ReviewReportInput, BootstrapError>,
    clock_now_secs: impl Fn() -> i64,
) -> Result<WorkerRunOutcome, BootstrapError> {
    run_worker_pipeline_with_options(cfg, ReviewRunOptions::default(), review_fn, clock_now_secs)
        .await
}

/// Variante paramétrée de [`run_worker_pipeline`].
///
/// # Errors
/// Retourne [`BootstrapError`] sans jamais relancer ni `claim-start` ni `review_fn` en cas
/// d'interruption après engagement.
pub async fn run_worker_pipeline_with_options(
    cfg: &AifmBootstrapConfig,
    options: ReviewRunOptions,
    review_fn: impl FnOnce(&WorkerReviewContext) -> Result<ReviewReportInput, BootstrapError>,
    clock_now_secs: impl Fn() -> i64,
) -> Result<WorkerRunOutcome, BootstrapError> {
    let state_path = require_state_file_path(cfg)?;
    let review_journal_path =
        resolve_review_journal_path(&state_path, options.review_journal_path.as_deref())?;

    {
        let _review_precheck_lock = acquire_lock_blocking(&review_journal_path).await?;
        if crate::journal::read_verified_private_state_file(&review_journal_path)?.is_some() {
            return Err(BootstrapError::UncertainStartState {
                stage: ReviewStage::Reviewing.as_str().to_owned(),
                reason: String::from(
                    "un journal de revue existe déjà ; utiliser la réconciliation sans répéter la revue",
                ),
            });
        }
    }

    // A03-002 : si le bootstrap/claim-start est déjà `finished` avec `local_run_started` mais
    // qu'aucun journal de revue n'a encore été créé (ex. coupure `/review-context` ou après
    // `worker claim-start`), reprendre directement sur `/review-context` sans relancer de run.
    let resume_from_finished = {
        let _state_lock = acquire_lock_blocking(&state_path).await?;
        matches!(
            load_bootstrap_state(&state_path, cfg.mission_id, cfg.attempt_id)?,
            Some(prev)
                if prev.effective_stage() == BootstrapStage::Finished && prev.local_run_started
        )
    };
    if resume_from_finished {
        return run_worker_review_after_claim_with_options(cfg, options, review_fn, clock_now_secs)
            .await;
    }

    let claim_outcome =
        run_worker_claim_start_with_options(cfg, options.bootstrap, &clock_now_secs).await?;

    let mut outcome =
        run_worker_review_after_claim_with_options(cfg, options, review_fn, clock_now_secs).await?;
    outcome.claim_start = Some(claim_outcome);
    outcome.status = String::from("completed");
    Ok(outcome)
}

/// Exécute la phase de revue (`review-context` -> callback unique -> `review-report` + `/read`)
/// après un [`run_worker_claim_start`] déjà terminé (`stage == finished`).
///
/// # Errors
/// Retourne [`BootstrapError::UncertainStartState`] si `claim-start` n'est pas terminé ou si un
/// journal de revue existe déjà.
pub async fn run_worker_review_after_claim_with_options(
    cfg: &AifmBootstrapConfig,
    options: ReviewRunOptions,
    review_fn: impl FnOnce(&WorkerReviewContext) -> Result<ReviewReportInput, BootstrapError>,
    clock_now_secs: impl Fn() -> i64,
) -> Result<WorkerRunOutcome, BootstrapError> {
    let unified = WorkerBootstrapConfig::V1(cfg.clone());
    run_worker_review_after_claim_v2_with_options(&unified, options, review_fn, clock_now_secs)
        .await
}

async fn run_worker_review_after_claim_v2_with_options(
    cfg: &WorkerBootstrapConfig,
    options: ReviewRunOptions,
    review_fn: impl FnOnce(&WorkerReviewContext) -> Result<ReviewReportInput, BootstrapError>,
    clock_now_secs: impl Fn() -> i64,
) -> Result<WorkerRunOutcome, BootstrapError> {
    let (http_client, review_journal_path, expected) =
        prepare_review_session(cfg, &options, true, &clock_now_secs).await?;

    let _review_lock = acquire_lock_blocking(&review_journal_path).await?;
    if crate::journal::read_verified_private_state_file(&review_journal_path)?.is_some() {
        return Err(BootstrapError::UncertainStartState {
            stage: ReviewStage::Reviewing.as_str().to_owned(),
            reason: String::from(
                "un journal de revue existe déjà ; utiliser la réconciliation sans répéter la revue",
            ),
        });
    }

    let ctx_req = WorkerReviewContextRequest::new(expected.mission_id, expected.attempt_id);
    let context = fetch_review_context_with_retry(
        &http_client,
        &ctx_req,
        expected.expires_at,
        &options.bootstrap,
        &clock_now_secs,
    )
    .await?;
    verify_review_context_against_expected(&context, &expected)?;

    let mut review_state = PersistedReviewState {
        schema_version: String::from(SCHEMA_REVIEW_JOURNAL_V1),
        binding_key: expected.binding_key.clone(),
        stage: ReviewStage::Reviewing,
        context: context.clone(),
        request: None,
        receipt: None,
    };
    save_review_state(&review_journal_path, &review_state)?;

    if clock_now_secs() >= context.expires_at {
        return Err(BootstrapError::AifmRejected {
            status: 403,
            code: String::from("REVIEW_CONTEXT_EXPIRED"),
            retryable: false,
            retry_after_secs: None,
        });
    }

    let input = review_fn(&context).map_err(|err| BootstrapError::UncertainStartState {
        stage: ReviewStage::Reviewing.as_str().to_owned(),
        reason: format!("exécution locale de revue interrompue ({err}) ; ne jamais répéter"),
    })?;
    validate_review_input_against_context(&input, &context)?;

    let request = WorkerReviewReportRequest::new(
        expected.mission_id,
        expected.attempt_id,
        expected.acknowledgement_id,
        expected.claim_id,
        expected.report_id,
        context.ticket_ref.clone(),
        context.source_commit.clone(),
        input.report_markdown,
    )?;
    review_state.stage = ReviewStage::Ready;
    review_state.request = Some(request);
    save_review_state(&review_journal_path, &review_state)?;

    let (receipt, recovered_via_read) = submit_review_under_lock(
        &http_client,
        &review_journal_path,
        &mut review_state,
        &expected,
        &options.bootstrap,
        &clock_now_secs,
    )
    .await?;

    Ok(WorkerRunOutcome {
        schema_version: String::from(SCHEMA_WORKER_RUN_OUTCOME_V1),
        status: String::from("completed"),
        claim_start: None,
        review_receipt: receipt,
        recovered_via_read,
    })
}

/// Réconcilie un journal de revue existant via `/review-report/read` et/ou `/review-report` sans
/// jamais relancer `claim-start`, `CreateRun` ou le callback métier de revue (`review_worker.py`).
///
/// # Errors
/// Retourne [`BootstrapError::UncertainStartState`] si le journal est resté bloqué en `reviewing`,
/// si le reçu diverge, ou si la réconciliation reste impossible.
pub async fn resume_worker_review_with_options(
    cfg: &AifmBootstrapConfig,
    options: ReviewRunOptions,
    clock_now_secs: impl Fn() -> i64,
) -> Result<WorkerRunOutcome, BootstrapError> {
    let unified = WorkerBootstrapConfig::V1(cfg.clone());
    resume_worker_review_v2_with_options(&unified, options, clock_now_secs).await
}

/// Variante unifiée (`v1` ou `v2`) de [`resume_worker_review_with_options`] (`CDX-UNL-029`).
///
/// Réconcilie un journal de revue interrompu (y compris pour les configurations `v2`
/// `commit_review`) via `/review-report/read` et/ou `/review-report` sans jamais relancer
/// `claim-start`, `CreateRun` ou le callback métier de revue.
///
/// # Errors
/// Retourne [`BootstrapError::UncertainStartState`] si le journal est resté bloqué en `reviewing`,
/// si le reçu diverge, ou si la réconciliation reste impossible.
pub async fn resume_worker_review_v2_with_options(
    cfg: &WorkerBootstrapConfig,
    options: ReviewRunOptions,
    clock_now_secs: impl Fn() -> i64,
) -> Result<WorkerRunOutcome, BootstrapError> {
    let (http_client, review_journal_path, expected) =
        prepare_review_session(cfg, &options, false, &clock_now_secs).await?;

    let _review_lock = acquire_lock_blocking(&review_journal_path).await?;
    let mut review_state = load_review_state(&review_journal_path, &expected.binding_key)?
        .ok_or_else(|| BootstrapError::StatePersistence {
            path: review_journal_path.display().to_string(),
            reason: String::from("journal de revue inexistant"),
        })?;
    verify_review_context_against_expected(&review_state.context, &expected)?;

    let (receipt, recovered_via_read) = match review_state.stage {
        ReviewStage::Reviewing => {
            return Err(BootstrapError::UncertainStartState {
                stage: ReviewStage::Reviewing.as_str().to_owned(),
                reason: String::from(
                    "journal de revue interrompu pendant l'exécution locale (reviewing) ; réconciliation externe requise sans répéter la revue",
                ),
            });
        }
        ReviewStage::Ready => {
            verify_saved_review_request(&review_state, &expected)?;
            submit_review_under_lock(
                &http_client,
                &review_journal_path,
                &mut review_state,
                &expected,
                &options.bootstrap,
                &clock_now_secs,
            )
            .await?
        }
        ReviewStage::Submitting => {
            reconcile_submitting_review(
                &http_client,
                &review_journal_path,
                &mut review_state,
                &expected,
                &options.bootstrap,
                &clock_now_secs,
            )
            .await?
        }
        ReviewStage::Finished => {
            let saved_req = verify_saved_review_request(&review_state, &expected)?;
            let read_req = expected.read_request();
            let receipt = read_review_report_with_retry(
                &http_client,
                &read_req,
                expected.expires_at,
                &options.bootstrap,
                &clock_now_secs,
            )
            .await?;
            verify_review_receipt(&receipt, &review_state.context, &saved_req, &expected)?;
            (receipt, true)
        }
    };

    Ok(WorkerRunOutcome {
        schema_version: String::from(SCHEMA_WORKER_RUN_OUTCOME_V1),
        status: String::from("review_reconciled"),
        claim_start: None,
        review_receipt: receipt,
        recovered_via_read,
    })
}

async fn prepare_review_session(
    cfg: &WorkerBootstrapConfig,
    options: &ReviewRunOptions,
    require_finished_run: bool,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<(AifmHttpClient, PathBuf, ExpectedReviewBinding), BootstrapError> {
    let state_path = require_state_file_path_v2(cfg)?;
    let review_journal_path =
        resolve_review_journal_path(&state_path, options.review_journal_path.as_deref())?;
    let (validated, material) = cfg.validate_and_load()?;
    let http_client = AifmHttpClient::new(&validated.trust, &material)?;
    drop(material);

    let now_check = clock_now_secs();
    if now_check <= 0 {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("horloge locale invalide ({now_check} <= 0)"),
        });
    }

    let saved_bootstrap = {
        let _state_lock = acquire_lock_blocking(&state_path).await?;
        load_bootstrap_state(
            &state_path,
            validated.mission.mission_id,
            validated.mission.attempt_id,
        )?
        .ok_or_else(|| BootstrapError::StatePersistence {
            path: state_path.display().to_string(),
            reason: String::from("état bootstrap/claim-start absent pour la revue"),
        })?
    };

    if require_finished_run
        && (saved_bootstrap.effective_stage() != BootstrapStage::Finished
            || !saved_bootstrap.local_run_started)
    {
        return Err(BootstrapError::UncertainStartState {
            stage: saved_bootstrap.effective_stage().as_str().to_owned(),
            reason: String::from(
                "claim-start et le démarrage local doivent être terminés avant d'ouvrir la revue",
            ),
        });
    }

    let report =
        saved_bootstrap
            .report
            .as_ref()
            .ok_or_else(|| BootstrapError::StatePersistence {
                path: state_path.display().to_string(),
                reason: String::from("rapport acquitté absent de l'état bootstrap"),
            })?;
    let claim_id_str =
        saved_bootstrap
            .claim_id
            .as_deref()
            .ok_or_else(|| BootstrapError::StatePersistence {
                path: state_path.display().to_string(),
                reason: String::from("claim_id absent de l'état : aucun claim-start engagé"),
            })?;
    let claim_id =
        parse_canonical_uuid(claim_id_str).map_err(|reason| BootstrapError::StatePersistence {
            path: state_path.display().to_string(),
            reason: format!("claim_id persisté invalide : {reason}"),
        })?;
    let expected = ExpectedReviewBinding::from_bootstrap_state(
        &validated,
        &saved_bootstrap,
        report,
        claim_id,
        options.expected_dispatch_operation_id,
    )?;

    Ok((http_client, review_journal_path, expected))
}

async fn reconcile_submitting_review(
    http_client: &AifmHttpClient,
    review_journal_path: &Path,
    review_state: &mut PersistedReviewState,
    expected: &ExpectedReviewBinding,
    options: &BootstrapOptions,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<(WorkerReviewReportReceipt, bool), BootstrapError> {
    let saved_req = verify_saved_review_request(review_state, expected)?;
    let read_req = expected.read_request();
    match read_review_report_with_retry(
        http_client,
        &read_req,
        expected.expires_at,
        options,
        clock_now_secs,
    )
    .await
    {
        Ok(receipt) => {
            verify_review_receipt(&receipt, &review_state.context, &saved_req, expected)?;
            review_state.stage = ReviewStage::Finished;
            review_state.receipt = Some(receipt.clone());
            save_review_state(review_journal_path, review_state)?;
            Ok((receipt, true))
        }
        Err(BootstrapError::AifmConflict { code, .. })
            if code == ERR_REVIEW_REPORT_NOT_RECORDED =>
        {
            submit_review_under_lock(
                http_client,
                review_journal_path,
                review_state,
                expected,
                options,
                clock_now_secs,
            )
            .await
        }
        Err(err @ (BootstrapError::AifmConflict { .. } | BootstrapError::AifmRejected { .. })) => {
            Err(err)
        }
        Err(err) => Err(BootstrapError::UncertainStartState {
            stage: ReviewStage::Submitting.as_str().to_owned(),
            reason: format!("relecture /review-report/read impossible : {err}"),
        }),
    }
}

fn require_state_file_path(cfg: &AifmBootstrapConfig) -> Result<PathBuf, BootstrapError> {
    let Some(ref state_path) = cfg.state_file_path else {
        return Err(BootstrapError::ConfigValidation {
            reason: String::from(
                "state_file_path est obligatoire pour claim-start et le démarrage at-most-once",
            ),
        });
    };
    assert_not_under_claude(state_path)?;
    Ok(state_path.clone())
}

fn require_state_file_path_v2(cfg: &WorkerBootstrapConfig) -> Result<PathBuf, BootstrapError> {
    let Some(state_path) = cfg.state_file_path() else {
        return Err(BootstrapError::ConfigValidation {
            reason: String::from(
                "state_file_path est obligatoire pour claim-start et le démarrage at-most-once",
            ),
        });
    };
    assert_not_under_claude(state_path)?;
    Ok(state_path.to_path_buf())
}

fn resolve_companion_journal_path(
    state_path: &Path,
    explicit: Option<&Path>,
    default_fn: fn(&Path) -> Result<PathBuf, BootstrapError>,
    label: &str,
) -> Result<PathBuf, BootstrapError> {
    match explicit {
        Some(path) => {
            assert_not_under_claude(path)?;
            if path == state_path {
                return Err(BootstrapError::ConfigValidation {
                    reason: format!("{label} doit être distinct de state_file_path"),
                });
            }
            Ok(path.to_path_buf())
        }
        None => default_fn(state_path),
    }
}

fn resolve_review_journal_path(
    state_path: &Path,
    explicit: Option<&Path>,
) -> Result<PathBuf, BootstrapError> {
    resolve_companion_journal_path(
        state_path,
        explicit,
        default_review_journal_path,
        "review_journal_path",
    )
}

async fn dispatch_claim_start_once(
    client: &AifmHttpClient,
    req: &WorkerStartClaimRequest,
) -> Result<WorkerStartClaim, BootstrapError> {
    match client.claim_start_attempt(req).await {
        Ok(EndpointOutcome::Ok(claim)) => Ok(claim),
        Ok(EndpointOutcome::Unavailable {
            status,
            code,
            retry_after_secs: _,
        }) => Err(BootstrapError::UncertainStartState {
            stage: BootstrapStage::Claiming.as_str().to_owned(),
            reason: format!(
                "réponse HTTP {status} ({code}) après engagement /claim-start ; aucun rejeu automatique"
            ),
        }),
        Err(err @ (BootstrapError::AifmConflict { .. } | BootstrapError::AifmRejected { .. })) => {
            Err(err)
        }
        Err(err) => Err(BootstrapError::UncertainStartState {
            stage: BootstrapStage::Claiming.as_str().to_owned(),
            reason: format!(
                "issue /claim-start inconnue ({err}) ; réconciliation requise sans redémarrer"
            ),
        }),
    }
}

fn verify_claim_start_response(
    claim: &WorkerStartClaim,
    req: &WorkerStartClaimRequest,
) -> Result<(), BootstrapError> {
    if claim.mission_id != req.mission_id
        || claim.attempt_id != req.attempt_id
        || claim.acknowledgement_id != req.acknowledgement_id
        || claim.claim_id != req.claim_id
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("réponse /claim-start divergente des identifiants demandés"),
        });
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Paramètres d'épinglage et délai d'observation du run local"
)]
async fn execute_single_pinned_run(
    ipc: &mut UnleashClient,
    validated: &ValidatedAifmBootstrapConfig,
    pinned_workflow: &PinnedWorkflowBinding,
    run_uuid: Uuid,
    admission_uuid: Uuid,
    claim_id: Uuid,
    aifm_revision: i64,
    observe_timeout: Duration,
    inputs: Option<Map<String, Value>>,
) -> Result<(String, Sha256Digest, u64, u64), BootstrapError> {
    let scope_ref =
        assign_local_mission_scope(ipc, validated, pinned_workflow, admission_uuid, claim_id)
            .await?;
    create_and_start_pinned_run(
        ipc,
        validated,
        pinned_workflow,
        run_uuid,
        admission_uuid,
        claim_id,
        aifm_revision,
        scope_ref,
        inputs,
    )
    .await?;
    observe_and_verify_pinned_run(
        ipc,
        validated,
        pinned_workflow,
        run_uuid,
        claim_id,
        observe_timeout,
    )
    .await
}

async fn assign_local_mission_scope(
    ipc: &mut UnleashClient,
    validated: &ValidatedAifmBootstrapConfig,
    pinned_workflow: &PinnedWorkflowBinding,
    admission_uuid: Uuid,
    claim_id: Uuid,
) -> Result<Sha256Digest, BootstrapError> {
    let auth_gen = ipc.hello().authority_generation;
    let project_id = pinned_workflow.project_id;
    let m_bytes = validated.mission.mission_id.as_bytes();
    let a_bytes = validated.mission.attempt_id.as_bytes();
    let adm_bytes = admission_uuid.as_bytes();
    let claim_bytes = claim_id.as_bytes();

    let get_proj = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(derive_uuid(
            "req-get-project-before-run",
            &[m_bytes, a_bytes, claim_bytes],
        )),
        query_type: String::from("GetProject"),
        project_id: Some(project_id),
        payload: Map::new(),
    };
    let proj_resp = ipc.query(&get_proj).await?;
    let project_revision = proj_resp
        .result
        .get("revision")
        .and_then(Value::as_u64)
        .filter(|&r| r >= 1)
        .ok_or_else(|| BootstrapError::IntegrityViolation {
            reason: String::from("GetProject sans révision valide (>= 1) avant AssignMission"),
        })?;

    let assign_cmd = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(derive_uuid(
            "req-assign-mission",
            &[m_bytes, a_bytes, adm_bytes, claim_bytes],
        )),
        command_id: CommandId::from_uuid(derive_uuid(
            "cmd-assign-mission",
            &[m_bytes, a_bytes, adm_bytes, claim_bytes],
        )),
        authority_generation: auth_gen,
        actor_ref: None,
        project_id: Some(project_id),
        aggregate_id: validated.mission.mission_id,
        expected_revision: Revision::INITIAL,
        command_type: String::from("AssignMission"),
        payload: object_from_value(json!({
            "completion_policy": "mechanical",
            "scopes": {
                "implementation": {
                    "kind": "project",
                    "revision": project_revision,
                }
            }
        }))?,
    };
    let assign_rcpt = send_checked_command(ipc, &assign_cmd, "AssignMission").await?;
    let raw_scope_ref = assign_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("mission-scope:"))
        .ok_or_else(|| BootstrapError::IntegrityViolation {
            reason: String::from("result_ref mission-scope:<sha256> absent d'AssignMission"),
        })?;
    raw_scope_ref
        .parse()
        .map_err(|err| BootstrapError::IntegrityViolation {
            reason: format!("scope_ref AssignMission invalide : {err}"),
        })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Paramètres d'idempotence et d'épinglage distincts pour CreateRun et StartRun"
)]
async fn create_and_start_pinned_run(
    ipc: &mut UnleashClient,
    validated: &ValidatedAifmBootstrapConfig,
    pinned_workflow: &PinnedWorkflowBinding,
    run_uuid: Uuid,
    admission_uuid: Uuid,
    claim_id: Uuid,
    aifm_revision: i64,
    scope_ref: Sha256Digest,
    inputs: Option<Map<String, Value>>,
) -> Result<(), BootstrapError> {
    let auth_gen = ipc.hello().authority_generation;
    let project_id = pinned_workflow.project_id;
    let m_bytes = validated.mission.mission_id.as_bytes();
    let a_bytes = validated.mission.attempt_id.as_bytes();
    let adm_bytes = admission_uuid.as_bytes();
    let claim_bytes = claim_id.as_bytes();

    let create_payload = CreateRunPayload {
        mission_id: MissionId::from_uuid(validated.mission.mission_id),
        source: pinned_workflow.create_run_source(),
        purpose: CreateRunPurpose::Operational,
        predecessor_run_id: None,
        selection_reason: format!(
            "AIFM claim-start emit_once {}@{} (local v{})",
            pinned_workflow.workflow_id, aifm_revision, pinned_workflow.local_version
        ),
        scope_ref,
        inputs,
    };
    let create_payload_val =
        serde_json::to_value(create_payload).map_err(|err| BootstrapError::IntegrityViolation {
            reason: format!("sérialisation CreateRunPayload impossible : {err}"),
        })?;
    let create_cmd = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(derive_uuid(
            "req-create-run",
            &[m_bytes, a_bytes, adm_bytes, claim_bytes],
        )),
        command_id: CommandId::from_uuid(derive_uuid(
            "cmd-create-run",
            &[m_bytes, a_bytes, adm_bytes, claim_bytes],
        )),
        authority_generation: auth_gen,
        actor_ref: None,
        project_id: Some(project_id),
        aggregate_id: run_uuid,
        expected_revision: Revision::INITIAL,
        command_type: String::from("CreateRun"),
        payload: object_from_value(create_payload_val)?,
    };
    let created = send_checked_command(ipc, &create_cmd, "CreateRun").await?;

    let start_cmd = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(derive_uuid(
            "req-start-run",
            &[m_bytes, a_bytes, adm_bytes, claim_bytes],
        )),
        command_id: CommandId::from_uuid(derive_uuid(
            "cmd-start-run",
            &[m_bytes, a_bytes, adm_bytes, claim_bytes],
        )),
        authority_generation: auth_gen,
        actor_ref: None,
        project_id: Some(project_id),
        aggregate_id: run_uuid,
        expected_revision: created.new_revision,
        command_type: String::from("StartRun"),
        payload: Map::new(),
    };
    let _started = send_checked_command(ipc, &start_cmd, "StartRun").await?;
    Ok(())
}

fn extract_observed_dag_action_counts(run_result: &Value) -> (u64, u64) {
    let entries = run_result
        .get("replay_actions")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .or_else(|| run_result.get("steps").and_then(Value::as_array));
    let Some(items) = entries else {
        return (0, 0);
    };
    let total = u64::try_from(items.len()).unwrap_or(u64::MAX);
    let completed = items
        .iter()
        .filter(|item| {
            matches!(
                item.get("state").and_then(Value::as_str),
                Some("observed_success" | "succeeded" | "completed")
            )
        })
        .count();
    (u64::try_from(completed).unwrap_or(u64::MAX), total)
}

async fn observe_and_verify_pinned_run(
    ipc: &mut UnleashClient,
    validated: &ValidatedAifmBootstrapConfig,
    pinned_workflow: &PinnedWorkflowBinding,
    run_uuid: Uuid,
    claim_id: Uuid,
    observe_timeout: Duration,
) -> Result<(String, Sha256Digest, u64, u64), BootstrapError> {
    let project_id = pinned_workflow.project_id;
    let m_bytes = validated.mission.mission_id.as_bytes();
    let a_bytes = validated.mission.attempt_id.as_bytes();
    let claim_bytes = claim_id.as_bytes();
    let run_id = RunId::from_uuid(run_uuid);

    let deadline = Instant::now() + observe_timeout;
    let mut seq = 0u64;
    let observed = loop {
        seq = seq.saturating_add(1);
        let get_run = QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_uuid(derive_uuid(
                "req-get-run",
                &[m_bytes, a_bytes, claim_bytes, &seq.to_be_bytes()],
            )),
            query_type: String::from("GetRun"),
            project_id: Some(project_id),
            payload: object_from_value(json!({ "run_id": run_id }))?,
        };
        let resp = ipc.query(&get_run).await?;
        let state_str = resp
            .result
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if matches!(
            state_str,
            "completed"
                | "succeeded"
                | "failed"
                | "cancelled"
                | "aborted"
                | "timeout"
                | "timed_out"
        ) || Instant::now() >= deadline
        {
            break resp;
        }
        tokio::time::sleep(RUN_OBSERVE_POLL_INTERVAL).await;
    };

    let observed_hash_str = observed
        .result
        .get("definition_hash")
        .and_then(Value::as_str)
        .ok_or_else(|| BootstrapError::IntegrityViolation {
            reason: String::from("GetRun sans definition_hash"),
        })?;
    let observed_hash: Sha256Digest =
        observed_hash_str
            .parse()
            .map_err(|err| BootstrapError::IntegrityViolation {
                reason: format!("definition_hash GetRun invalide : {err}"),
            })?;
    if observed_hash != pinned_workflow.normalized_digest {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "definition_hash du run ({}) diverge du workflow épinglé ({})",
                observed_hash.as_prefixed_str(),
                pinned_workflow.normalized_digest.as_prefixed_str()
            ),
        });
    }
    let observed_wf_vid = observed
        .result
        .get("workflow_version_id")
        .and_then(Value::as_str)
        .ok_or_else(|| BootstrapError::IntegrityViolation {
            reason: String::from("GetRun sans workflow_version_id"),
        })?;
    if observed_wf_vid != pinned_workflow.workflow_version_id.hyphenated().to_string() {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("workflow_version_id du run diverge du workflow épinglé"),
        });
    }
    let local_run_state = observed
        .result
        .get("state")
        .and_then(Value::as_str)
        .ok_or_else(|| BootstrapError::IntegrityViolation {
            reason: String::from("GetRun sans champ state"),
        })?
        .to_owned();

    if !matches!(
        local_run_state.as_str(),
        "completed" | "succeeded" | "failed" | "cancelled" | "aborted"
    ) {
        return Err(BootstrapError::UncertainStartState {
            stage: String::from("timed_out"),
            reason: format!(
                "run local sans état terminal valide après observation (dernier état '{local_run_state}', run_id={run_uuid})"
            ),
        });
    }

    let (done, total) = extract_observed_dag_action_counts(&observed.result);
    Ok((local_run_state, observed_hash, done, total))
}

struct ExpectedReviewBinding {
    binding_key: String,
    mission_id: Uuid,
    attempt_id: Uuid,
    run_id: Uuid,
    generation: i64,
    tenant_id: Uuid,
    project_id: Uuid,
    installation_id: Uuid,
    workflow_id: String,
    revision: i64,
    workflow_digest: String,
    policy_digest: String,
    expires_at: i64,
    admission_id: Uuid,
    acknowledgement_id: Uuid,
    claim_id: Uuid,
    report_id: Uuid,
    expected_dispatch_operation_id: Option<Uuid>,
}

fn parse_state_uuid(raw: Option<&str>, field: &str) -> Result<Uuid, BootstrapError> {
    let text = raw.ok_or_else(|| BootstrapError::StatePersistence {
        path: String::from("state_file_path"),
        reason: format!("{field} absent de l'état persisté"),
    })?;
    parse_canonical_uuid(text).map_err(|reason| BootstrapError::StatePersistence {
        path: String::from("state_file_path"),
        reason: format!("{field} invalide : {reason}"),
    })
}

impl ExpectedReviewBinding {
    fn from_bootstrap_state(
        validated: &ValidatedAifmBootstrapConfig,
        state: &PersistedBootstrapState,
        report: &AppliedWorkflowReport,
        claim_id: Uuid,
        expected_dispatch_operation_id: Option<Uuid>,
    ) -> Result<Self, BootstrapError> {
        let run_id = parse_state_uuid(state.run_id.as_deref(), "run_id")?;
        let tenant_id = parse_state_uuid(state.tenant_id.as_deref(), "tenant_id")?;
        let project_id = parse_state_uuid(
            Some(report.publication_project_id.as_str()),
            "publication_project_id",
        )?;
        let admission_id = parse_state_uuid(Some(state.admission_id.as_str()), "admission_id")?;
        let acknowledgement_id = parse_state_uuid(
            Some(state.acknowledgement_id.as_str()),
            "acknowledgement_id",
        )?;
        let policy_digest = state.policy_digest.clone().unwrap_or_else(|| {
            validated
                .trust
                .expected_policy_digest
                .as_prefixed_str()
                .clone()
        });
        let report_id = derive_uuid(
            "review-report-id",
            &[
                validated.mission.mission_id.as_bytes(),
                validated.mission.attempt_id.as_bytes(),
                acknowledgement_id.as_bytes(),
                claim_id.as_bytes(),
            ],
        );

        let key_doc = json!({
            "mission_id": validated.mission.mission_id.hyphenated().to_string(),
            "attempt_id": validated.mission.attempt_id.hyphenated().to_string(),
            "run_id": run_id.hyphenated().to_string(),
            "generation": report.generation,
            "tenant_id": tenant_id.hyphenated().to_string(),
            "project_id": project_id.hyphenated().to_string(),
            "installation_id": validated.trust.expected_installation_id.hyphenated().to_string(),
            "workflow_id": report.workflow_id,
            "revision": report.revision,
            "workflow_digest": report.digest,
            "policy_digest": policy_digest,
            "expires_at": report.expires_at,
            "admission_id": admission_id.hyphenated().to_string(),
            "acknowledgement_id": acknowledgement_id.hyphenated().to_string(),
            "claim_id": claim_id.hyphenated().to_string(),
            "report_id": report_id.hyphenated().to_string(),
            "dispatch_operation_id": expected_dispatch_operation_id.map(|id| id.hyphenated().to_string()),
        });
        let binding_key = prefixed_sha256(&canonical_ascii_json_bytes(&key_doc)?);

        Ok(Self {
            binding_key,
            mission_id: validated.mission.mission_id,
            attempt_id: validated.mission.attempt_id,
            run_id,
            generation: report.generation,
            tenant_id,
            project_id,
            installation_id: validated.trust.expected_installation_id,
            workflow_id: report.workflow_id.clone(),
            revision: report.revision,
            workflow_digest: report.digest.clone(),
            policy_digest,
            expires_at: report.expires_at,
            admission_id,
            acknowledgement_id,
            claim_id,
            report_id,
            expected_dispatch_operation_id,
        })
    }

    fn read_request(&self) -> WorkerReviewReportReadRequest {
        WorkerReviewReportReadRequest::new(
            self.mission_id,
            self.attempt_id,
            self.acknowledgement_id,
            self.claim_id,
            self.report_id,
        )
    }
}

fn verify_review_context_against_expected(
    ctx: &WorkerReviewContext,
    expected: &ExpectedReviewBinding,
) -> Result<(), BootstrapError> {
    ctx.validate()?;
    if ctx.mission_id != expected.mission_id.hyphenated().to_string()
        || ctx.attempt_id != expected.attempt_id.hyphenated().to_string()
        || ctx.run_id != expected.run_id.hyphenated().to_string()
        || ctx.generation != expected.generation
        || ctx.tenant_id != expected.tenant_id.hyphenated().to_string()
        || ctx.project_id != expected.project_id.hyphenated().to_string()
        || ctx.installation_id != expected.installation_id.hyphenated().to_string()
        || ctx.workflow_id != expected.workflow_id
        || ctx.revision != expected.revision
        || ctx.workflow_digest != expected.workflow_digest
        || ctx.policy_digest != expected.policy_digest
        || ctx.expires_at != expected.expires_at
        || ctx.admission_id != expected.admission_id.hyphenated().to_string()
        || ctx.acknowledgement_id != expected.acknowledgement_id.hyphenated().to_string()
        || ctx.claim_id != expected.claim_id.hyphenated().to_string()
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "review-context diverge des faits vérifiés d'installation, bootstrap ou claim-start",
            ),
        });
    }
    if let Some(expected_op) = expected.expected_dispatch_operation_id
        && ctx.dispatch_operation_id != expected_op.hyphenated().to_string()
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("review-context.dispatch_operation_id divergent"),
        });
    }
    Ok(())
}

fn validate_review_input_against_context(
    input: &ReviewReportInput,
    ctx: &WorkerReviewContext,
) -> Result<(), BootstrapError> {
    validate_git_revision_40(&input.source_commit).map_err(|reason| {
        BootstrapError::IntegrityViolation {
            reason: format!("source_commit examiné invalide : {reason}"),
        }
    })?;
    if input.source_commit != ctx.source_commit {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "commit examiné '{}' diverge de review-context.source_commit '{}'",
                input.source_commit, ctx.source_commit
            ),
        });
    }
    validate_report_markdown(&input.report_markdown)?;
    Ok(())
}

fn verify_saved_review_request(
    state: &PersistedReviewState,
    expected: &ExpectedReviewBinding,
) -> Result<WorkerReviewReportRequest, BootstrapError> {
    let req = state
        .request
        .as_ref()
        .ok_or_else(|| BootstrapError::StatePersistence {
            path: String::from("review_journal"),
            reason: String::from("requête de rapport absente du journal de revue"),
        })?;
    req.validate()?;
    let rebuilt = WorkerReviewReportRequest::new(
        expected.mission_id,
        expected.attempt_id,
        expected.acknowledgement_id,
        expected.claim_id,
        expected.report_id,
        state.context.ticket_ref.clone(),
        state.context.source_commit.clone(),
        req.report_markdown.clone(),
    )?;
    if req != &rebuilt {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("requête de revue persistée diverge du contexte lié"),
        });
    }
    Ok(rebuilt)
}

fn verify_review_receipt(
    receipt: &WorkerReviewReportReceipt,
    context: &WorkerReviewContext,
    request: &WorkerReviewReportRequest,
    expected: &ExpectedReviewBinding,
) -> Result<(), BootstrapError> {
    if receipt.schema_version != SCHEMA_REVIEW_REPORT_V1
        || receipt.status != STATUS_WORKER_REVIEW_RECORDED
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("schema_version ou statut du reçu review-report invalide"),
        });
    }
    if &receipt.context != context
        || receipt.acknowledgement_id != expected.acknowledgement_id.hyphenated().to_string()
        || receipt.claim_id != expected.claim_id.hyphenated().to_string()
        || receipt.report_id != expected.report_id.hyphenated().to_string()
        || receipt.step_id != expected.mission_id.hyphenated().to_string()
        || receipt.report_markdown != request.report_markdown
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("reçu /review-report divergent du contexte ou du rapport émis"),
        });
    }
    Ok(())
}

async fn fetch_review_context_with_retry(
    client: &AifmHttpClient,
    req: &WorkerReviewContextRequest,
    expires_at: i64,
    options: &BootstrapOptions,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<WorkerReviewContext, BootstrapError> {
    let mut attempt: u32 = 0;
    loop {
        attempt = attempt.saturating_add(1);
        match client.fetch_review_context_attempt(req).await? {
            EndpointOutcome::Ok(ctx) => return Ok(ctx),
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
                        operation: "/review-context",
                    },
                    Some(expires_at),
                    options,
                    clock_now_secs,
                )
                .await?;
            }
        }
    }
}

async fn read_review_report_with_retry(
    client: &AifmHttpClient,
    req: &WorkerReviewReportReadRequest,
    expires_at: i64,
    options: &BootstrapOptions,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<WorkerReviewReportReceipt, BootstrapError> {
    let mut attempt: u32 = 0;
    loop {
        attempt = attempt.saturating_add(1);
        match client.read_review_report_attempt(req).await? {
            EndpointOutcome::Ok(receipt) => return Ok(receipt),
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
                        operation: "/review-report/read",
                    },
                    Some(expires_at),
                    options,
                    clock_now_secs,
                )
                .await?;
            }
        }
    }
}

async fn submit_review_under_lock(
    client: &AifmHttpClient,
    review_journal_path: &Path,
    review_state: &mut PersistedReviewState,
    expected: &ExpectedReviewBinding,
    options: &BootstrapOptions,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<(WorkerReviewReportReceipt, bool), BootstrapError> {
    let request = verify_saved_review_request(review_state, expected)?;
    review_state.stage = ReviewStage::Submitting;
    save_review_state(review_journal_path, review_state)?;

    match client.submit_review_report_attempt(&request).await {
        Ok(EndpointOutcome::Ok(receipt)) => {
            if verify_review_receipt(&receipt, &review_state.context, &request, expected).is_ok() {
                review_state.stage = ReviewStage::Finished;
                review_state.receipt = Some(receipt.clone());
                save_review_state(review_journal_path, review_state)?;
                return Ok((receipt, false));
            }
        }
        Err(BootstrapError::AifmConflict {
            status,
            code,
            reason,
        }) if code == ERR_REVIEW_REPORT_CONFLICT => {
            return Err(BootstrapError::AifmConflict {
                status,
                code,
                reason,
            });
        }
        Ok(EndpointOutcome::Unavailable { .. }) | Err(_) => {}
    }

    // Perte de réponse, indisponibilité ou divergence : réconcilier par /review-report/read sans réévaluer la revue.
    let read_req = expected.read_request();
    match read_review_report_with_retry(
        client,
        &read_req,
        expected.expires_at,
        options,
        clock_now_secs,
    )
    .await
    {
        Ok(receipt) => {
            verify_review_receipt(&receipt, &review_state.context, &request, expected)?;
            review_state.stage = ReviewStage::Finished;
            review_state.receipt = Some(receipt.clone());
            save_review_state(review_journal_path, review_state)?;
            Ok((receipt, true))
        }
        Err(BootstrapError::AifmConflict {
            status,
            code,
            reason,
        }) if code == ERR_REVIEW_REPORT_CONFLICT => Err(BootstrapError::AifmConflict {
            status,
            code,
            reason,
        }),
        Err(err) => Err(BootstrapError::UncertainStartState {
            stage: ReviewStage::Submitting.as_str().to_owned(),
            reason: format!(
                "issue /review-report incertaine et réconciliation /review-report/read échouée ({err}) ; reprendre sans répéter la revue"
            ),
        }),
    }
}

/// Formate un résumé humain concis pour `claim-start` (zéro secret affiché).
#[must_use]
pub fn format_claim_start_human_summary(outcome: &ClaimStartOutcome) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "AIFM claim-start ok: mission={} attempt={} claim_id={} run_id={} local_state={} workflow={}@v{} (aifm rev {})",
        outcome.mission_id,
        outcome.attempt_id,
        outcome.claim_id,
        outcome.run_id,
        outcome.local_run_state,
        outcome.pinned_workflow.workflow_id,
        outcome.pinned_workflow.local_version,
        outcome.aifm_revision,
    );
    out
}

/// Formate un résumé humain concis pour `worker run` / `--resume-review` (zéro secret affiché).
#[must_use]
pub fn format_worker_run_human_summary(outcome: &WorkerRunOutcome) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "AIFM worker run {}: mission={} claim_id={} report_id={} recovered_via_read={}",
        outcome.status,
        outcome.review_receipt.context.mission_id,
        outcome.review_receipt.claim_id,
        outcome.review_receipt.report_id,
        outcome.recovered_via_read,
    );
    out
}

/// Spécification locale d'un artefact structuré à déposer vers `C07` (`POST /artifacts`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactInputSpec {
    /// Identifiant de l'étape productrice (`^[a-z0-9][a-z0-9._-]{0,63}$`).
    pub step_id: String,
    /// Nature fermée de l'artefact (`report`, `patch`, `log_summary`, `dataset_extract`, `web_capture`).
    pub artifact_kind: ArtifactKind,
    /// Nom de fichier sûr (`^(?!.*\.\.)[A-Za-z0-9._ -]{1,128}$`).
    pub filename: String,
    /// Type MIME fermé (`text/plain`, `text/markdown`, `application/json`, `application/pdf`, `text/x-diff`).
    pub mime_type: String,
    /// Octets bruts utiles (`1..=4 MiB` inline).
    pub payload: Vec<u8>,
    /// Provenance optionnelle auditée.
    pub provenance: Option<ArtifactProvenance>,
}

/// Demande d'action sensible suspendant proprement Pod 1 sur `require_approval` (`GuardPort v1.1`).
///
/// Conserve explicitement les trois identifiants corrélés (`approval_request_id`, `action_id`,
/// `previous_evaluation_id`) sans jamais présumer leur égalité.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingApprovalSpec {
    /// Identifiant `approval_request_id` (`appr_v1_<32hex>` ou UUID non-nil == `action_id`).
    pub approval_request_id: String,
    /// UUID de l'action C15 en attente d'approbation.
    pub action_id: Uuid,
    /// Identifiant `evaluation_id` Phase 1 retourné par `ai-guard` (strictement distinct de `action_id` et `approval_request_id`).
    pub previous_evaluation_id: String,
    /// Digest canonique `sha256:<64hex>` de l'action.
    pub action_canonical_digest: String,
    /// Digest d'approbation canonique optionnel renvoyé par `ai-guard` Phase 1.
    pub guard_approval_digest: Option<String>,
    /// Horodatage Unix d'expiration en secondes émis par `ai-guard` Phase 1.
    pub approval_expires_at: Option<i64>,
    /// Identifiant fermé du connecteur `C15` cible (`^[a-z0-9][a-z0-9._-]{0,63}$`).
    pub connector_id: Option<String>,
    /// Identifiant d'étape suspendue (`^[a-z0-9][a-z0-9._-]{0,63}$`).
    pub step_id: String,
    /// Verbe d'action expurgé (ex. `erp.order_calibration`).
    pub action_verb: String,
    /// Périmètre cible normalisé sans secret.
    pub target_scope: String,
    /// Paramètres expurgés destinés au Tool Proxy `C15` (aucun jeton OAuth/secret).
    pub action_payload: Value,
    /// Curseur optionnel de reprise locale.
    pub local_state_cursor: Option<Value>,
}

/// Sortie nominale d'une étape métier `worker-missions.v2` (`workflow_run`, `automation_replay`,
/// `code_diagnostic_j05`, `web_research`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkerStepOutput {
    /// Artefacts structurés à déposer dans `C07` (avec rejeu idempotent sur `POST /artifacts`).
    pub artifacts: Vec<ArtifactInputSpec>,
    /// Compteur d'appels LLM réalisés pendant l'étape.
    pub llm_calls: u64,
    /// Compteur d'appels outils réalisés pendant l'étape.
    pub tool_calls: u64,
    /// Nombre d'étapes DAG achevées.
    pub steps_completed: u64,
    /// Nombre total d'étapes DAG du run.
    pub steps_total: u64,
    /// Nombre d'opérations callback worker achevées, distinct du comptage DAG (`HYP-UNL-050`).
    pub callback_operations_completed: u64,
}

/// Décision retournée par le gestionnaire métier `worker-missions.v2`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerStepDecision {
    /// Exécution achevée : déposer les artefacts et clôturer sur `/events`.
    Complete(WorkerStepOutput),
    /// Action sensible soumise à approbation humaine : sauvegarder `/checkpoint` et quitter proprement Pod 1.
    RequireApproval(Box<PendingApprovalSpec>),
    /// Clôture historique `commit_review` (`abc@7`) soumise sur `/review-report`.
    CommitReview(ReviewReportInput),
}

/// Options réglables pour [`run_worker_v2_with_options`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkerV2RunOptions {
    /// Options partagées bootstrap/revue (`ipc_timeout`, `503` retries, `review_journal_path`).
    pub review: ReviewRunOptions,
    /// Chemin optionnel du journal privé `0600` de checkpoint (défaut : `<state_file_path>.checkpoint.json`).
    pub checkpoint_journal_path: Option<PathBuf>,
    /// Indique dès le départ si la tâche exige le relais LLM cloud `aifm_c14_relay`
    /// (refusée avant tout appel réseau si `allow_external=false`).
    pub requires_external_llm: bool,
}

/// Contexte d'exécution passé à l'étape métier `worker-missions.v2`.
#[derive(Clone)]
pub struct WorkerV2StepContext {
    /// Nature effective de la mission (`workflow_run`, `automation_replay`, `code_diagnostic_j05`, `web_research`, `commit_review`).
    pub mission_kind: MissionKind,
    /// État terminal observé du run local sur `unleashd` (`"completed"`, `"succeeded"`, etc.).
    pub local_run_state: String,
    /// Nombre d'actions/étapes DAG réellement achevées observées via `GetRun` (`HYP-UNL-050`).
    pub dag_actions_completed: u64,
    /// Nombre total d'actions/étapes DAG observées via `GetRun` (`HYP-UNL-050`).
    pub dag_actions_total: u64,
    /// Preuve vérifiée du démarrage atomique unique (`emit_once`).
    pub claim_start: ClaimStartOutcome,
    /// Client HTTPS mTLS borné (refuse `/llm-relay` avant réseau si `allow_external=false`).
    pub client: AifmHttpClient,
    /// Autorisation effective de relais LLM externe.
    pub allow_external: bool,
    /// Politique modèle effective fusionnée (configuration locale + manifeste).
    pub model_policy: Option<WorkerModelPolicy>,
    /// Profil egress effectif, le cas échéant.
    pub egress_profile: Option<String>,
    /// Contexte figé de revue lorsque `mission_kind == MissionKind::CommitReview`.
    pub review_context: Option<WorkerReviewContext>,
    /// Bundle webhook `aifm.workflow-execution.v1` matérialisé (pages PNG assainies + entrées), si présent.
    pub materialized_bundle: Option<Box<MaterializedWorkflowBundleV1>>,
    /// Périmètre immuable Workspace métier/données verrouillé pour ce worker (`ovpt.workspaces.v1`, Mandat 55).
    pub data_workspace_scope: Option<DataWorkspaceScope>,
    next_event_seq: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl std::fmt::Debug for WorkerV2StepContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerV2StepContext")
            .field("mission_kind", &self.mission_kind)
            .field("mission_id", &self.claim_start.mission_id)
            .field("attempt_id", &self.claim_start.attempt_id)
            .field("allow_external", &self.allow_external)
            .field("model_policy", &self.model_policy)
            .field("egress_profile", &self.egress_profile)
            .field("data_workspace_scope", &self.data_workspace_scope)
            .field("has_review_context", &self.review_context.is_some())
            .finish_non_exhaustive()
    }
}

impl WorkerV2StepContext {
    /// Publie un jalon d'exécution borné (`<= 16 KiB`, zéro secret) sur `/events` avec numéro
    /// de séquence strictement monotone et `Idempotency-Key` en en-tête HTTP.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] si la requête viole le contrat `OpenAPI` v2 ou si `/events` échoue.
    pub async fn publish_milestone(
        &self,
        event_kind: WorkerEventKind,
        step_id: &str,
        status: &str,
        progress_percent: u8,
        approval_request_id: Option<String>,
        counters: Option<BTreeMap<String, u64>>,
    ) -> Result<WorkerEventReceipt, BootstrapError> {
        let prev_seq = self
            .next_event_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let seq = checked_next_event_sequence(prev_seq)?;
        let req = WorkerEventRequest::new(
            self.claim_start.mission_id,
            self.claim_start.attempt_id,
            seq,
            event_kind,
            step_id.to_owned(),
            status.to_owned(),
            progress_percent,
            approval_request_id,
            counters,
        )?;
        let idem_key = derive_v2_idempotency_key(
            "event",
            self.claim_start.mission_id,
            self.claim_start.attempt_id,
            &[self.claim_start.claim_id.as_bytes(), &seq.to_be_bytes()],
        );
        self.client.publish_event(&idem_key, &req).await
    }

    /// Relais LLM Zero-Secret (`C14`) : refuse avant tout appel HTTP si `allow_external=false` ou
    /// si `model_policy` vaut `forbidden` ou `local_only`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::ConfigValidation`] en cas d'interdiction souveraine, ou
    /// [`BootstrapError`] en cas de requête invalide ou d'échec réseau.
    pub async fn relay_llm(
        &self,
        step_id: &str,
        capability: LlmRelayCapability,
        prompt: &str,
        documents: Option<Vec<String>>,
        max_output_tokens: Option<u32>,
        provider_id: Option<String>,
    ) -> Result<WorkerLlmRelayResponse, BootstrapError> {
        self.relay_llm_for_workspace(
            step_id,
            capability,
            prompt,
            documents,
            max_output_tokens,
            provider_id,
            None,
            None,
        )
        .await
    }

    /// Relais LLM / RAG Zero-Secret (`C14`) avec contrôle local de défense en profondeur du
    /// workspace cible **avant tout appel réseau** (`ovpt.workspaces.v1`, Mandat 55).
    ///
    /// # Errors
    /// Retourne [`BootstrapError::ConfigValidation`] si `allow_external=false`, `local_only`/`forbidden`
    /// ou si le workspace demandé sort du périmètre verrouillé du worker (hors lecture seule `public`
    /// lorsque `allow_public_workspace_read == true`).
    #[expect(
        clippy::too_many_arguments,
        reason = "Relais LLM C14 scopé par workspace métier (ovpt.workspaces.v1)"
    )]
    pub async fn relay_llm_for_workspace(
        &self,
        step_id: &str,
        capability: LlmRelayCapability,
        prompt: &str,
        documents: Option<Vec<String>>,
        max_output_tokens: Option<u32>,
        provider_id: Option<String>,
        requested_workspace_id: Option<Uuid>,
        requested_workspace_slug: Option<&str>,
    ) -> Result<WorkerLlmRelayResponse, BootstrapError> {
        if !self.allow_external
            || matches!(
                self.model_policy,
                Some(WorkerModelPolicy::Forbidden | WorkerModelPolicy::LocalOnly)
            )
        {
            return Err(BootstrapError::ConfigValidation {
                reason: String::from(
                    "relais LLM externe /llm-relay interdit par la politique worker (allow_external=false ou local_only/forbidden)",
                ),
            });
        }
        let resolved_ws = self.enforce_document_workspace_access(
            requested_workspace_id,
            requested_workspace_slug,
            false,
        )?;
        validate_step_identifier(step_id, "step_id")?;
        let idem_key = derive_v2_idempotency_key(
            "llm",
            self.claim_start.mission_id,
            self.claim_start.attempt_id,
            &[self.claim_start.claim_id.as_bytes(), step_id.as_bytes()],
        );
        let mut req = WorkerLlmRelayRequest::new(
            self.claim_start.mission_id,
            self.claim_start.attempt_id,
            step_id.to_owned(),
            capability,
            prompt.to_owned(),
            documents,
            max_output_tokens,
            provider_id,
            self.allow_external,
        )
        .map_err(|err| BootstrapError::IntegrityViolation {
            reason: err.to_string(),
        })?;
        if let Some(ws_id) = resolved_ws {
            req =
                req.with_workspace_id(ws_id)
                    .map_err(|err| BootstrapError::IntegrityViolation {
                        reason: err.to_string(),
                    })?;
        }
        self.client.relay_llm(&idem_key, &req).await
    }

    /// Garde locale pré-réseau pour les outils documentaires / RAG AIFM (`ovpt.workspaces.v1`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError::ConfigValidation`] si le workspace demandé est interdit.
    pub fn enforce_document_workspace_access(
        &self,
        requested_workspace_id: Option<Uuid>,
        requested_workspace_slug: Option<&str>,
        is_write: bool,
    ) -> Result<Option<Uuid>, BootstrapError> {
        if let Some(ref scope) = self.data_workspace_scope {
            let resolved = scope.enforce_target_workspace(
                requested_workspace_id,
                requested_workspace_slug,
                is_write,
            )?;
            return Ok(Some(resolved));
        }
        self.client.enforce_scoped_document_access(
            requested_workspace_id,
            requested_workspace_slug,
            is_write,
        )
    }
}

/// Rapport structuré émis lors d'une suspension propre Pod 1 (`status = "waiting_human_approval"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointSuspendReport {
    /// Identifiant de contrat (`unleash.aifm-checkpoint-suspend-report.v2`).
    pub schema_version: String,
    /// Statut nominal strict (`"waiting_human_approval"`), distinct de `"completed"` et des échecs.
    pub status: String,
    /// UUID de la mission.
    pub mission_id: Uuid,
    /// UUID de la tentative Pod 1 suspendue.
    pub attempt_id: Uuid,
    /// Type de mission suspendue.
    pub mission_kind: MissionKind,
    /// UUID de l'acquittement durable.
    pub acknowledgement_id: Uuid,
    /// UUID de la réclamation `/claim-start`.
    pub claim_id: Uuid,
    /// UUID du checkpoint persisté côté C12.
    pub checkpoint_id: Uuid,
    /// Identifiant `approval_request_id` (`appr_v1_<32hex>` ou UUID non-nil == `action_id`).
    pub approval_request_id: String,
    /// UUID de l'action C15 suspendue.
    pub action_id: Uuid,
    /// Identifiant `evaluation_id` Phase 1 `ai-guard` (distinct de `action_id` et `approval_request_id`).
    pub previous_evaluation_id: String,
    /// Digest canonique `sha256:<64hex>` de l'action.
    pub action_canonical_digest: String,
    /// Digest d'approbation canonique optionnel renvoyé par `ai-guard` Phase 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_approval_digest: Option<String>,
    /// Horodatage Unix d'expiration émis par `ai-guard` Phase 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_expires_at: Option<i64>,
    /// Identifiant du connecteur `C15` cible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_id: Option<String>,
    /// Identifiant de l'étape suspendue.
    pub step_id: String,
    /// Empreinte `sha256:<64hex>` du blob checkpoint persisté.
    pub checkpoint_digest: String,
    /// Indique que la libération immédiate du Pod 1 a été ordonnée via `AI-Guard`.
    pub pod_release_requested: bool,
    /// Confirme qu'aucun effet externe sensible n'a été exécuté avant approbation (`0`).
    pub external_effects_executed: u64,
    /// Chemin du journal local `0600` de checkpoint.
    pub checkpoint_journal_path: PathBuf,
    /// Identifiant UUID optionnel du workspace métier/données scellé au checkpoint (`ovpt.workspaces.v1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_workspace_id: Option<Uuid>,
}

/// Rapport structuré d'exécution terminée `worker-missions.v2` (`status = "completed"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerV2CompletionReport {
    /// Identifiant de contrat (`unleash.aifm-worker-v2-completion.v2`).
    pub schema_version: String,
    /// Statut nominal (`"completed"`).
    pub status: String,
    /// UUID de la mission.
    pub mission_id: Uuid,
    /// UUID de la tentative.
    pub attempt_id: Uuid,
    /// Type de mission exécuté.
    pub mission_kind: MissionKind,
    /// Preuve `claim-start` vérifiée (`emit_once` + `CreateRun`/`StartRun`).
    pub claim_start: ClaimStartOutcome,
    /// Reçus durables des artefacts déposés sur `C07`.
    pub artifacts: Vec<WorkerArtifactReceipt>,
    /// Nombre d'artefacts réconciliés par rejeu idempotent `200` sur `POST /artifacts`.
    pub recovered_artifacts: usize,
    /// Détail complet `review-report` lorsque `mission_kind == commit_review`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_outcome: Option<WorkerRunOutcome>,
    /// Identifiant UUID optionnel du workspace métier/données dans lequel le run s'est exécuté.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_workspace_id: Option<Uuid>,
}

/// Résultat unifié retourné par [`run_worker_v2_with_options`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WorkerV2Outcome {
    /// Mission achevée (`"status": "completed"`).
    Completed(Box<WorkerV2CompletionReport>),
    /// Mission suspendue proprement en attente d'approbation (`"status": "waiting_human_approval"`).
    WaitingHumanApproval(Box<CheckpointSuspendReport>),
}

impl WorkerV2Outcome {
    /// Retourne le statut canonique (`"completed"` ou `"waiting_human_approval"`).
    #[must_use]
    pub fn status(&self) -> &str {
        match self {
            Self::Completed(c) => &c.status,
            Self::WaitingHumanApproval(w) => &w.status,
        }
    }
}

/// Options réglables pour la reprise Pod 2 [`run_worker_resume_with_options`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkerResumeOptions {
    /// Options de transport IPC et backoff `503`.
    pub bootstrap: BootstrapOptions,
    /// Identifiant `pod_uid` du Pod 2 (`^[A-Za-z0-9._:-]{8,128}$`) ; surcharge la configuration.
    pub pod_uid: Option<String>,
    /// Empreinte `sha256:<64hex>` du checkpoint attendu ; surcharge la configuration / le journal local.
    pub checkpoint_digest: Option<String>,
    /// Identifiant fermé du connecteur `C15` (`^[a-z0-9][a-z0-9._-]{0,63}$`) ; doit égaler le connecteur scellé (OPUS-070).
    pub connector_id: Option<String>,
    /// Endpoint HTTPS explicite du Tool Proxy `C15` (défaut : `<aifm_base_origin>/internal/v1/worker-missions/tool-proxy/execute`).
    pub tool_proxy_endpoint: Option<String>,
    /// Chemin optionnel du journal privé `0600` de reprise (défaut : `<state_file_path>.resume.json`).
    pub resume_journal_path: Option<PathBuf>,
    /// Chemin optionnel vers le journal checkpoint Pod 1 pour double validation croisée locale.
    pub checkpoint_journal_path: Option<PathBuf>,
}

/// Résultat structuré de la reprise Pod 2 (`unleash worker resume`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerResumeOutcome {
    /// Identifiant de contrat (`unleash.aifm-worker-resume-outcome.v2`).
    pub schema_version: String,
    /// Statut terminal (`"executed"`, `"not_executed"`, `"resumed_retryable"`, `"denied_or_revoked"`, ou `"mission_revoked"`).
    pub status: String,
    /// UUID de la mission.
    pub mission_id: Uuid,
    /// UUID de la tentative Pod 2.
    pub attempt_id: Uuid,
    /// Identifiant `pod_uid` du Pod 2.
    pub pod_uid: String,
    /// Preuve `claim-start` fraîche (`emit_once`) du Pod 2 (`None` si `/resume-context` refuse
    /// avant tout engagement local, `CDX-UNL-005`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_start: Option<ClaimStartOutcome>,
    /// État du checkpoint restauré (`WAITING_HUMAN_APPROVAL` ou `PAUSED_RETRYABLE`).
    pub checkpoint_state: CheckpointState,
    /// Digest vérifié du checkpoint restauré.
    pub checkpoint_digest: String,
    /// Identifiant `approval_request_id` (`appr_v1_<32hex>` ou UUID non-nil), si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_request_id: Option<String>,
    /// Structure `ApprovalResolutionV1_1` vérifiée, si approuvée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_resolution: Option<ApprovalResolutionV1_1>,
    /// UUID de l'action C15 ciblée, si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<Uuid>,
    /// Digest canonique de l'action, si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_canonical_digest: Option<String>,
    /// Identifiant du connecteur `C15`, si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_id: Option<String>,
    /// Nombre d'effets externes déclenchés (`1` si `EXECUTED`, strictement `0` sinon).
    pub external_effects_executed: u64,
    /// Issue retournée par le Tool Proxy `C15` (`EXECUTED` ou `NOT_EXECUTED`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<ToolExecutionOutcome>,
    /// UUID d'exécution retourné par le Tool Proxy `C15`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    /// Indique si la réponse Tool Proxy provient d'un rejeu idempotent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replayed: Option<bool>,
    /// Indique si l'exécution est réconciliable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconcilable: Option<bool>,
    /// Résumé expurgé retourné par le Tool Proxy `C15`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<Value>,
    /// Code d'erreur C12 (`APPROVAL_DENIED_OR_REVOKED` / `MISSION_REVOKED`) en cas d'arrêt propre sur refus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection_code: Option<String>,
}

fn derive_v2_idempotency_key(
    prefix: &str,
    mission_id: Uuid,
    attempt_id: Uuid,
    extra: &[&[u8]],
) -> String {
    let mut parts: Vec<&[u8]> = Vec::with_capacity(2 + extra.len());
    parts.push(mission_id.as_bytes());
    parts.push(attempt_id.as_bytes());
    parts.extend_from_slice(extra);
    let derived = derive_uuid(prefix, &parts);
    format!("{prefix}-{}", derived.hyphenated())
}

fn counters_map(entries: &[(&str, u64)]) -> BTreeMap<String, u64> {
    let mut map = BTreeMap::new();
    for (k, v) in entries {
        map.insert((*k).to_owned(), *v);
    }
    map
}

/// Exécute le pipeline universel `worker-missions.v2` pour les 5 [`MissionKind`]s (`workflow_run`,
/// `automation_replay`, `code_diagnostic_j05`, `web_research`, `commit_review`).
///
/// - Enforce `allow_external=false` avant tout I/O réseau lorsqu'un relais cloud est requis ;
/// - Délègue `commit_review` au parcours `abc@7` (`review-context` -> `review-report`) ;
/// - Publie des jalons bornés sans secret sur `/events`, dépose des artefacts `<= 4 MiB` sur
///   `/artifacts` avec rejeu idempotent (`201`/`200`), ou sauvegarde `/checkpoint` et quitte
///   proprement sur `"status": "waiting_human_approval"` lorsque `require_approval` est levé.
///
/// # Errors
/// Retourne [`BootstrapError`] en cas de violation de souveraineté, défaut cryptographique,
/// conflit durable ou état incertain.
#[expect(
    clippy::too_many_lines,
    reason = "Dispatch universel des 5 MissionKinds + suspension checkpoint + dépôt artefacts"
)]
pub async fn run_worker_v2_with_options<F, Fut>(
    cfg: &WorkerBootstrapConfig,
    options: WorkerV2RunOptions,
    step_fn: F,
    clock_now_secs: impl Fn() -> i64,
) -> Result<WorkerV2Outcome, BootstrapError>
where
    F: FnOnce(WorkerV2StepContext) -> Fut,
    Fut: Future<Output = Result<WorkerStepDecision, BootstrapError>>,
{
    let state_path = require_state_file_path_v2(cfg)?;
    if let Some(ref cp_path) = options.checkpoint_journal_path {
        assert_not_under_claude(cp_path)?;
    }
    if let Some(ref rev_path) = options.review.review_journal_path {
        assert_not_under_claude(rev_path)?;
    }

    // Garde souveraine pré-réseau (`LocalPro` / `forbidden` sans appel HTTP si relais cloud exigé).
    if options.requires_external_llm
        && (!cfg.allow_external()
            || matches!(
                cfg.model_policy(),
                Some(WorkerModelPolicy::Forbidden | WorkerModelPolicy::LocalOnly)
            ))
    {
        return Err(BootstrapError::ConfigValidation {
            reason: String::from(
                "mission exigeant le relais LLM cloud aifm_c14_relay refusée avant I/O réseau (allow_external=false ou local_only/forbidden)",
            ),
        });
    }

    let internal =
        run_worker_claim_start_internal(cfg, options.review.bootstrap, &clock_now_secs).await?;
    if options.requires_external_llm && !internal.effective_allow_external {
        return Err(BootstrapError::ConfigValidation {
            reason: String::from(
                "relais LLM externe refusé après inspection du manifeste (allow_external=false ou model_policy restrictif)",
            ),
        });
    }

    let mission_kind = internal.mission_kind;
    let is_v2_manifest = internal.is_v2_manifest;
    let claim_start = internal.claim_outcome;
    let http_client = internal.http_client;
    let next_event_seq = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));

    // AUD-UNL-002 (arbitrage A12 = A) : l'état terminal observé du run local fait strictement foi
    // pour TOUTES les natures de mission (`commit_review` compris, jamais contourné).
    if !is_terminal_completed_run_state(&claim_start.local_run_state) {
        if matches!(
            claim_start.local_run_state.as_str(),
            "failed" | "cancelled" | "aborted"
        ) {
            if is_v2_manifest || mission_kind != MissionKind::CommitReview {
                let prev_seq = next_event_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let seq = checked_next_event_sequence(prev_seq)?;
                let fail_event = WorkerEventRequest::new(
                    claim_start.mission_id,
                    claim_start.attempt_id,
                    seq,
                    WorkerEventKind::RunFailed,
                    String::from("complete"),
                    claim_start.local_run_state.clone(),
                    100,
                    None,
                    Some(counters_map(&[
                        ("steps_completed", 0),
                        ("steps_total", 1),
                        ("llm_calls", 0),
                        ("artifacts_deposited", 0),
                        ("tool_calls", 0),
                    ])),
                )?;
                let fail_idem_key = derive_v2_idempotency_key(
                    "event",
                    claim_start.mission_id,
                    claim_start.attempt_id,
                    &[claim_start.claim_id.as_bytes(), &seq.to_be_bytes()],
                );
                http_client
                    .publish_event(&fail_idem_key, &fail_event)
                    .await?;
            }
            return Err(BootstrapError::DaemonCommandRejected {
                operation: "StartRun",
                detail: format!(
                    "run local terminé en état non complété '{}' (run_id={})",
                    claim_start.local_run_state, claim_start.run_id
                ),
            });
        }
        return Err(BootstrapError::UncertainStartState {
            stage: String::from("timed_out"),
            reason: format!(
                "run local sans état terminal complété ('{}', run_id={})",
                claim_start.local_run_state, claim_start.run_id
            ),
        });
    }

    // Délégation stricte de `commit_review` au parcours `review-context`/`review-report` après
    // vérification impérative d'achèvement local ci-dessus.
    if mission_kind == MissionKind::CommitReview {
        let outcome = execute_v2_commit_review(
            cfg,
            &options.review,
            &http_client,
            claim_start,
            internal.effective_allow_external,
            internal.effective_model_policy,
            internal.effective_egress_profile,
            next_event_seq,
            step_fn,
            &clock_now_secs,
        )
        .await?;
        return Ok(WorkerV2Outcome::Completed(Box::new(outcome)));
    }

    let checkpoint_journal_path = resolve_companion_journal_path(
        &state_path,
        options.checkpoint_journal_path.as_deref(),
        default_checkpoint_journal_path,
        "checkpoint_journal_path",
    )?;

    let step_ctx = WorkerV2StepContext {
        mission_kind,
        local_run_state: claim_start.local_run_state.clone(),
        dag_actions_completed: claim_start.dag_actions_completed,
        dag_actions_total: claim_start.dag_actions_total,
        claim_start: claim_start.clone(),
        client: http_client.clone(),
        allow_external: internal.effective_allow_external,
        model_policy: internal.effective_model_policy,
        egress_profile: internal.effective_egress_profile,
        review_context: None,
        materialized_bundle: internal.materialized_bundle,
        data_workspace_scope: internal.data_workspace_scope.clone(),
        next_event_seq: std::sync::Arc::clone(&next_event_seq),
    };

    step_ctx
        .publish_milestone(
            WorkerEventKind::StepStarted,
            "claim_start",
            "started",
            10,
            None,
            Some(counters_map(&[
                ("steps_completed", 0),
                ("steps_total", 1),
                ("llm_calls", 0),
                ("artifacts_deposited", 0),
                ("tool_calls", 0),
            ])),
        )
        .await?;

    let decision = step_fn(step_ctx).await?;
    match decision {
        WorkerStepDecision::RequireApproval(pending) => {
            let report = suspend_pod1_with_checkpoint(
                &http_client,
                &checkpoint_journal_path,
                mission_kind,
                &claim_start,
                internal.tenant_id.as_deref(),
                internal.data_workspace_scope.as_ref(),
                *pending,
                &options.review.bootstrap,
                &next_event_seq,
                &clock_now_secs,
            )
            .await?;
            Ok(WorkerV2Outcome::WaitingHumanApproval(Box::new(report)))
        }
        WorkerStepDecision::Complete(output) => {
            validate_worker_step_completion_state(&claim_start.local_run_state)?;
            let report = complete_v2_step_with_artifacts(
                &http_client,
                mission_kind,
                claim_start,
                internal
                    .data_workspace_scope
                    .as_ref()
                    .map(|s| s.data_workspace_id),
                output,
                &next_event_seq,
            )
            .await?;
            Ok(WorkerV2Outcome::Completed(Box::new(report)))
        }
        WorkerStepDecision::CommitReview(_) => Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "décision CommitReview incompatible avec mission_kind '{mission_kind}'"
            ),
        }),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Délégation directe du cas CommitReview v2 vers le socle review-context/review-report"
)]
async fn execute_v2_commit_review<F, Fut>(
    cfg: &WorkerBootstrapConfig,
    options: &ReviewRunOptions,
    http_client: &AifmHttpClient,
    claim_start: ClaimStartOutcome,
    allow_external: bool,
    model_policy: Option<WorkerModelPolicy>,
    egress_profile: Option<String>,
    next_event_seq: std::sync::Arc<std::sync::atomic::AtomicU64>,
    step_fn: F,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<WorkerV2CompletionReport, BootstrapError>
where
    F: FnOnce(WorkerV2StepContext) -> Fut,
    Fut: Future<Output = Result<WorkerStepDecision, BootstrapError>>,
{
    validate_worker_step_completion_state(&claim_start.local_run_state)?;
    let (_prep_client, review_journal_path, expected) =
        prepare_review_session(cfg, options, true, clock_now_secs).await?;

    let _review_lock = acquire_lock_blocking(&review_journal_path).await?;
    if crate::journal::read_verified_private_state_file(&review_journal_path)?.is_some() {
        return Err(BootstrapError::UncertainStartState {
            stage: ReviewStage::Reviewing.as_str().to_owned(),
            reason: String::from(
                "un journal de revue existe déjà ; utiliser la réconciliation sans répéter la revue",
            ),
        });
    }

    let ctx_req = WorkerReviewContextRequest::new(expected.mission_id, expected.attempt_id);
    let context = fetch_review_context_with_retry(
        http_client,
        &ctx_req,
        expected.expires_at,
        &options.bootstrap,
        clock_now_secs,
    )
    .await?;
    verify_review_context_against_expected(&context, &expected)?;

    let mut review_state = PersistedReviewState {
        schema_version: String::from(SCHEMA_REVIEW_JOURNAL_V1),
        binding_key: expected.binding_key.clone(),
        stage: ReviewStage::Reviewing,
        context: context.clone(),
        request: None,
        receipt: None,
    };
    save_review_state(&review_journal_path, &review_state)?;

    if clock_now_secs() >= context.expires_at {
        return Err(BootstrapError::AifmRejected {
            status: 403,
            code: String::from("REVIEW_CONTEXT_EXPIRED"),
            retryable: false,
            retry_after_secs: None,
        });
    }

    let step_ctx = WorkerV2StepContext {
        mission_kind: MissionKind::CommitReview,
        local_run_state: claim_start.local_run_state.clone(),
        dag_actions_completed: claim_start.dag_actions_completed,
        dag_actions_total: claim_start.dag_actions_total,
        claim_start: claim_start.clone(),
        client: http_client.clone(),
        allow_external,
        model_policy,
        egress_profile,
        review_context: Some(context.clone()),
        materialized_bundle: None,
        data_workspace_scope: http_client.data_workspace_scope().cloned(),
        next_event_seq,
    };
    let decision = step_fn(step_ctx).await?;
    let WorkerStepDecision::CommitReview(input) = decision else {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "mission_kind commit_review exige une décision WorkerStepDecision::CommitReview",
            ),
        });
    };

    finalize_v2_commit_review_submission(
        http_client,
        &review_journal_path,
        &mut review_state,
        &expected,
        &options.bootstrap,
        claim_start,
        input,
        clock_now_secs,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "Finalisation et soumission bornée /review-report après étape CommitReview v2"
)]
async fn finalize_v2_commit_review_submission(
    http_client: &AifmHttpClient,
    review_journal_path: &Path,
    review_state: &mut PersistedReviewState,
    expected: &ExpectedReviewBinding,
    bootstrap_opts: &BootstrapOptions,
    claim_start: ClaimStartOutcome,
    input: ReviewReportInput,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<WorkerV2CompletionReport, BootstrapError> {
    validate_worker_step_completion_state(&claim_start.local_run_state)?;
    validate_review_input_against_context(&input, &review_state.context)?;

    let request = WorkerReviewReportRequest::new(
        expected.mission_id,
        expected.attempt_id,
        expected.acknowledgement_id,
        expected.claim_id,
        expected.report_id,
        review_state.context.ticket_ref.clone(),
        review_state.context.source_commit.clone(),
        input.report_markdown,
    )?;
    review_state.stage = ReviewStage::Ready;
    review_state.request = Some(request);
    save_review_state(review_journal_path, review_state)?;

    let (receipt, recovered_via_read) = submit_review_under_lock(
        http_client,
        review_journal_path,
        review_state,
        expected,
        bootstrap_opts,
        clock_now_secs,
    )
    .await?;

    let review_outcome = WorkerRunOutcome {
        schema_version: String::from(SCHEMA_WORKER_RUN_OUTCOME_V1),
        status: String::from("completed"),
        claim_start: Some(claim_start.clone()),
        review_receipt: receipt,
        recovered_via_read,
    };

    Ok(WorkerV2CompletionReport {
        schema_version: String::from(SCHEMA_WORKER_V2_COMPLETION_V2),
        status: String::from("completed"),
        mission_id: claim_start.mission_id,
        attempt_id: claim_start.attempt_id,
        mission_kind: MissionKind::CommitReview,
        claim_start,
        artifacts: Vec::new(),
        recovered_artifacts: 0,
        review_outcome: Some(review_outcome),
        data_workspace_id: http_client
            .data_workspace_scope()
            .map(|s| s.data_workspace_id),
    })
}

fn build_checkpoint_request_from_pending(
    mission_kind: MissionKind,
    claim_start: &ClaimStartOutcome,
    tenant_id: Option<&str>,
    data_workspace_scope: Option<&DataWorkspaceScope>,
    pending: &PendingApprovalSpec,
    last_event_sequence: Option<u64>,
) -> Result<(WorkerCheckpointRequest, String), BootstrapError> {
    validate_step_identifier(&pending.step_id, "step_id")?;
    if let Some(ref cid) = pending.connector_id {
        validate_connector_id(cid, "connector_id")?;
    }
    validate_sanitized_action_payload(&pending.action_payload)?;

    let data_workspace_id_str = data_workspace_scope.map(DataWorkspaceScope::workspace_id_str);
    let blob = SuspendedCheckpointBlob {
        schema_version: String::from(crate::wire_v2::SCHEMA_CHECKPOINT_BLOB_V2),
        mission_id: claim_start.mission_id.hyphenated().to_string(),
        attempt_id: Some(claim_start.attempt_id.hyphenated().to_string()),
        mission_kind: Some(mission_kind),
        run_id: Some(claim_start.run_id.hyphenated().to_string()),
        step_id: Some(pending.step_id.clone()),
        approval_request_id: pending.approval_request_id.clone(),
        action_id: pending.action_id.hyphenated().to_string(),
        previous_evaluation_id: pending.previous_evaluation_id.clone(),
        action_canonical_digest: pending.action_canonical_digest.clone(),
        guard_approval_digest: pending.guard_approval_digest.clone(),
        approval_expires_at: pending.approval_expires_at,
        connector_id: pending.connector_id.clone(),
        action_verb: Some(pending.action_verb.clone()),
        target_scope: Some(pending.target_scope.clone()),
        action_payload: Some(pending.action_payload.clone()),
        local_state_cursor: pending.local_state_cursor.clone(),
        last_event_sequence,
        tenant_id: tenant_id.map(ToOwned::to_owned),
        data_workspace_id: data_workspace_id_str,
    };
    let (checkpoint_payload_b64, checkpoint_digest) = blob.to_canonical_b64_with_digest()?;
    let mut ckpt_req = WorkerCheckpointRequest::new_waiting_approval(
        claim_start.mission_id,
        claim_start.attempt_id,
        pending.step_id.clone(),
        checkpoint_payload_b64,
        checkpoint_digest.clone(),
        pending.approval_request_id.clone(),
        pending.action_id,
        pending.previous_evaluation_id.clone(),
        pending.action_canonical_digest.clone(),
        pending.guard_approval_digest.clone(),
        pending.approval_expires_at,
    )?
    .with_c15_action_display(&blob)?;
    if let Some(scope) = data_workspace_scope {
        ckpt_req = ckpt_req.with_data_workspace_id(scope.data_workspace_id)?;
    }
    Ok((ckpt_req, checkpoint_digest))
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "Enregistrement checkpoint Pod 1 + journal 0600 + événement APPROVAL_REQUIRED"
)]
async fn suspend_pod1_with_checkpoint(
    http_client: &AifmHttpClient,
    checkpoint_journal_path: &Path,
    mission_kind: MissionKind,
    claim_start: &ClaimStartOutcome,
    tenant_id: Option<&str>,
    data_workspace_scope: Option<&DataWorkspaceScope>,
    pending: PendingApprovalSpec,
    options: &BootstrapOptions,
    next_event_seq: &std::sync::Arc<std::sync::atomic::AtomicU64>,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<CheckpointSuspendReport, BootstrapError> {
    let _ckpt_lock = acquire_lock_blocking(checkpoint_journal_path).await?;
    if load_checkpoint_state(checkpoint_journal_path, claim_start.mission_id)?.is_some() {
        return Err(BootstrapError::UncertainStartState {
            stage: String::from("checkpoint"),
            reason: String::from(
                "un checkpoint suspendu existe déjà pour cette mission ; reprendre via unleash worker resume",
            ),
        });
    }

    // Réserver la séquence de l'événement APPROVAL_REQUIRED avant de sceller le blob checkpoint
    // pour que Pod 2 (même sans journal local Pod 1) poursuive strictement monotone sur
    // `worker-events:{mission_id}` côté AIFM C12.
    let prev_approval_seq = next_event_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let approval_seq = checked_next_event_sequence(prev_approval_seq)?;
    let (ckpt_req, checkpoint_digest) = build_checkpoint_request_from_pending(
        mission_kind,
        claim_start,
        tenant_id,
        data_workspace_scope,
        &pending,
        Some(approval_seq),
    )?;
    let ckpt_idem_key = derive_v2_idempotency_key(
        "ckpt",
        claim_start.mission_id,
        claim_start.attempt_id,
        &[
            claim_start.claim_id.as_bytes(),
            pending.action_id.as_bytes(),
            pending.step_id.as_bytes(),
        ],
    );

    let receipt: WorkerCheckpointReceipt = save_checkpoint_with_retry(
        http_client,
        &ckpt_idem_key,
        &ckpt_req,
        claim_start.aifm_report.expires_at,
        options,
        clock_now_secs,
    )
    .await?;
    let checkpoint_id = require_canonical_uuid(&receipt.checkpoint_id, "checkpoint_id")?;

    let persisted = PersistedCheckpointState {
        schema_version: String::from(SCHEMA_CHECKPOINT_JOURNAL_V2),
        stage: CheckpointJournalStage::WaitingHumanApproval,
        mission_id: claim_start.mission_id.hyphenated().to_string(),
        attempt_id: claim_start.attempt_id.hyphenated().to_string(),
        mission_kind,
        checkpoint_id: receipt.checkpoint_id.clone(),
        state: String::from(CHECKPOINT_STATE_WAITING_HUMAN_APPROVAL),
        approval_request_id: pending.approval_request_id.clone(),
        action_id: pending.action_id.hyphenated().to_string(),
        previous_evaluation_id: pending.previous_evaluation_id.clone(),
        action_canonical_digest: pending.action_canonical_digest.clone(),
        guard_approval_digest: pending.guard_approval_digest.clone(),
        approval_expires_at: pending.approval_expires_at,
        connector_id: pending.connector_id.clone(),
        step_id: pending.step_id.clone(),
        checkpoint_digest: checkpoint_digest.clone(),
        pod_release_requested: receipt.pod_release_requested,
        last_event_sequence: Some(approval_seq),
        tenant_id: tenant_id.map(ToOwned::to_owned),
        data_workspace_id: data_workspace_scope.map(DataWorkspaceScope::workspace_id_str),
    };
    save_checkpoint_state(checkpoint_journal_path, &persisted)?;
    tracing::info!(
        mission_id = %claim_start.mission_id,
        checkpoint_id = %checkpoint_id,
        workspace_id = ?persisted.data_workspace_id,
        "Checkpoint Pod 1 scellé (GuardPort v1.1 WAITING_HUMAN_APPROVAL)"
    );

    let wait_event = WorkerEventRequest::new(
        claim_start.mission_id,
        claim_start.attempt_id,
        approval_seq,
        WorkerEventKind::ApprovalRequired,
        pending.step_id.clone(),
        String::from("waiting_human_approval"),
        50,
        Some(pending.approval_request_id.clone()),
        Some(counters_map(&[
            ("steps_completed", 0),
            ("steps_total", 1),
            ("llm_calls", 0),
            ("artifacts_deposited", 0),
            ("tool_calls", 0),
        ])),
    )?;
    let wait_idem_key = derive_v2_idempotency_key(
        "event",
        claim_start.mission_id,
        claim_start.attempt_id,
        &[claim_start.claim_id.as_bytes(), &approval_seq.to_be_bytes()],
    );
    let _ev_rcpt = http_client
        .publish_event(&wait_idem_key, &wait_event)
        .await?;

    Ok(CheckpointSuspendReport {
        schema_version: String::from(SCHEMA_CHECKPOINT_SUSPEND_REPORT_V2),
        status: String::from("waiting_human_approval"),
        mission_id: claim_start.mission_id,
        attempt_id: claim_start.attempt_id,
        mission_kind,
        acknowledgement_id: claim_start.acknowledgement_id,
        claim_id: claim_start.claim_id,
        checkpoint_id,
        approval_request_id: pending.approval_request_id,
        action_id: pending.action_id,
        previous_evaluation_id: pending.previous_evaluation_id,
        action_canonical_digest: pending.action_canonical_digest,
        guard_approval_digest: pending.guard_approval_digest,
        approval_expires_at: pending.approval_expires_at,
        connector_id: pending.connector_id,
        step_id: pending.step_id,
        checkpoint_digest,
        pod_release_requested: receipt.pod_release_requested,
        external_effects_executed: 0,
        checkpoint_journal_path: checkpoint_journal_path.to_path_buf(),
        data_workspace_id: data_workspace_scope.map(|s| s.data_workspace_id),
    })
}

fn completion_counts(output: &WorkerStepOutput) -> Result<(u64, u64), BootstrapError> {
    if output.steps_completed > output.steps_total {
        return Err(BootstrapError::IntegrityViolation {
            reason: "steps_completed dépasse steps_total avant clôture du run".into(),
        });
    }
    Ok((output.steps_completed, output.steps_total))
}

#[test]
fn t_adr25_m37_completion_counts_are_exact_even_for_empty_work() {
    for (steps_completed, steps_total) in [(0, 0), (0, 3), (3, 3), (25, 25), (4, 3)] {
        let output = WorkerStepOutput {
            steps_completed,
            steps_total,
            ..WorkerStepOutput::default()
        };
        let counts = completion_counts(&output);
        if steps_completed > steps_total {
            assert!(matches!(
                counts,
                Err(BootstrapError::IntegrityViolation { .. })
            ));
        } else {
            assert_eq!(counts.unwrap(), (steps_completed, steps_total));
        }
    }
}

async fn complete_v2_step_with_artifacts(
    http_client: &AifmHttpClient,
    mission_kind: MissionKind,
    claim_start: ClaimStartOutcome,
    data_workspace_id: Option<Uuid>,
    output: WorkerStepOutput,
    next_event_seq: &std::sync::Arc<std::sync::atomic::AtomicU64>,
) -> Result<WorkerV2CompletionReport, BootstrapError> {
    let (steps_completed, steps_total) = completion_counts(&output)?;
    let mut receipts = Vec::with_capacity(output.artifacts.len());
    let mut recovered_artifacts = 0_usize;

    for (idx, item) in output.artifacts.iter().enumerate() {
        validate_step_identifier(&item.step_id, "artifact.step_id")?;
        let idempotency_key = derive_v2_idempotency_key(
            "art",
            claim_start.mission_id,
            claim_start.attempt_id,
            &[
                claim_start.claim_id.as_bytes(),
                item.step_id.as_bytes(),
                &idx.to_be_bytes(),
            ],
        );
        let req = WorkerArtifactRequest::new(
            claim_start.mission_id,
            claim_start.attempt_id,
            item.step_id.clone(),
            item.artifact_kind,
            item.filename.clone(),
            item.mime_type.clone(),
            &item.payload,
            item.provenance.clone(),
        )?;
        let (rcpt, recovered) = http_client
            .deposit_artifact_with_recovery(&idempotency_key, &req)
            .await?;
        if recovered {
            recovered_artifacts = recovered_artifacts.saturating_add(1);
        }
        receipts.push(rcpt);
    }

    let prev_done_seq = next_event_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let seq = checked_next_event_sequence(prev_done_seq)?;
    let artifacts_u64 = u64::try_from(receipts.len()).unwrap_or(u64::MAX);
    let mut counters = counters_map(&[
        ("steps_completed", steps_completed),
        ("steps_total", steps_total),
        ("llm_calls", output.llm_calls),
        ("artifacts_deposited", artifacts_u64),
        ("tool_calls", output.tool_calls),
    ]);
    if output.callback_operations_completed > 0 {
        counters.insert(
            String::from("callback_operations_completed"),
            output.callback_operations_completed,
        );
    }
    let done_event = WorkerEventRequest::new(
        claim_start.mission_id,
        claim_start.attempt_id,
        seq,
        WorkerEventKind::RunCompleted,
        String::from("complete"),
        String::from("completed"),
        100,
        None,
        Some(counters),
    )?;
    let done_idem_key = derive_v2_idempotency_key(
        "event",
        claim_start.mission_id,
        claim_start.attempt_id,
        &[claim_start.claim_id.as_bytes(), &seq.to_be_bytes()],
    );
    let _ev_rcpt = http_client
        .publish_event(&done_idem_key, &done_event)
        .await?;

    Ok(WorkerV2CompletionReport {
        schema_version: String::from(SCHEMA_WORKER_V2_COMPLETION_V2),
        status: String::from("completed"),
        mission_id: claim_start.mission_id,
        attempt_id: claim_start.attempt_id,
        mission_kind,
        claim_start,
        artifacts: receipts,
        recovered_artifacts,
        review_outcome: None,
        data_workspace_id,
    })
}

fn verify_checkpoint_workspace_and_tenant(
    worker_scope: Option<&DataWorkspaceScope>,
    worker_tenant_id: Option<Uuid>,
    checkpoint_tenant_id: Option<&str>,
    checkpoint_workspace_id: Option<&str>,
    source_label: &str,
) -> Result<(), BootstrapError> {
    if let Some(scope) = worker_scope {
        return scope.verify_checkpoint_identity(
            worker_tenant_id,
            checkpoint_tenant_id,
            checkpoint_workspace_id,
        );
    }
    if let Some(ckpt_ws) = checkpoint_workspace_id {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "reprise checkpoint croisée interdite ({source_label}) : checkpoint confiné au workspace '{ckpt_ws}' mais worker démarré sans data_workspace_id"
            ),
        });
    }
    if let (Some(expected_tenant), Some(ckpt_tenant)) = (worker_tenant_id, checkpoint_tenant_id)
        && ckpt_tenant != expected_tenant.hyphenated().to_string()
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "reprise checkpoint croisée interdite ({source_label}) : tenant_id checkpoint ({ckpt_tenant}) != worker ({expected_tenant})"
            ),
        });
    }
    Ok(())
}

/// Exécute la reprise Pod 2 (`unleash worker resume`, `ADR-25` Lot 2) après approbation ou refus
/// `C15` / `GuardPort v1.1` :
/// - Bootstrap + `/claim-start` (`emit_once`) frais sur Pod 2 ;
/// - Lecture et vérification cryptographique complète de `/resume-context` (`checkpoint_digest`,
///   `mission_id`, trois identifiants distincts `approval_request_id` / `action_id` /
///   `approval_resolution.previous_evaluation_id`, `action_canonical_digest`,
///   `approval_receipt_digest`, `tool_proxy_execution_nonce`) ;
/// - Si `403 APPROVAL_DENIED_OR_REVOKED` ou `403 MISSION_REVOKED` : `0` appel Tool Proxy,
///   journalisation locale `DeniedOrRevoked` + événement `RUN_REVOKED` best-effort ;
/// - Si `WAITING_HUMAN_APPROVAL` approuvé : écrit le journal `Dispatching` **avant** l'unique
///   appel `POST /internal/v1/worker-missions/tool-proxy/execute` (zéro jeton OAuth dans le
///   worker) et bascule en `UncertainStartState` (`Unknown`) sur `outcome == UNKNOWN`,
///   `409 TOOL_PROXY_OUTCOME_UNKNOWN`, `503` ou coupure TCP sans jamais réessayer silencieusement.
///
/// # Errors
/// Retourne [`BootstrapError::UncertainStartState`] si un dispatch précédent existe déjà ou si le
/// Tool Proxy `C15` échoue avec issue inconnue, ou [`BootstrapError::IntegrityViolation`] en cas
/// de falsification du checkpoint ou du reçu d'approbation.
#[expect(
    clippy::too_many_lines,
    reason = "Machine à états stricte de reprise at-most-once Pod 2 sans retry implicite Tool Proxy"
)]
pub async fn run_worker_resume_with_options(
    cfg: &WorkerBootstrapConfig,
    options: WorkerResumeOptions,
    clock_now_secs: impl Fn() -> i64,
) -> Result<WorkerResumeOutcome, BootstrapError> {
    let state_path = require_state_file_path_v2(cfg)?;
    let (validated_for_origins, material_for_origins) = cfg.validate_and_load()?;
    let pre_http_client = AifmHttpClient::new(&validated_for_origins.trust, &material_for_origins)?;
    drop(material_for_origins);
    let cli_proxy_override = match options.tool_proxy_endpoint {
        Some(ref url) => {
            let validated_url = validate_strict_https_endpoint_url(url, "tool_proxy_endpoint")?;
            let origin = extract_origin_from_https_url(&validated_url, "tool_proxy_endpoint")?;
            if !validated_for_origins
                .trust
                .allowed_bootstrap_origins
                .contains(&origin)
            {
                return Err(BootstrapError::ConfigValidation {
                    reason: format!(
                        "tool_proxy_endpoint hors allowed_bootstrap_origins : origine '{origin}' refusée"
                    ),
                });
            }
            Some(validated_url)
        }
        None => None,
    };
    if let Some(ref ckpt_override) = options.checkpoint_journal_path {
        assert_not_under_claude(ckpt_override)?;
    }
    let resume_journal_path = resolve_companion_journal_path(
        &state_path,
        options.resume_journal_path.as_deref(),
        default_resume_journal_path,
        "resume_journal_path",
    )?;
    let checkpoint_journal_path = resolve_companion_journal_path(
        &state_path,
        options.checkpoint_journal_path.as_deref(),
        default_checkpoint_journal_path,
        "checkpoint_journal_path",
    )?;

    let pod_uid = options
        .pod_uid
        .clone()
        .or_else(|| cfg.pod_uid().map(ToOwned::to_owned))
        .unwrap_or_else(|| format!("pod-{}", cfg.attempt_id().hyphenated()));
    validate_pod_uid(&pod_uid, "pod_uid")?;

    if let Some(ref cid) = options.connector_id {
        validate_connector_id(cid, "connector_id")?;
    }

    let _resume_lock = acquire_lock_blocking(&resume_journal_path).await?;
    if let Some(prev) =
        load_resume_dispatch_state(&resume_journal_path, cfg.mission_id(), cfg.attempt_id())?
    {
        return republish_terminal(
            prev,
            |saved| save_resume_dispatch_state(&resume_journal_path, saved),
            &pod_uid,
            options
                .checkpoint_digest
                .as_deref()
                .or(cfg.checkpoint_digest()),
            async |key, event| pre_http_client.publish_event(key, event).await.map(|_| ()),
        )
        .await;
    }

    let saved_ckpt = load_checkpoint_state(&checkpoint_journal_path, cfg.mission_id())?;
    if let Some(ref ckpt) = saved_ckpt {
        verify_checkpoint_workspace_and_tenant(
            validated_for_origins.trust.data_workspace_scope.as_ref(),
            validated_for_origins.trust.tenant_id,
            ckpt.tenant_id.as_deref(),
            ckpt.data_workspace_id.as_deref(),
            "journal checkpoint local",
        )?;
    }
    let expected_checkpoint_digest = options
        .checkpoint_digest
        .clone()
        .or_else(|| cfg.checkpoint_digest().map(ToOwned::to_owned))
        .or_else(|| saved_ckpt.as_ref().map(|c| c.checkpoint_digest.clone()))
        .ok_or_else(|| BootstrapError::ConfigValidation {
            reason: String::from(
                "checkpoint_digest requis pour /resume-context (--checkpoint-digest, champ config checkpoint_digest ou journal checkpoint local)",
            ),
        })?;

    // CDX-UNL-005 : interroger et valider cryptographiquement `/resume-context` AVANT tout
    // `/claim-start`, `CreateRun` ou `StartRun` local sur `unleashd`.
    // En cas de refus (403 APPROVAL_DENIED_OR_REVOKED / MISSION_REVOKED), de conflit
    // (409 POD1_NOT_TERMINATED) ou de falsification du checkpoint, ZERO travail local n'est engagé.
    let mission_id = cfg.mission_id();
    let attempt_id = cfg.attempt_id();
    let resume_req = WorkerResumeContextRequest::new(
        mission_id,
        attempt_id,
        pod_uid.clone(),
        expected_checkpoint_digest.clone(),
    )?;
    let resume_idem = derive_v2_idempotency_key(
        "resume",
        mission_id,
        attempt_id,
        &[pod_uid.as_bytes(), expected_checkpoint_digest.as_bytes()],
    );
    let pre_retry_deadline = clock_now_secs().saturating_add(300);

    let resume_ctx = match fetch_resume_context_with_retry(
        &pre_http_client,
        &resume_idem,
        &resume_req,
        pre_retry_deadline,
        &options.bootstrap,
        &clock_now_secs,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(BootstrapError::AifmRejected {
            status: 403,
            ref code,
            ..
        }) if code == ERR_APPROVAL_DENIED_OR_REVOKED || code == ERR_MISSION_REVOKED => {
            let terminal_journal = PersistedResumeDispatchState {
                schema_version: String::from(SCHEMA_RESUME_JOURNAL_V2),
                mission_id: mission_id.hyphenated().to_string(),
                attempt_id: attempt_id.hyphenated().to_string(),
                pod_uid: pod_uid.clone(),
                checkpoint_digest: expected_checkpoint_digest.clone(),
                stage: ResumeDispatchStage::DeniedOrRevoked,
                terminal_publication: None,
                approval_request_id: saved_ckpt.as_ref().map(|c| c.approval_request_id.clone()),
                approval_id: None,
                previous_evaluation_id: saved_ckpt
                    .as_ref()
                    .map(|c| c.previous_evaluation_id.clone()),
                action_id: saved_ckpt.as_ref().map(|c| c.action_id.clone()),
                action_canonical_digest: saved_ckpt
                    .as_ref()
                    .map(|c| c.action_canonical_digest.clone()),
                connector_id: saved_ckpt.as_ref().and_then(|c| c.connector_id.clone()),
                tool_proxy_execution_nonce: None,
                tool_proxy_url: None,
                outcome: None,
                execution_id: None,
                replayed: None,
                reconcilable: None,
                rejection_code: Some(code.clone()),
                tenant_id: validated_for_origins
                    .trust
                    .tenant_id
                    .map(|id| id.hyphenated().to_string())
                    .or_else(|| saved_ckpt.as_ref().and_then(|c| c.tenant_id.clone())),
                data_workspace_id: validated_for_origins
                    .trust
                    .data_workspace_scope
                    .as_ref()
                    .map(DataWorkspaceScope::workspace_id_str)
                    .or_else(|| {
                        saved_ckpt
                            .as_ref()
                            .and_then(|c| c.data_workspace_id.clone())
                    }),
            };
            save_resume_dispatch_state(&resume_journal_path, &terminal_journal)?;

            let status_label = if code == ERR_MISSION_REVOKED {
                "mission_revoked"
            } else {
                "denied_or_revoked"
            };
            let revoked_base = saved_ckpt
                .as_ref()
                .and_then(|c| c.last_event_sequence)
                .unwrap_or(2);
            if let Ok(revoked_seq) = checked_next_event_sequence(revoked_base)
                && let Ok(end_event) = WorkerEventRequest::new(
                    mission_id,
                    attempt_id,
                    revoked_seq,
                    WorkerEventKind::RunRevoked,
                    saved_ckpt
                        .as_ref()
                        .map_or_else(|| String::from("approval_gate"), |c| c.step_id.clone()),
                    String::from(status_label),
                    100,
                    saved_ckpt.as_ref().map(|c| c.approval_request_id.clone()),
                    None,
                )
            {
                let ev_rev_idem = derive_v2_idempotency_key(
                    "event",
                    mission_id,
                    attempt_id,
                    &[pod_uid.as_bytes(), &revoked_seq.to_be_bytes()],
                );
                let _ = pre_http_client
                    .publish_event(&ev_rev_idem, &end_event)
                    .await;
            }

            let saved_action_id = saved_ckpt
                .as_ref()
                .and_then(|c| parse_canonical_uuid(&c.action_id).ok());
            return Ok(WorkerResumeOutcome {
                schema_version: String::from(SCHEMA_WORKER_RESUME_OUTCOME_V2),
                status: String::from(status_label),
                mission_id,
                attempt_id,
                pod_uid,
                claim_start: None,
                checkpoint_state: CheckpointState::WaitingHumanApproval,
                checkpoint_digest: expected_checkpoint_digest,
                approval_request_id: saved_ckpt.as_ref().map(|c| c.approval_request_id.clone()),
                approval_resolution: None,
                action_id: saved_action_id,
                action_canonical_digest: saved_ckpt
                    .as_ref()
                    .map(|c| c.action_canonical_digest.clone()),
                connector_id: saved_ckpt.as_ref().and_then(|c| c.connector_id.clone()),
                external_effects_executed: 0,
                outcome: None,
                execution_id: None,
                replayed: None,
                reconcilable: None,
                summary: None,
                rejection_code: Some(code.clone()),
            });
        }
        Err(err) => return Err(err),
    };

    if resume_ctx.checkpoint_state == CheckpointState::PausedRetryable {
        let raw = resume_ctx.validate_envelope()?;
        let parsed_raw = serde_json::from_slice::<serde_json::Value>(&raw).ok();
        let raw_tenant = parsed_raw
            .as_ref()
            .and_then(|v| v.get("tenant_id"))
            .and_then(serde_json::Value::as_str);
        let raw_ws = parsed_raw
            .as_ref()
            .and_then(|v| v.get("data_workspace_id"))
            .and_then(serde_json::Value::as_str);
        verify_checkpoint_workspace_and_tenant(
            validated_for_origins.trust.data_workspace_scope.as_ref(),
            validated_for_origins.trust.tenant_id,
            raw_tenant,
            raw_ws,
            "checkpoint PausedRetryable /resume-context",
        )?;
        let internal = Box::pin(run_worker_claim_start_internal(
            cfg,
            options.bootstrap,
            &clock_now_secs,
        ))
        .await?;
        let claim_start = internal.claim_outcome;
        let http_client = internal.http_client;
        let base_seq = saved_ckpt
            .as_ref()
            .and_then(|c| c.last_event_sequence)
            .or_else(|| {
                serde_json::from_slice::<serde_json::Value>(&raw)
                    .ok()
                    .and_then(|v| v.get("last_event_sequence")?.as_u64())
            })
            .unwrap_or(2);
        let resumed_seq = checked_next_event_sequence(base_seq)?;
        let done_seq = checked_next_event_sequence(resumed_seq)?;

        let resumed_event = WorkerEventRequest::new(
            claim_start.mission_id,
            claim_start.attempt_id,
            resumed_seq,
            WorkerEventKind::Resumed,
            String::from("resume_context"),
            String::from("resuming"),
            25,
            None,
            None,
        )?;
        let ev1_idem = derive_v2_idempotency_key(
            "event",
            claim_start.mission_id,
            claim_start.attempt_id,
            &[claim_start.claim_id.as_bytes(), &resumed_seq.to_be_bytes()],
        );
        let _ev1 = http_client.publish_event(&ev1_idem, &resumed_event).await?;

        let ev2_idem = derive_v2_idempotency_key(
            "event",
            claim_start.mission_id,
            claim_start.attempt_id,
            &[claim_start.claim_id.as_bytes(), &done_seq.to_be_bytes()],
        );
        let done_event = WorkerEventRequest::new(
            claim_start.mission_id,
            claim_start.attempt_id,
            done_seq,
            WorkerEventKind::StepCompleted,
            String::from("resume_context"),
            String::from("resumed_retryable"),
            100,
            None,
            None,
        )?;
        let _ev2 = http_client.publish_event(&ev2_idem, &done_event).await?;
        return Ok(WorkerResumeOutcome {
            schema_version: String::from(SCHEMA_WORKER_RESUME_OUTCOME_V2),
            status: String::from("resumed_retryable"),
            mission_id: claim_start.mission_id,
            attempt_id: claim_start.attempt_id,
            pod_uid,
            claim_start: Some(claim_start),
            checkpoint_state: CheckpointState::PausedRetryable,
            checkpoint_digest: resume_ctx.checkpoint_digest,
            approval_request_id: None,
            approval_resolution: None,
            action_id: None,
            action_canonical_digest: None,
            connector_id: None,
            external_effects_executed: 0,
            outcome: None,
            execution_id: None,
            replayed: None,
            reconcilable: None,
            summary: None,
            rejection_code: None,
        });
    }

    let blob = resume_ctx.validate_suspended_blob()?;
    verify_checkpoint_workspace_and_tenant(
        validated_for_origins.trust.data_workspace_scope.as_ref(),
        validated_for_origins.trust.tenant_id,
        blob.tenant_id.as_deref(),
        blob.data_workspace_id.as_deref(),
        "blob checkpoint /resume-context",
    )?;
    let approval_request_id = resume_ctx.approval_request_id.clone().ok_or_else(|| {
        BootstrapError::IntegrityViolation {
            reason: String::from("approval_request_id absent après validation resume-context"),
        }
    })?;
    let action_id_str =
        resume_ctx
            .action_id
            .clone()
            .ok_or_else(|| BootstrapError::IntegrityViolation {
                reason: String::from("action_id absent après validation resume-context"),
            })?;
    let action_canonical_digest = resume_ctx.action_canonical_digest.clone().ok_or_else(|| {
        BootstrapError::IntegrityViolation {
            reason: String::from("action_canonical_digest absent après validation resume-context"),
        }
    })?;
    let approval_receipt_digest = resume_ctx.approval_receipt_digest.clone().ok_or_else(|| {
        BootstrapError::IntegrityViolation {
            reason: String::from("approval_receipt_digest absent après validation resume-context"),
        }
    })?;
    let approval_resolution = resume_ctx.approval_resolution.clone().ok_or_else(|| {
        BootstrapError::IntegrityViolation {
            reason: String::from("approval_resolution absent après validation resume-context"),
        }
    })?;
    let nonce_str = resume_ctx
        .tool_proxy_execution_nonce
        .clone()
        .ok_or_else(|| BootstrapError::IntegrityViolation {
            reason: String::from(
                "tool_proxy_execution_nonce absent après validation resume-context",
            ),
        })?;

    if let Some(ref ckpt) = saved_ckpt
        && (ckpt.checkpoint_digest != resume_ctx.checkpoint_digest
            || ckpt.approval_request_id != approval_request_id
            || ckpt.action_id != action_id_str
            || ckpt.previous_evaluation_id != approval_resolution.previous_evaluation_id
            || ckpt.action_canonical_digest != action_canonical_digest
            || ckpt.data_workspace_id != blob.data_workspace_id
            || ckpt.tenant_id != blob.tenant_id)
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("resume-context diverge du checkpoint local persisté sur Pod 1"),
        });
    }

    let action_id = require_canonical_uuid(&action_id_str, "action_id")?;
    let nonce_uuid = require_canonical_uuid(&nonce_str, "tool_proxy_execution_nonce")?;
    let connector_id = resolve_sealed_connector_id(
        options.connector_id.as_deref(),
        blob.connector_id.as_deref(),
        saved_ckpt.as_ref().and_then(|c| c.connector_id.as_deref()),
    )?;

    let explicit_proxy_url = cli_proxy_override
        .or_else(|| cfg.tool_proxy_url().map(ToOwned::to_owned))
        .map(|u| validate_strict_https_endpoint_url(&u, "tool_proxy_url"))
        .transpose()?;

    let sanitized_payload = sanitize_empty_action_payload(blob.action_payload);
    validate_sanitized_action_payload(&sanitized_payload)?;

    // Checkpoint, approbation et paramètres Tool Proxy intégralement validés -> engager Pod 2.
    let internal = Box::pin(run_worker_claim_start_internal(
        cfg,
        options.bootstrap,
        &clock_now_secs,
    ))
    .await?;
    let internal_tenant_uuid = internal
        .tenant_id
        .as_deref()
        .and_then(|s| Uuid::parse_str(s).ok())
        .or(validated_for_origins.trust.tenant_id);
    verify_checkpoint_workspace_and_tenant(
        internal.data_workspace_scope.as_ref(),
        internal_tenant_uuid,
        blob.tenant_id.as_deref(),
        blob.data_workspace_id.as_deref(),
        "reprise Pod 2 post-claim-start",
    )?;
    let claim_start = internal.claim_outcome;
    let http_client = internal.http_client;

    let proxy_req = ToolProxyExecuteRequest::new(
        claim_start.mission_id,
        claim_start.attempt_id,
        pod_uid.clone(),
        action_id,
        nonce_uuid,
        approval_receipt_digest,
        connector_id.clone(),
        sanitized_payload,
    )?;
    let proxy_idem = derive_v2_idempotency_key(
        "tpx",
        claim_start.mission_id,
        claim_start.attempt_id,
        &[
            claim_start.claim_id.as_bytes(),
            action_id.as_bytes(),
            nonce_uuid.as_bytes(),
        ],
    );

    let base_seq = blob
        .last_event_sequence
        .or_else(|| saved_ckpt.as_ref().and_then(|c| c.last_event_sequence))
        .unwrap_or(2);
    let resumed_seq = checked_next_event_sequence(base_seq)?;
    let done_seq = checked_next_event_sequence(resumed_seq)?;
    let resumed_event = WorkerEventRequest::new(
        claim_start.mission_id,
        claim_start.attempt_id,
        resumed_seq,
        WorkerEventKind::Resumed,
        String::from("resume_context"),
        String::from("resuming"),
        25,
        None,
        None,
    )?;
    let ev1_idem = derive_v2_idempotency_key(
        "event",
        claim_start.mission_id,
        claim_start.attempt_id,
        &[claim_start.claim_id.as_bytes(), &resumed_seq.to_be_bytes()],
    );
    let _ev1 = http_client.publish_event(&ev1_idem, &resumed_event).await?;

    // Écrire le marqueur Dispatching AVANT tout envoi réseau vers Tool Proxy C15 (at-most-once strict).
    let mut dispatch_state = PersistedResumeDispatchState {
        schema_version: String::from(SCHEMA_RESUME_JOURNAL_V2),
        mission_id: claim_start.mission_id.hyphenated().to_string(),
        attempt_id: claim_start.attempt_id.hyphenated().to_string(),
        pod_uid: pod_uid.clone(),
        checkpoint_digest: resume_ctx.checkpoint_digest.clone(),
        stage: ResumeDispatchStage::Dispatching,
        terminal_publication: None,
        approval_request_id: Some(approval_request_id.clone()),
        approval_id: Some(approval_resolution.approval_id.clone()),
        previous_evaluation_id: Some(approval_resolution.previous_evaluation_id.clone()),
        action_id: Some(action_id_str.clone()),
        action_canonical_digest: Some(action_canonical_digest.clone()),
        connector_id: Some(connector_id.clone()),
        tool_proxy_execution_nonce: Some(nonce_str.clone()),
        tool_proxy_url: explicit_proxy_url.clone(),
        outcome: None,
        execution_id: None,
        replayed: None,
        reconcilable: None,
        rejection_code: None,
        tenant_id: internal
            .tenant_id
            .clone()
            .or_else(|| blob.tenant_id.clone()),
        data_workspace_id: internal
            .data_workspace_scope
            .as_ref()
            .map(DataWorkspaceScope::workspace_id_str)
            .or_else(|| blob.data_workspace_id.clone()),
    };
    save_resume_dispatch_state(&resume_journal_path, &dispatch_state)?;

    let proxy_call = match explicit_proxy_url.as_deref() {
        Some(url) => {
            http_client
                .execute_tool_proxy_once_at(url, &proxy_idem, &proxy_req)
                .await
        }
        None => {
            http_client
                .execute_tool_proxy_once(&proxy_idem, &proxy_req)
                .await
        }
    };

    let proxy_resp = match proxy_call {
        Ok(resp) => resp,
        Err(err) => {
            dispatch_state.stage = ResumeDispatchStage::Unknown;
            let _ = save_resume_dispatch_state(&resume_journal_path, &dispatch_state);
            return Err(match err {
                BootstrapError::HttpTransport { reason, .. } => {
                    BootstrapError::UncertainStartState {
                        stage: ResumeDispatchStage::Unknown.as_str().to_owned(),
                        reason: format!(
                            "perte de réponse ou timeout après envoi vers Tool Proxy C15 ({reason}) ; issue inconnue sans retry"
                        ),
                    }
                }
                other => other,
            });
        }
    };

    dispatch_state.outcome = Some(proxy_resp.outcome);
    dispatch_state.execution_id = Some(proxy_resp.execution_id.clone());
    dispatch_state.replayed = Some(proxy_resp.replayed);
    dispatch_state.reconcilable = Some(proxy_resp.reconcilable);

    let (status_str, external_effects_executed) = match proxy_resp.outcome {
        ToolExecutionOutcome::Unknown => {
            dispatch_state.stage = ResumeDispatchStage::Unknown;
            save_resume_dispatch_state(&resume_journal_path, &dispatch_state)?;
            return Err(BootstrapError::UncertainStartState {
                stage: ResumeDispatchStage::Unknown.as_str().to_owned(),
                reason: format!(
                    "Tool Proxy C15 retourne outcome=UNKNOWN (execution_id={}, reconcilable={}) ; jamais considéré comme succès ni réessayé (INV-035)",
                    proxy_resp.execution_id, proxy_resp.reconcilable
                ),
            });
        }
        ToolExecutionOutcome::Executed => {
            dispatch_state.stage = ResumeDispatchStage::Executed;
            ("executed", 1_u64)
        }
        ToolExecutionOutcome::NotExecuted => {
            dispatch_state.stage = ResumeDispatchStage::NotExecuted;
            ("not_executed", 0_u64)
        }
    };
    let done_event = resume_terminal_event(
        claim_start.mission_id,
        claim_start.attempt_id,
        done_seq,
        blob.step_id,
        status_str,
        external_effects_executed,
    )
    .inspect_err(|_| {
        let _ = save_resume_dispatch_state(&resume_journal_path, &dispatch_state);
    })?;
    let ev2_idem = derive_v2_idempotency_key(
        "event",
        claim_start.mission_id,
        claim_start.attempt_id,
        &[claim_start.claim_id.as_bytes(), &done_seq.to_be_bytes()],
    );
    dispatch_state.terminal_publication = Some((ev2_idem.clone(), done_event.clone()));
    save_resume_dispatch_state(&resume_journal_path, &dispatch_state)?;
    http_client.publish_event(&ev2_idem, &done_event).await?;
    dispatch_state.terminal_publication = None;
    save_resume_dispatch_state(&resume_journal_path, &dispatch_state)?;

    Ok(WorkerResumeOutcome {
        schema_version: String::from(SCHEMA_WORKER_RESUME_OUTCOME_V2),
        status: String::from(status_str),
        mission_id: claim_start.mission_id,
        attempt_id: claim_start.attempt_id,
        pod_uid,
        claim_start: Some(claim_start),
        checkpoint_state: CheckpointState::WaitingHumanApproval,
        checkpoint_digest: resume_ctx.checkpoint_digest,
        approval_request_id: Some(approval_request_id),
        approval_resolution: Some(approval_resolution),
        action_id: Some(action_id),
        action_canonical_digest: Some(action_canonical_digest),
        connector_id: Some(connector_id),
        external_effects_executed,
        outcome: Some(proxy_resp.outcome),
        execution_id: Some(proxy_resp.execution_id),
        replayed: Some(proxy_resp.replayed),
        reconcilable: Some(proxy_resp.reconcilable),
        summary: Some(proxy_resp.summary),
        rejection_code: None,
    })
}

async fn save_checkpoint_with_retry(
    client: &AifmHttpClient,
    idempotency_key: &str,
    req: &WorkerCheckpointRequest,
    expires_at: i64,
    options: &BootstrapOptions,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<WorkerCheckpointReceipt, BootstrapError> {
    let correlation_id = Uuid::new_v4();
    let mut attempt: u32 = 0;
    loop {
        attempt = attempt.saturating_add(1);
        match client
            .save_checkpoint_attempt_with_correlation(idempotency_key, correlation_id, req)
            .await?
        {
            EndpointOutcome::Ok(receipt) => return Ok(receipt),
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
                        operation: "/checkpoint",
                    },
                    Some(expires_at),
                    options,
                    clock_now_secs,
                )
                .await?;
            }
        }
    }
}

async fn fetch_resume_context_with_retry(
    client: &AifmHttpClient,
    idempotency_key: &str,
    req: &WorkerResumeContextRequest,
    expires_at: i64,
    options: &BootstrapOptions,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<WorkerResumeContext, BootstrapError> {
    let correlation_id = Uuid::new_v4();
    let mut attempt: u32 = 0;
    loop {
        attempt = attempt.saturating_add(1);
        match client
            .fetch_resume_context_attempt_with_correlation(idempotency_key, correlation_id, req)
            .await?
        {
            EndpointOutcome::Ok(ctx) => return Ok(ctx),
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
                        operation: "/resume-context",
                    },
                    Some(expires_at),
                    options,
                    clock_now_secs,
                )
                .await?;
            }
        }
    }
}

/// Formate un résumé humain concis pour `worker run` v2 (zéro secret affiché).
#[must_use]
pub fn format_worker_v2_human_summary(outcome: &WorkerV2Outcome) -> String {
    let mut out = String::new();
    match outcome {
        WorkerV2Outcome::Completed(report) => {
            let _ = writeln!(
                out,
                "AIFM worker v2 completed: mission={} attempt={} kind={} artifacts={} recovered={}",
                report.mission_id,
                report.attempt_id,
                report.mission_kind,
                report.artifacts.len(),
                report.recovered_artifacts,
            );
        }
        WorkerV2Outcome::WaitingHumanApproval(suspend) => {
            let _ = writeln!(
                out,
                "AIFM worker v2 waiting_human_approval: mission={} attempt={} checkpoint_id={} approval_request_id={} action_id={} checkpoint_digest={}",
                suspend.mission_id,
                suspend.attempt_id,
                suspend.checkpoint_id,
                suspend.approval_request_id,
                suspend.action_id,
                suspend.checkpoint_digest,
            );
        }
    }
    out
}

/// Formate un résumé humain concis pour `worker resume` Pod 2 (zéro secret affiché).
#[must_use]
pub fn format_worker_resume_human_summary(outcome: &WorkerResumeOutcome) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "AIFM worker resume {}: mission={} attempt={} pod_uid={} approval_request_id={} external_effects={}",
        outcome.status,
        outcome.mission_id,
        outcome.attempt_id,
        outcome.pod_uid,
        outcome.approval_request_id.as_deref().unwrap_or("none"),
        outcome.external_effects_executed,
    );
    out
}

fn extract_origin_from_https_url(
    url: &str,
    field_name: &'static str,
) -> Result<String, BootstrapError> {
    let parsed = reqwest::Url::parse(url).map_err(|err| BootstrapError::ConfigValidation {
        reason: format!("{field_name} invalide : {err}"),
    })?;
    let host = parsed
        .host_str()
        .ok_or_else(|| BootstrapError::ConfigValidation {
            reason: format!("{field_name} sans hôte"),
        })?;
    let raw_origin = match parsed.port() {
        Some(port) => format!("https://{host}:{port}"),
        None => format!("https://{host}"),
    };
    normalize_strict_https_origin(&raw_origin, field_name)
}

/// Options d'exécution du relais LLM Zero-Secret C14 (`unleash worker llm-relay`, `AUD-UNL-009`).
#[derive(Debug, Clone)]
pub struct WorkerLlmRelayOptions {
    /// Identifiant d'étape fermé (`^[a-zA-Z0-9._:-]{1,64}$`).
    pub step_id: String,
    /// Capacité demandée (`generate`, `embed`, `rerank`, `judge_jev`).
    pub capability: LlmRelayCapability,
    /// Prompt texte à relayer au moteur C14 (1..=32 768 octets UTF-8).
    pub prompt: String,
    /// Documents optionnels (pour `rerank`/`embed`).
    pub documents: Option<Vec<String>>,
    /// Plafond optionnel de jetons de sortie (`1..=8192`).
    pub max_output_tokens: Option<u32>,
    /// Fournisseur optionnel ciblé par le relais C14.
    pub provider_id: Option<String>,
}

/// Sortie structurée de `unleash worker llm-relay` (`AUD-UNL-009`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerLlmRelayOutcome {
    /// Version de schéma (`unleash.aifm-worker-llm-relay-outcome.v2`).
    pub schema_version: String,
    /// UUID de mission.
    pub mission_id: Uuid,
    /// UUID de tentative.
    pub attempt_id: Uuid,
    /// Identifiant d'étape relayée.
    pub step_id: String,
    /// Capacité exécutée.
    pub capability: LlmRelayCapability,
    /// Réponse vérifiée par `X-AIFM-Receipt-SHA256` retournée par C12/C14.
    pub response: WorkerLlmRelayResponse,
}

/// Exécute un appel relais LLM Zero-Secret C14 (`POST /internal/v1/worker-missions/llm-relay`)
/// sur le chemin produit `unleash worker llm-relay` (`AUD-UNL-009`).
///
/// Refuse fail-closed **avant tout appel réseau** si `allow_external=false` ou si la politique
/// modèle du worker est `forbidden` ou `local_only`.
///
/// # Errors
/// Retourne [`BootstrapError::ConfigValidation`] sur interdiction souveraine, ou [`BootstrapError`]
/// en cas d'échec de validation, de transport ou d'intégrité de reçu.
pub async fn run_worker_llm_relay(
    cfg: &WorkerBootstrapConfig,
    options: WorkerLlmRelayOptions,
) -> Result<WorkerLlmRelayOutcome, BootstrapError> {
    if !cfg.allow_external()
        || matches!(
            cfg.model_policy(),
            Some(WorkerModelPolicy::Forbidden | WorkerModelPolicy::LocalOnly)
        )
    {
        return Err(BootstrapError::ConfigValidation {
            reason: String::from(
                "relais LLM externe /llm-relay interdit par la politique worker (allow_external=false ou local_only/forbidden)",
            ),
        });
    }
    validate_step_identifier(&options.step_id, "step_id")?;
    let (validated, material) = cfg.validate_and_load()?;
    // OPUS-180 : si un état bootstrap persisté existe déjà pour cette tentative, honorer la
    // politique du manifeste (fail-closed si `allow_external` omis ou `false`, ou `local_only`/`forbidden`).
    if let Some(state_path) = cfg.state_file_path()
        && let Some(persisted) = load_bootstrap_state(
            state_path,
            validated.mission.mission_id,
            validated.mission.attempt_id,
        )?
    {
        let merged_policy = merge_model_policy(
            validated.trust.model_policy,
            persisted.manifest_model_policy,
        );
        if !resolve_effective_allow_external(
            validated.trust.allow_external,
            persisted.manifest_allow_external,
            merged_policy,
        ) {
            return Err(BootstrapError::ConfigValidation {
                reason: String::from(
                    "relais LLM externe /llm-relay interdit par le manifeste persisté (allow_external absent/false ou local_only/forbidden)",
                ),
            });
        }
    }
    let http_client = AifmHttpClient::new(&validated.trust, &material)?;
    drop(material);
    let idem_key = derive_v2_idempotency_key(
        "llm",
        validated.mission.mission_id,
        validated.mission.attempt_id,
        &[options.step_id.as_bytes()],
    );
    let req = WorkerLlmRelayRequest::new(
        validated.mission.mission_id,
        validated.mission.attempt_id,
        options.step_id.clone(),
        options.capability,
        options.prompt,
        options.documents,
        options.max_output_tokens,
        options.provider_id,
        true,
    )
    .map_err(|err| BootstrapError::IntegrityViolation {
        reason: err.to_string(),
    })?;
    let response = http_client.relay_llm(&idem_key, &req).await?;
    Ok(WorkerLlmRelayOutcome {
        schema_version: String::from(SCHEMA_WORKER_LLM_RELAY_OUTCOME_V2),
        mission_id: validated.mission.mission_id,
        attempt_id: validated.mission.attempt_id,
        step_id: options.step_id,
        capability: options.capability,
        response,
    })
}

/// Formate un résumé humain concis pour `unleash worker llm-relay` (zéro secret affiché).
#[must_use]
pub fn format_worker_llm_relay_human_summary(outcome: &WorkerLlmRelayOutcome) -> String {
    format!(
        "AIFM worker llm-relay ok: mission={} attempt={} step={} receipt={} accounting={:?} egress={:?}\n",
        outcome.mission_id,
        outcome.attempt_id,
        outcome.step_id,
        outcome.response.receipt_id,
        outcome.response.accounting_status,
        outcome.response.egress_class,
    )
}

/// Options d'exécution d'un shard batch ADR-26 (`unleash worker batch`, `AUD-UNL-011`).
#[derive(Debug, Clone)]
pub struct WorkerBatchOptions {
    /// UUID canonique du shard à consommer via `/shard-context`.
    pub shard_id: Uuid,
    /// Identifiant `pod_uid` optionnel (`^[A-Za-z0-9._:-]{8,128}$`).
    pub pod_uid: Option<String>,
    /// Index local optionnel. Une avance sur le curseur de C12 exige une réconciliation.
    pub resume_after_index: Option<u32>,
}

/// Sortie structurée de `unleash worker batch` (`AUD-UNL-011` / `ADR-26`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerBatchOutcome {
    /// Version de schéma (`unleash.aifm-worker-batch-outcome.v2`).
    pub schema_version: String,
    /// UUID de mission.
    pub mission_id: Uuid,
    /// UUID de tentative.
    pub attempt_id: Uuid,
    /// UUID du shard traité.
    pub shard_id: Uuid,
    /// Identifiant `pod_uid` du worker.
    pub pod_uid: String,
    /// Index de reprise effectif appliqué (items `<= resume_after_index` ignorés at-most-once).
    pub effective_resume_after_index: Option<u32>,
    /// Nombre d'items effectivement commités via `/item-commit` lors de cette passe.
    pub committed_items: usize,
    /// Rapport consolidé transmis à `/batch-report`.
    pub report: BatchShardReport,
    /// Reçu vérifié retourné par `/batch-report`.
    pub receipt: WorkerBatchReportReceipt,
}

fn shard_resume_cursor(
    committed: Option<u32>,
    local: Option<u32>,
) -> Result<Option<u32>, BootstrapError> {
    if local > committed {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("curseur local en avance sur C12, réconciliation requise"),
        });
    }
    Ok(committed)
}

// T-F018-001 / ADR-26 : seul C12 confirme l’index commité.
#[test]
fn adr26_m37_resume_never_skips_an_uncommitted_item() {
    for (committed, local) in [(None, 0), (Some(0), 1)] {
        assert!(matches!(
            shard_resume_cursor(committed, Some(local)),
            Err(BootstrapError::IntegrityViolation { .. })
        ));
    }
    for local in [None, Some(0), Some(1)] {
        assert_eq!(shard_resume_cursor(Some(1), local).unwrap(), Some(1));
    }
    assert_eq!(shard_resume_cursor(None, None).unwrap(), None);
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShardCheckpoint {
    last_committed_index: u32,
    breaker: crate::v2::BatchCircuitBreakerState,
}

fn validate_breaker_counters_for_index(
    index: u32,
    state: crate::v2::BatchCircuitBreakerState,
) -> Result<crate::v2::BatchCircuitBreakerState, BootstrapError> {
    let committed = index.saturating_add(1);
    if state.hard_failures <= state.executed_samples
        && (state.executed_samples == committed
            || (state.tripped && (1..committed).contains(&state.executed_samples)))
    {
        return Ok(state);
    }
    Err(BootstrapError::IntegrityViolation {
        reason: String::from("compteurs du coupe-circuit incohérents"),
    })
}

#[cfg(test)]
fn load_shard_breaker(
    path: &Path,
    cursor: Option<u32>,
) -> Result<crate::v2::BatchCircuitBreakerState, BootstrapError> {
    resolve_shard_breaker(path, cursor, None)
}

fn resolve_shard_breaker(
    path: &Path,
    cursor: Option<u32>,
    remote: Option<&crate::v2::ShardCircuitBreakerResumeState>,
) -> Result<crate::v2::BatchCircuitBreakerState, BootstrapError> {
    let checkpoint = crate::journal::read_verified_private_state_file(path)?
        .map(|raw| serde_json::from_str::<ShardCheckpoint>(&raw))
        .transpose()
        .map_err(|err| BootstrapError::IntegrityViolation {
            reason: format!("état coupe-circuit shard corrompu : {err}"),
        })?;
    match (cursor, remote, checkpoint) {
        (None, None, None) => Ok(crate::v2::BatchCircuitBreakerState::default()),
        (Some(index), Some(c12), local) if c12.last_committed_index == index => {
            let state = validate_breaker_counters_for_index(
                index,
                crate::v2::BatchCircuitBreakerState {
                    executed_samples: c12.executed_samples,
                    hard_failures: c12.hard_failures,
                    tripped: c12.tripped,
                },
            )?;
            if let Some(saved) = local
                && (saved.last_committed_index != index || saved.breaker != state)
            {
                return Err(BootstrapError::IntegrityViolation {
                    reason: String::from(
                        "coupe-circuit local divergent de l'état durable C12, réconciliation requise",
                    ),
                });
            }
            Ok(state)
        }
        (Some(index), None, Some(saved)) if saved.last_committed_index == index => {
            validate_breaker_counters_for_index(index, saved.breaker)
        }
        _ => Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "coupe-circuit absent ou désaligné avec C12, réconciliation requise",
            ),
        }),
    }
}

#[test]
fn adr26_m46_hyp_unl_014_durable_c12_breaker_recovers_after_pod_loss() {
    let dir = tempfile::tempdir().unwrap();
    let missing_local = dir.path().join("absent-after-pod-loss.json");
    let c12_state = crate::v2::ShardCircuitBreakerResumeState {
        last_committed_index: 14,
        executed_samples: 10,
        hard_failures: 8,
        tripped: true,
    };
    let restored = resolve_shard_breaker(&missing_local, Some(14), Some(&c12_state)).unwrap();
    assert_eq!(restored.executed_samples, 10);
    assert_eq!(restored.hard_failures, 8);
    assert!(restored.tripped);

    // Mismatched cursor or absent resume cursor must fail closed.
    assert!(resolve_shard_breaker(&missing_local, Some(15), Some(&c12_state)).is_err());
    assert!(resolve_shard_breaker(&missing_local, None, Some(&c12_state)).is_err());

    // Local file contradicting C12 must fail closed; matching local file succeeds.
    let receipt = WorkerItemCommitReceipt {
        schema_version: crate::v2::SCHEMA_ITEM_COMMIT_RECEIPT_V2.into(),
        correlation_id: Uuid::new_v4().to_string(),
        shard_id: Uuid::new_v4().to_string(),
        item_index: 14,
        last_committed_index: 14,
    };
    checkpoint_shard_commit(&receipt, &missing_local, &restored).unwrap();
    assert_eq!(
        resolve_shard_breaker(&missing_local, Some(14), Some(&c12_state)).unwrap(),
        restored
    );
    let diverging = crate::v2::ShardCircuitBreakerResumeState {
        hard_failures: 7,
        ..c12_state
    };
    assert!(resolve_shard_breaker(&missing_local, Some(14), Some(&diverging)).is_err());
}

#[test]
fn t_adr25_m46_hyp_unl_050_extracts_exact_dag_action_counts_distinct_from_callback() {
    let replay_run = json!({
        "state": "completed",
        "replay_actions": [
            { "action_id": "a1", "state": "observed_success" },
            { "action_id": "a2", "state": "observed_success" },
            { "action_id": "a3", "state": "failed" }
        ],
        "steps": [{ "step_id": "s1", "state": "succeeded" }]
    });
    assert_eq!(extract_observed_dag_action_counts(&replay_run), (2, 3));

    let step_only_run = json!({
        "state": "completed",
        "steps": [
            { "step_id": "s1", "state": "succeeded" },
            { "step_id": "s2", "state": "completed" }
        ]
    });
    assert_eq!(extract_observed_dag_action_counts(&step_only_run), (2, 2));
    assert_eq!(
        extract_observed_dag_action_counts(&json!({ "state": "completed" })),
        (0, 0)
    );
}

// T-F018-001, T-F018-010 / ADR-26 : perte du disque local ou reçu plus récent.
#[test]
fn adr26_m37_resume_requires_breaker_for_the_committed_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cb.json");
    let fresh = load_shard_breaker(&path, None).unwrap();
    assert_eq!(fresh.executed_samples, 0);
    assert!(load_shard_breaker(&path, Some(0)).is_err());
    let state = crate::v2::BatchCircuitBreakerState {
        executed_samples: 1,
        hard_failures: 1,
        tripped: true,
    };
    let receipt = WorkerItemCommitReceipt {
        schema_version: crate::v2::SCHEMA_ITEM_COMMIT_RECEIPT_V2.into(),
        correlation_id: Uuid::new_v4().to_string(),
        shard_id: Uuid::new_v4().to_string(),
        item_index: 0,
        last_committed_index: 0,
    };
    checkpoint_shard_commit(&receipt, &path, &state).unwrap();
    assert_eq!(load_shard_breaker(&path, Some(0)).unwrap(), state);
    assert!(load_shard_breaker(&path, Some(1)).is_err());
    assert!(load_shard_breaker(&path, None).is_err());
    let skipped = WorkerItemCommitReceipt {
        item_index: 1,
        last_committed_index: 1,
        ..receipt
    };
    checkpoint_shard_commit(&skipped, &path, &state).unwrap();
    assert_eq!(load_shard_breaker(&path, Some(1)).unwrap(), state);
    let inconsistent = crate::v2::BatchCircuitBreakerState {
        tripped: false,
        ..state
    };
    checkpoint_shard_commit(&skipped, &path, &inconsistent).unwrap();
    assert!(load_shard_breaker(&path, Some(1)).is_err());
    std::fs::write(&path, b"{").unwrap();
    assert!(load_shard_breaker(&path, Some(1)).is_err());
}

fn checkpoint_shard_commit(
    receipt: &WorkerItemCommitReceipt,
    path: &Path,
    cb_state: &crate::v2::BatchCircuitBreakerState,
) -> Result<u32, BootstrapError> {
    if receipt.last_committed_index != receipt.item_index {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "curseur C12 {} divergent de l’item séquentiel {}. Réconciliation requise avant reprise",
                receipt.last_committed_index, receipt.item_index
            ),
        });
    }
    let checkpoint = ShardCheckpoint {
        last_committed_index: receipt.last_committed_index,
        breaker: *cb_state,
    };
    crate::journal::save_private_json_state(path, &checkpoint, "coupe-circuit du shard")?;
    Ok(receipt.last_committed_index)
}

#[test]
fn adr26_m16_sequential_pass_stops_when_c12_is_ahead() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::v2::BatchCircuitBreakerState::default();
    for last in [1, 3, 999] {
        let path = dir.path().join(format!("{last}.json"));
        let wire = serde_json::to_vec(&json!({
            "schema_version": crate::v2::SCHEMA_ITEM_COMMIT_RECEIPT_V2,
            "correlation_id": "11111111-1111-4111-8111-111111111111",
            "shard_id": "22222222-2222-4222-8222-222222222222",
            "item_index": 1, "last_committed_index": last,
        }))
        .unwrap();
        let receipt = crate::v2::decode_item_commit_receipt_strict(&wire).unwrap();
        assert_eq!(
            checkpoint_shard_commit(&receipt, &path, &state).is_ok(),
            last == 1,
            "last={last}"
        );
        assert_eq!(path.exists(), last == 1);
    }
}

#[test]
fn adr26_m16_checkpoint_requires_durable_breaker_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cb.json");
    let receipt = crate::v2::decode_item_commit_receipt_strict(
        &serde_json::to_vec(&json!({
            "schema_version": crate::v2::SCHEMA_ITEM_COMMIT_RECEIPT_V2,
            "correlation_id": "11111111-1111-4111-8111-111111111111",
            "shard_id": "22222222-2222-4222-8222-222222222222",
            "item_index": 9, "last_committed_index": 9,
        }))
        .unwrap(),
    )
    .unwrap();
    let state = crate::v2::BatchCircuitBreakerState {
        executed_samples: 10,
        hard_failures: 10,
        tripped: true,
    };
    std::fs::create_dir(&path).unwrap();
    assert!(checkpoint_shard_commit(&receipt, &path, &state).is_err());
    std::fs::remove_dir(&path).unwrap();
    assert_eq!(checkpoint_shard_commit(&receipt, &path, &state).unwrap(), 9);
    let restored = load_shard_breaker(&path, Some(9)).unwrap();
    assert_eq!(restored, state);
}

/// Orchestre le pipeline complet `ADR-26` sur les 3 routes mTLS `worker-missions.v2` :
/// 1. `POST /internal/v1/worker-missions/shard-context` ;
/// 2. exécution item par item strictement après `resume_after_index` (avec coupe-circuit et
///    interdiction de réessayer `OutcomeUnknown`) + `POST /internal/v1/worker-missions/item-commit` ;
/// 3. `POST /internal/v1/worker-missions/batch-report` avec vérification `X-AIFM-Receipt-SHA256`.
///
/// Une erreur de l’exécuteur interrompt le lot avant le commit de l’item concerné.
/// Les issues métier, y compris les effets incertains, sont des dispositions explicites.
///
/// # Errors
/// Retourne [`BootstrapError`] si la configuration, le shard, un commit d'item ou le rapport final
/// échoue ou viole un invariant contractuel.
#[expect(
    clippy::too_many_lines,
    reason = "Orchestration séquentielle ADR-26 (shard-context -> item-commit idempotent + circuit-breaker -> batch-report)"
)]
pub async fn run_worker_batch_shard<F, C>(
    cfg: &WorkerBootstrapConfig,
    options: WorkerBatchOptions,
    mut item_executor: F,
    clock_unix_secs: C,
) -> Result<WorkerBatchOutcome, BootstrapError>
where
    F: FnMut(&BatchShardItem) -> Result<ItemDisposition, BootstrapError>,
    C: Fn() -> i64,
{
    let (validated, material) = cfg.validate_and_load()?;
    let pod_uid = options
        .pod_uid
        .clone()
        .or_else(|| cfg.pod_uid().map(ToOwned::to_owned))
        .unwrap_or_else(|| format!("pod-{}", validated.mission.attempt_id.hyphenated()));
    validate_pod_uid(&pod_uid, "pod_uid")?;

    let http_client = AifmHttpClient::new(&validated.trust, &material)?;
    drop(material);

    let batch_state_dir = cfg
        .state_file_path()
        .and_then(Path::parent)
        .unwrap_or_else(|| cfg.rendezvous_dir());
    let envelope_path = batch_state_dir.join(format!(
        "shard-report-envelope-{}-{}-{}.json",
        validated.mission.mission_id.hyphenated(),
        validated.mission.attempt_id.hyphenated(),
        options.shard_id.hyphenated()
    ));

    // ASTRA-030 (reprise avec disque) : si une enveloppe canonique exacte a déjà été persistée
    // avant l'envoi /batch-report pour cette (mission_id, attempt_id, shard_id), ne jamais
    // réexécuter d'items ni recalculer les horodatages : resoumettre exactement les mêmes octets
    // et la même clé d'idempotence, puis supprimer l'enveloppe seulement après vérification du reçu.
    if let Some((envelope, canonical_bytes, persisted_req)) = load_pending_batch_report_envelope(
        &envelope_path,
        validated.mission.mission_id,
        validated.mission.attempt_id,
        options.shard_id,
    )? {
        let receipt = http_client
            .submit_batch_report_raw_bytes(
                &envelope.idempotency_key,
                &envelope.shard_id,
                &envelope.report_sha256,
                canonical_bytes,
            )
            .await?;
        remove_pending_batch_report_envelope(&envelope_path)?;
        return Ok(WorkerBatchOutcome {
            schema_version: String::from(SCHEMA_WORKER_BATCH_OUTCOME_V2),
            mission_id: validated.mission.mission_id,
            attempt_id: validated.mission.attempt_id,
            shard_id: options.shard_id,
            pod_uid,
            effective_resume_after_index: envelope.effective_resume_after_index,
            committed_items: envelope.committed_items,
            report: persisted_req.report,
            receipt,
        });
    }

    let shard_req = WorkerShardContextRequest::new(
        validated.mission.mission_id,
        validated.mission.attempt_id,
        options.shard_id,
        pod_uid.clone(),
    )?;
    let shard_idem = derive_v2_idempotency_key(
        "shard-ctx",
        validated.mission.mission_id,
        validated.mission.attempt_id,
        &[options.shard_id.as_bytes()],
    );
    let shard_ctx = http_client
        .fetch_shard_context(&shard_idem, &shard_req)
        .await?;

    let effective_resume =
        shard_resume_cursor(shard_ctx.resume_after_index, options.resume_after_index)?;

    let spec = &shard_ctx.shard;
    let total_items =
        u32::try_from(spec.items.len()).map_err(|_| BootstrapError::IntegrityViolation {
            reason: String::from("taille de shard hors u32"),
        })?;
    if let Some(resume_idx) = effective_resume
        && resume_idx >= total_items
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "resume_after_index ({resume_idx}) hors bornes pour un shard de {total_items} item(s)"
            ),
        });
    }

    let cb_state_path = batch_state_dir.join(format!(
        "shard-cb-{}-{}.json",
        validated.mission.mission_id.hyphenated(),
        options.shard_id.hyphenated()
    ));
    let mut cb_state = resolve_shard_breaker(
        &cb_state_path,
        effective_resume,
        shard_ctx.circuit_breaker_state.as_ref(),
    )?;
    if cb_state.is_open_for(spec) {
        cb_state.tripped = true;
    }

    let mut outcomes: Vec<BatchItemOutcome> = Vec::with_capacity(spec.items.len());
    let mut succeeded_count: u32 = 0;
    let mut retryable_count: u32 = 0;
    let mut failed_dlq_count: u32 = 0;
    let mut outcome_unknown_count: u32 = 0;
    let mut skipped_circuit_open_count: u32 = 0;
    let mut last_committed_index = effective_resume;
    let mut committed_items = 0_usize;

    for item in &spec.items {
        if let Some(resume_idx) = effective_resume
            && item.item_index <= resume_idx
        {
            continue;
        }
        let observed_at = clock_unix_secs();
        let disposition = if cb_state.tripped {
            skipped_circuit_open_count = skipped_circuit_open_count.saturating_add(1);
            ItemDisposition::SkippedCircuitOpen
        } else {
            let disp = item_executor(item)?;
            disp.validate_executor_outcome()?;
            match &disp {
                ItemDisposition::Succeeded { .. } => {
                    succeeded_count = succeeded_count.saturating_add(1);
                }
                ItemDisposition::RetryableError { .. } => {
                    retryable_count = retryable_count.saturating_add(1);
                }
                ItemDisposition::FailedDlq { .. } => {
                    failed_dlq_count = failed_dlq_count.saturating_add(1);
                }
                ItemDisposition::OutcomeUnknown { .. } => {
                    outcome_unknown_count = outcome_unknown_count.saturating_add(1);
                }
                ItemDisposition::SkippedCircuitOpen => {}
            }
            cb_state.record_executed(&disp, spec);
            disp
        };

        let item_outcome = BatchItemOutcome {
            item_index: item.item_index,
            event_id: item.trigger.event_id.clone(),
            ordering_key: item.trigger.ordering_key.clone(),
            disposition,
            observed_at_unix_secs: observed_at,
        };
        let commit_req = WorkerItemCommitRequest::new(
            validated.mission.mission_id,
            validated.mission.attempt_id,
            options.shard_id,
            pod_uid.clone(),
            item_outcome.clone(),
        )?;
        let commit_idem = derive_v2_idempotency_key(
            "item-commit",
            validated.mission.mission_id,
            validated.mission.attempt_id,
            &[options.shard_id.as_bytes(), &item.item_index.to_be_bytes()],
        );
        let commit_rcpt = http_client
            .commit_shard_item(&commit_idem, &commit_req)
            .await?;
        last_committed_index = Some(checkpoint_shard_commit(
            &commit_rcpt,
            &cb_state_path,
            &cb_state,
        )?);
        committed_items = committed_items.saturating_add(1);
        outcomes.push(item_outcome);
    }

    let report = BatchShardReport {
        shard_id: spec.shard_id.clone(),
        mission_id: validated.mission.mission_id.hyphenated().to_string(),
        attempt_id: validated.mission.attempt_id.hyphenated().to_string(),
        tenant_id: spec.tenant_id.clone(),
        workflow: spec.workflow.clone(),
        workflow_revision: spec.workflow_revision,
        succeeded_count,
        retryable_count,
        failed_dlq_count,
        outcome_unknown_count,
        skipped_circuit_open_count,
        circuit_breaker_tripped: cb_state.tripped,
        last_committed_index,
        items: outcomes,
    };
    let report_req = WorkerBatchReportRequest::from_report(report.clone())?;
    report_req.validate()?;
    let report_idem = derive_v2_idempotency_key(
        "batch-report",
        validated.mission.mission_id,
        validated.mission.attempt_id,
        &[options.shard_id.as_bytes()],
    );
    let canonical_bytes =
        encode_bounded_utf8_request_with_limit(&report_req, MAX_BATCH_REPORT_REQUEST_BYTES)?;
    // ASTRA-030 : persister atomiquement la clé et les octets canoniques exacts AVANT tout envoi
    // (supporte jusqu'à 2 Mio, au-delà du plafond 256 Kio des journaux standards).
    let envelope = PersistedPendingBatchReportEnvelope::from_canonical_bytes(
        validated.mission.mission_id,
        validated.mission.attempt_id,
        options.shard_id,
        &report_idem,
        &report_req.report_sha256,
        effective_resume,
        committed_items,
        &canonical_bytes,
    )?;
    save_pending_batch_report_envelope(&envelope_path, &envelope)?;
    let receipt = http_client
        .submit_batch_report_raw_bytes(
            &report_idem,
            &report.shard_id,
            &report_req.report_sha256,
            canonical_bytes,
        )
        .await?;
    remove_pending_batch_report_envelope(&envelope_path)?;

    Ok(WorkerBatchOutcome {
        schema_version: String::from(SCHEMA_WORKER_BATCH_OUTCOME_V2),
        mission_id: validated.mission.mission_id,
        attempt_id: validated.mission.attempt_id,
        shard_id: options.shard_id,
        pod_uid,
        effective_resume_after_index: effective_resume,
        committed_items,
        report,
        receipt,
    })
}

/// Message canonique retourné lorsque `C12` confirme la clôture terminale après perte du disque local
/// mais que le corps complet du rapport n'est plus disponible (`ASTRA-030`).
pub const BATCH_REPORT_CONFIRMED_UNAVAILABLE_NOTICE: &str =
    "clôture confirmée, rapport indisponible";

/// Issue de la consultation lecture seule `GET .../shards/{shard_id}/attempts/{attempt_id}/receipt`
/// après perte de réponse ou perte de disque local (`ASTRA-030`).
///
/// Ne fabrique jamais un [`BatchShardReport`] à partir du seul reçu et ne conclut jamais à
/// l'absence d'effet lorsque `C12` est indisponible ou sans preuve terminale concordante.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BatchReportReconciliationOutcome {
    /// Clôture terminale confirmée (`COMPLETED` + reçu conforme) ; seul le reçu est restitué
    /// tant que le corps complet du rapport est absent du disque local.
    ConfirmedReceiptOnly {
        /// UUID canonique du tenant.
        tenant_id: Uuid,
        /// UUID canonique de la mission d'origine.
        mission_id: Uuid,
        /// UUID canonique de la tentative d'origine (jamais substituée).
        attempt_id: Uuid,
        /// UUID canonique du shard.
        shard_id: Uuid,
        /// Empreinte `sha256:...` du rapport clôturé.
        report_sha256: String,
        /// Reçu durable confirmé côté `C12`.
        receipt: WorkerBatchReportReceipt,
        /// Libellé opérateur canonique (`clôture confirmée, rapport indisponible`).
        notice: String,
    },
    /// Aucune preuve terminale vérifiée : conserver l'état **en attente de rapprochement**, sans
    /// réexécution d'item ni nouvelle soumission sans enveloppe exacte.
    PendingReconciliation {
        /// UUID canonique du tenant.
        tenant_id: Uuid,
        /// UUID canonique de la mission d'origine.
        mission_id: Uuid,
        /// UUID canonique de la tentative d'origine.
        attempt_id: Uuid,
        /// UUID canonique du shard.
        shard_id: Uuid,
        /// Code machine explicatif (`C12_UNAVAILABLE`, `ATTEMPT_ACTIVE`, `ATTEMPT_REPLACED`,
        /// `ATTEMPT_EXPIRED`, `ATTEMPT_FAILED`, `RECEIPT_INTEGRITY_MISMATCH`, `RECEIPT_DIGEST_MISMATCH`).
        reason_code: String,
        /// Message explicatif lisible par l'opérateur (zéro secret).
        reason: String,
    },
}

fn classify_attempt_receipt_status_response(
    resp: WorkerAttemptReceiptStatusResponse,
    tenant_id: Uuid,
    mission_id: Uuid,
    attempt_id: Uuid,
    shard_id: Uuid,
    expected_report_sha256: Option<&str>,
) -> BatchReportReconciliationOutcome {
    let pending = |reason_code: &str, reason: String| {
        BatchReportReconciliationOutcome::PendingReconciliation {
            tenant_id,
            mission_id,
            attempt_id,
            shard_id,
            reason_code: reason_code.to_owned(),
            reason,
        }
    };
    match resp.status {
        WorkerAttemptReceiptStatus::ConfirmedCompleted => {
            let (Some(report_sha256), Some(receipt)) = (resp.report_sha256, resp.receipt) else {
                return pending(
                    "RECEIPT_INTEGRITY_MISMATCH",
                    String::from("statut CONFIRMED_COMPLETED sans report_sha256 ni reçu terminal"),
                );
            };
            if let Some(expected) = expected_report_sha256
                && expected != report_sha256
            {
                return pending(
                    "RECEIPT_DIGEST_MISMATCH",
                    format!(
                        "empreinte C12 ({report_sha256}) divergente de l'intention locale ({expected})"
                    ),
                );
            }
            BatchReportReconciliationOutcome::ConfirmedReceiptOnly {
                tenant_id,
                mission_id,
                attempt_id,
                shard_id,
                report_sha256,
                receipt,
                notice: String::from(BATCH_REPORT_CONFIRMED_UNAVAILABLE_NOTICE),
            }
        }
        WorkerAttemptReceiptStatus::PendingReconciliation => pending(
            "PENDING_RECONCILIATION",
            String::from(
                "tentative encore active ou sans clôture confirmée : en attente de rapprochement",
            ),
        ),
        WorkerAttemptReceiptStatus::ReceiptInconsistent => pending(
            "RECEIPT_INCONSISTENT",
            String::from(
                "ligne C12 incohérente (reçu ou empreinte manquant/invalide) : en attente de rapprochement",
            ),
        ),
        WorkerAttemptReceiptStatus::AttemptNotCompleted => pending(
            "ATTEMPT_NOT_COMPLETED",
            String::from(
                "tentative d'origine clôturée sans reçu terminal (EXPIRED_FENCED) : aucune substitution autorisée",
            ),
        ),
    }
}

/// Rapproche en lecture seule l'état terminal d'une tentative de shard côté `C12` après perte de
/// réponse ou perte de disque (`ASTRA-030`).
///
/// Interroge la route lecture seule `GET /internal/v1/worker-missions/shards/{shard_id}/attempts/{attempt_id}/receipt?mission_id={mission_id}`.
///
/// - Ne déclenche ni collecte, ni clôture, ni publication côté `C12`.
/// - Ne réexécute aucun item et ne fabrique jamais de [`BatchShardReport`] synthétique.
/// - Restitue [`BatchReportReconciliationOutcome::ConfirmedReceiptOnly`] uniquement lorsque `C12`
///   atteste `CONFIRMED_COMPLETED` (`attempt_state == "COMPLETED"`) avec un reçu conforme à
///   `(tenant_id, mission_id, shard_id, attempt_id)` et à l'éventuelle empreinte locale attendue
///   `expected_report_sha256`.
/// - Maintient [`BatchReportReconciliationOutcome::PendingReconciliation`] dans tous les autres cas
///   (C12 indisponible, `PENDING_RECONCILIATION`, `ATTEMPT_NOT_COMPLETED`, `RECEIPT_INCONSISTENT`,
///   reçu absent, substitué ou incohérent).
///
/// # Errors
/// Retourne [`BootstrapError`] uniquement si la configuration locale ou le chargement TLS/mTLS échoue.
pub async fn reconcile_worker_batch_receipt(
    cfg: &WorkerBootstrapConfig,
    tenant_id: Uuid,
    shard_id: Uuid,
    expected_report_sha256: Option<&str>,
) -> Result<BatchReportReconciliationOutcome, BootstrapError> {
    let (validated, material) = cfg.validate_and_load()?;
    let mission_id = validated.mission.mission_id;
    let attempt_id = validated.mission.attempt_id;
    let http_client = AifmHttpClient::new(&validated.trust, &material)?;
    drop(material);

    let pending = |reason_code: &str, reason: String| {
        Ok(BatchReportReconciliationOutcome::PendingReconciliation {
            tenant_id,
            mission_id,
            attempt_id,
            shard_id,
            reason_code: reason_code.to_owned(),
            reason,
        })
    };

    match http_client
        .read_batch_report_receipt(tenant_id, mission_id, shard_id, attempt_id)
        .await
    {
        Ok(resp) => Ok(classify_attempt_receipt_status_response(
            resp,
            tenant_id,
            mission_id,
            attempt_id,
            shard_id,
            expected_report_sha256,
        )),
        Err(
            BootstrapError::HttpTransport { reason, .. }
            | BootstrapError::AifmUnavailable { reason, .. },
        ) => pending(
            "C12_UNAVAILABLE",
            format!("C12 indisponible lors du rapprochement lecture seule : {reason}"),
        ),
        Err(BootstrapError::IntegrityViolation { reason }) => pending(
            "RECEIPT_INTEGRITY_MISMATCH",
            format!("reçu C12 incohérent ou hors contrat : {reason}"),
        ),
        Err(BootstrapError::AifmRejected { status, code, .. }) => pending(
            "C12_REJECTED",
            format!("consultation C12 refusée (HTTP {status} {code})"),
        ),
        Err(other) => Err(other),
    }
}

/// Formate un résumé humain concis pour `unleash worker batch` (zéro secret affiché).
#[must_use]
pub fn format_worker_batch_human_summary(outcome: &WorkerBatchOutcome) -> String {
    format!(
        "AIFM worker batch ok: mission={} attempt={} shard={} committed={} succeeded={} retryable={} dlq={} unknown={} skipped={} circuit_open={}\n",
        outcome.mission_id,
        outcome.attempt_id,
        outcome.shard_id,
        outcome.committed_items,
        outcome.report.succeeded_count,
        outcome.report.retryable_count,
        outcome.report.failed_dlq_count,
        outcome.report.outcome_unknown_count,
        outcome.report.skipped_circuit_open_count,
        outcome.report.circuit_breaker_tripped,
    )
}

fn resume_terminal_event(
    mission_id: Uuid,
    attempt_id: Uuid,
    done_seq: u64,
    step_id: Option<String>,
    status_str: &str,
    external_effects_executed: u64,
) -> Result<WorkerEventRequest, BootstrapError> {
    WorkerEventRequest::new(
        mission_id,
        attempt_id,
        done_seq,
        if external_effects_executed == 1 {
            WorkerEventKind::RunCompleted
        } else {
            WorkerEventKind::RunFailed
        },
        step_id.unwrap_or_else(|| String::from("tool_proxy_execute")),
        String::from(status_str),
        if external_effects_executed == 1 {
            100
        } else {
            0
        },
        None,
        Some(counters_map(&[
            ("steps_completed", external_effects_executed),
            ("steps_total", 1),
            ("llm_calls", 0),
            ("artifacts_deposited", 0),
            ("tool_calls", external_effects_executed),
        ])),
    )
}

#[test]
fn t_adr25_m16_terminal_event_reports_only_executed_steps() {
    for (status, count, kind) in [
        ("not_executed", 0, WorkerEventKind::RunFailed),
        ("executed", 1, WorkerEventKind::RunCompleted),
    ] {
        let event =
            resume_terminal_event(Uuid::new_v4(), Uuid::new_v4(), 4, None, status, count).unwrap();
        assert_eq!(event.event_kind, kind);
        assert_eq!(event.progress_percent, if count == 0 { 0 } else { 100 });
        let counters = event.counters.unwrap();
        assert_eq!(counters.get("steps_completed"), Some(&count));
        assert_eq!(counters.get("tool_calls"), Some(&count));
    }
}

async fn republish_terminal(
    mut prev: PersistedResumeDispatchState,
    acknowledge: impl FnOnce(&PersistedResumeDispatchState) -> Result<(), BootstrapError>,
    pod: &str,
    digest: Option<&str>,
    publish: impl AsyncFnOnce(&str, &WorkerEventRequest) -> Result<(), BootstrapError>,
) -> Result<WorkerResumeOutcome, BootstrapError> {
    let uncertain = || BootstrapError::UncertainStartState {
        stage: prev.stage.as_str().to_owned(),
        reason:
            "Aucun événement terminal confirmé pour cette reprise. Réémission Tool Proxy interdite."
                .into(),
    };
    let (key, event) = prev.terminal_publication.as_ref().ok_or_else(uncertain)?;
    let count = match (prev.stage, prev.outcome) {
        (ResumeDispatchStage::Executed, Some(ToolExecutionOutcome::Executed)) => 1,
        (ResumeDispatchStage::NotExecuted, Some(ToolExecutionOutcome::NotExecuted)) => 0,
        _ => return Err(uncertain()),
    };
    let mission_id = Uuid::parse_str(&prev.mission_id).map_err(|_| uncertain())?;
    let attempt_id = Uuid::parse_str(&prev.attempt_id).map_err(|_| uncertain())?;
    if prev.pod_uid != pod
        || digest.is_some_and(|d| d != prev.checkpoint_digest)
        || *event
            != resume_terminal_event(
                mission_id,
                attempt_id,
                event.sequence,
                Some(event.step_id.clone()),
                prev.stage.as_str(),
                count,
            )?
    {
        return Err(uncertain());
    }
    publish(key, event).await?;
    prev.terminal_publication = None;
    acknowledge(&prev)?;
    Ok(WorkerResumeOutcome {
        schema_version: SCHEMA_WORKER_RESUME_OUTCOME_V2.into(),
        status: prev.stage.as_str().into(),
        mission_id,
        attempt_id,
        pod_uid: prev.pod_uid,
        claim_start: None,
        checkpoint_state: CheckpointState::WaitingHumanApproval,
        checkpoint_digest: prev.checkpoint_digest,
        approval_request_id: prev.approval_request_id,
        approval_resolution: None,
        action_id: prev.action_id.and_then(|id| Uuid::parse_str(&id).ok()),
        action_canonical_digest: prev.action_canonical_digest,
        connector_id: prev.connector_id,
        external_effects_executed: count,
        outcome: prev.outcome,
        execution_id: prev.execution_id,
        replayed: prev.replayed,
        reconcilable: prev.reconcilable,
        summary: None,
        rejection_code: None,
    })
}

#[tokio::test]
async fn t_adr25_m16_republish_terminal_after_lost_ack() {
    let (mission, attempt) = (Uuid::new_v4(), Uuid::new_v4());
    let event = resume_terminal_event(mission, attempt, 4, None, "executed", 1).unwrap();
    let mut snapshot = serde_json::json!({"schema_version":SCHEMA_RESUME_JOURNAL_V2,"mission_id":mission,"attempt_id":attempt,
        "pod_uid":"pod","checkpoint_digest":"checkpoint","stage":"executed","outcome":ToolExecutionOutcome::Executed});
    let previous = serde_json::from_value(snapshot.clone()).unwrap();
    assert!(
        republish_terminal(previous, |_| panic!(), "pod", None, async |_, _| panic!())
            .await
            .is_err()
    );
    snapshot.as_object_mut().unwrap().insert(
        "terminal_publication".into(),
        serde_json::json!(["idem", event]),
    );
    let mut calls = vec![];
    for lost in [true, false] {
        let saved = serde_json::from_value(snapshot.clone()).unwrap();
        let mut acked = false;
        let reply = republish_terminal(
            saved,
            |confirmed| {
                assert!(confirmed.terminal_publication.is_none());
                acked = true;
                Ok(())
            },
            "pod",
            Some("checkpoint"),
            async |key, body| {
                calls.push((key.to_owned(), body.clone()));
                if lost {
                    Err(BootstrapError::IntegrityViolation {
                        reason: "ack lost".into(),
                    })
                } else {
                    Ok(())
                }
            },
        )
        .await;
        assert_eq!(acked, !lost);
        if lost {
            assert!(reply.is_err());
        } else {
            assert_eq!(reply.unwrap().external_effects_executed, 1);
        }
    }
    assert_eq!(calls, vec![("idem".to_owned(), event); 2]);
    *snapshot.get_mut("stage").unwrap() = serde_json::json!("unknown");
    let unknown = serde_json::from_value(snapshot).unwrap();
    assert!(
        republish_terminal(unknown, |_| panic!(), "pod", None, async |_, _| panic!())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn t_adr25_m16_reopen_after_receipt_before_local_commit() {
    let dir = unleash_testkit::local_test_dir("m16-ack").unwrap();
    let path = dir.path().join("resume.json");
    for (stage, outcome, count) in [
        ("executed", ToolExecutionOutcome::Executed, 1),
        ("not_executed", ToolExecutionOutcome::NotExecuted, 0),
    ] {
        let (mission, attempt, claim) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let seq = 7_u64;
        let key = derive_v2_idempotency_key(
            "event",
            mission,
            attempt,
            &[claim.as_bytes(), &seq.to_be_bytes()],
        );
        let event = resume_terminal_event(
            mission,
            attempt,
            seq,
            Some("approve_invoice".into()),
            stage,
            count,
        )
        .unwrap();
        let pending = serde_json::from_value(json!({
            "schema_version": SCHEMA_RESUME_JOURNAL_V2, "mission_id": mission,
            "attempt_id": attempt, "pod_uid": "pod-test", "checkpoint_digest": "checkpoint",
            "stage": stage, "outcome": outcome, "terminal_publication": [key, event]
        }))
        .unwrap();
        save_resume_dispatch_state(&path, &pending).unwrap();
        let reopen = || {
            load_resume_dispatch_state(&path, mission, attempt)
                .unwrap()
                .unwrap()
        };
        let mut sent = vec![];
        for interrupted in [true, false] {
            let result = republish_terminal(
                reopen(),
                |state| {
                    if interrupted {
                        return Err(BootstrapError::StatePersistence {
                            path: path.display().to_string(),
                            reason: "interruption avant confirmation locale".into(),
                        });
                    }
                    save_resume_dispatch_state(&path, state)
                },
                "pod-test",
                Some("checkpoint"),
                async |id, body| {
                    sent.push((id.to_owned(), body.clone()));
                    Ok(())
                },
            )
            .await;
            if interrupted {
                assert!(matches!(
                    result,
                    Err(BootstrapError::StatePersistence { .. })
                ));
                assert_eq!(reopen(), pending);
            } else {
                let confirmed = result.unwrap();
                assert_eq!(confirmed.external_effects_executed, count);
                assert_eq!(confirmed.outcome, Some(outcome));
                assert!(reopen().terminal_publication.is_none());
            }
        }
        assert_eq!(sent, vec![(key, event); 2]);
        assert!(
            republish_terminal(
                reopen(),
                |_| panic!(),
                "pod-test",
                None,
                async |_, _| panic!()
            )
            .await
            .is_err()
        );
    }
}

/// OPUS-180 : résolution fail-closed de l'autorisation d'egress externe d'une mission.
///
/// Un manifeste omettant `allow_external` (`None`) ne peut jamais lever le refus d'egress.
const fn resolve_effective_allow_external(
    trust_allow_external: bool,
    manifest_allow_external: Option<bool>,
    effective_model_policy: Option<WorkerModelPolicy>,
) -> bool {
    trust_allow_external
        && matches!(manifest_allow_external, Some(true))
        && !matches!(
            effective_model_policy,
            Some(WorkerModelPolicy::Forbidden | WorkerModelPolicy::LocalOnly)
        )
}

#[test]
fn opus_180_missing_manifest_allow_external_fails_closed() {
    assert!(!resolve_effective_allow_external(true, None, None));
    assert!(!resolve_effective_allow_external(
        true,
        None,
        Some(WorkerModelPolicy::AllowedBounded)
    ));
    assert!(!resolve_effective_allow_external(
        true,
        Some(false),
        Some(WorkerModelPolicy::AllowedBounded)
    ));
    assert!(!resolve_effective_allow_external(
        false,
        Some(true),
        Some(WorkerModelPolicy::AllowedBounded)
    ));
    assert!(!resolve_effective_allow_external(
        true,
        Some(true),
        Some(WorkerModelPolicy::LocalOnly)
    ));
    assert!(!resolve_effective_allow_external(
        true,
        Some(true),
        Some(WorkerModelPolicy::Forbidden)
    ));
    assert!(resolve_effective_allow_external(
        true,
        Some(true),
        Some(WorkerModelPolicy::AllowedBounded)
    ));
    assert!(resolve_effective_allow_external(true, Some(true), None));
}

#[test]
fn opus_070_resume_connector_is_the_sealed_one() {
    assert_eq!(
        resolve_sealed_connector_id(None, Some("erp"), None).unwrap(),
        "erp"
    );
    assert_eq!(
        resolve_sealed_connector_id(Some("erp"), Some("erp"), Some("erp")).unwrap(),
        "erp"
    );
    // Before OPUS-070, --connector-id won over the sealed blob and the blob over the journal.
    for (cli, sealed, journal) in [
        (Some("crm"), Some("erp"), None),
        (None, Some("erp"), Some("crm")),
        (Some("erp"), None, None),
        (None, Some("bad connector"), None),
    ] {
        assert!(
            matches!(
                resolve_sealed_connector_id(cli, sealed, journal),
                Err(BootstrapError::IntegrityViolation { .. })
            ),
            "{cli:?} {sealed:?} {journal:?}"
        );
    }
}

/// OPUS-070 : Pod 2 exécute sur le connecteur scellé dans le checkpoint approuvé ;
/// `--connector-id` et le journal local peuvent seulement le confirmer.
fn resolve_sealed_connector_id(
    cli: Option<&str>,
    sealed: Option<&str>,
    journal: Option<&str>,
) -> Result<String, BootstrapError> {
    let sealed = sealed.ok_or_else(|| BootstrapError::IntegrityViolation {
        reason: String::from(
            "connector_id absent du checkpoint approuvé : approbation C15 non liée",
        ),
    })?;
    if cli.is_some_and(|c| c != sealed) || journal.is_some_and(|j| j != sealed) {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "--connector-id ou journal local diverge du connecteur scellé et approuvé",
            ),
        });
    }
    validate_connector_id(sealed, "connector_id")?;
    Ok(sealed.to_owned())
}
