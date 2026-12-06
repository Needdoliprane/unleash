// SPDX-License-Identifier: Apache-2.0
//! Exécution Tranche 2 AIFM C12 (`ADR-24`) : `claim-start` atomique, `CreateRun`/`StartRun`
//! épinglés, récupération `review-context` et réconciliation durable `review-report` / `/read`.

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
    BootstrapOptions, DaemonBootstrapIdentity, PinnedWorkflowBinding, UnavailableStatus,
    connect_and_preflight_daemon, derive_uuid, execute_bootstrap_to_ack_confirmed_with_manifest,
    extract_daemon_identity, object_from_value, send_checked_command,
    verify_pinned_workflow_readback_matches_report, wait_before_503_retry,
};
use crate::client::{AifmHttpClient, EndpointOutcome};
use crate::config::{AifmBootstrapConfig, ValidatedAifmBootstrapConfig, WorkerBootstrapConfig};
use crate::error::BootstrapError;
use crate::journal::{
    BootstrapStage, CheckpointJournalStage, PersistedBootstrapState, PersistedCheckpointState,
    PersistedResumeDispatchState, PersistedReviewState, ResumeDispatchStage, ReviewStage,
    SCHEMA_CHECKPOINT_JOURNAL_V2, SCHEMA_RESUME_JOURNAL_V2, SCHEMA_REVIEW_JOURNAL_V1,
    acquire_lock_blocking, default_checkpoint_journal_path, default_resume_journal_path,
    default_review_journal_path, load_bootstrap_state, load_checkpoint_state,
    load_resume_dispatch_state, load_review_state, save_bootstrap_state, save_checkpoint_state,
    save_resume_dispatch_state, save_review_state,
};
use crate::wire::{
    AppliedWorkflowReport, ERR_REVIEW_REPORT_CONFLICT, ERR_REVIEW_REPORT_NOT_RECORDED, MissionKind,
    SCHEMA_REVIEW_REPORT_V1, STATUS_WORKER_REVIEW_RECORDED, StartClaimDisposition,
    WorkerMissionManifest, WorkerModelPolicy, WorkerReviewContext, WorkerReviewContextRequest,
    WorkerReviewReportReadRequest, WorkerReviewReportReceipt, WorkerReviewReportRequest,
    WorkerStartClaim, WorkerStartClaimRequest, canonical_ascii_json_bytes, parse_canonical_uuid,
    prefixed_sha256, validate_git_revision_40, validate_report_markdown,
};
use crate::wire_v2::{
    CHECKPOINT_STATE_WAITING_HUMAN_APPROVAL, LlmRelayMessage, ResumeApprovalDecision,
    SCHEMA_TOOL_PROXY_EXECUTE_REQUEST_V1, SuspendedCheckpointBlob, ToolProxyExecuteRequest,
    WorkerArtifactMetadata, WorkerArtifactReceipt, WorkerArtifactRequest, WorkerCheckpointReceipt,
    WorkerCheckpointRequest, WorkerEventCounters, WorkerEventReceipt, WorkerEventRequest,
    WorkerEventStatus, WorkerLlmRelayRequest, WorkerLlmRelayResponse, WorkerResumeContext,
    WorkerResumeContextRequest, require_canonical_uuid, sanitize_empty_action_payload,
    validate_sanitized_action_payload, validate_step_identifier,
    validate_strict_https_endpoint_url,
};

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

/// Délai maximal d'observation de l'état initial du run local lancé sur `unleashd`.
const RUN_OBSERVE_TIMEOUT: Duration = Duration::from_secs(5);
const RUN_OBSERVE_POLL_INTERVAL: Duration = Duration::from_millis(20);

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
    effective_allow_external: bool,
    effective_model_policy: Option<WorkerModelPolicy>,
    effective_egress_profile: Option<String>,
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
    let effective_allow_external = validated.trust.allow_external
        && manifest_allow_external.unwrap_or(true)
        && !matches!(
            effective_model_policy,
            Some(WorkerModelPolicy::Forbidden | WorkerModelPolicy::LocalOnly)
        );
    http_client = http_client.with_allow_external(effective_allow_external);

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

    let (local_run_state, definition_hash) = execute_single_pinned_run(
        &mut ipc,
        &validated,
        &pinned_workflow,
        run_uuid,
        admission_uuid,
        claim_id,
        report.revision,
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
        definition_hash,
        pinned_workflow,
        daemon: daemon_identity,
        aifm_report: report,
    };

    Ok(ClaimStartInternal {
        claim_outcome,
        http_client,
        mission_kind,
        effective_allow_external,
        effective_model_policy,
        effective_egress_profile,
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
    let (http_client, review_journal_path, expected) =
        prepare_review_session(&unified, &options, false, &clock_now_secs).await?;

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

async fn execute_single_pinned_run(
    ipc: &mut UnleashClient,
    validated: &ValidatedAifmBootstrapConfig,
    pinned_workflow: &PinnedWorkflowBinding,
    run_uuid: Uuid,
    admission_uuid: Uuid,
    claim_id: Uuid,
    aifm_revision: i64,
) -> Result<(String, Sha256Digest), BootstrapError> {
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
    )
    .await?;
    observe_and_verify_pinned_run(ipc, validated, pinned_workflow, run_uuid, claim_id).await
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

async fn observe_and_verify_pinned_run(
    ipc: &mut UnleashClient,
    validated: &ValidatedAifmBootstrapConfig,
    pinned_workflow: &PinnedWorkflowBinding,
    run_uuid: Uuid,
    claim_id: Uuid,
) -> Result<(String, Sha256Digest), BootstrapError> {
    let project_id = pinned_workflow.project_id;
    let m_bytes = validated.mission.mission_id.as_bytes();
    let a_bytes = validated.mission.attempt_id.as_bytes();
    let claim_bytes = claim_id.as_bytes();
    let run_id = RunId::from_uuid(run_uuid);

    let deadline = Instant::now() + RUN_OBSERVE_TIMEOUT;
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
        if matches!(state_str, "failed" | "completed" | "cancelled") || Instant::now() >= deadline {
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

    Ok((local_run_state, observed_hash))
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
    /// Identifiant de l'étape productrice (`^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$`).
    pub step_id: String,
    /// Type MIME fermé (`application/json`, `text/markdown`, etc.).
    pub content_type: String,
    /// Octets bruts utiles (accepte > 32 KiB, jusqu'à `16 MiB`).
    pub payload: Vec<u8>,
    /// Références sources auditées associées.
    pub source_refs: Vec<String>,
}

/// Demande d'action sensible suspendant proprement Pod 1 sur `require_approval` (`GuardPort v1.1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingApprovalSpec {
    /// Identifiant d'évaluation Phase 1 retourné par `AI-Guard` (`evaluation_id`).
    pub approval_request_id: String,
    /// UUID de l'action en attente d'approbation.
    pub action_id: Uuid,
    /// Digest canonique `sha256:<64hex>` de l'intention d'action.
    pub action_intent_digest: String,
    /// Identifiant d'étape suspendue.
    pub step_id: String,
    /// Verbe d'action expurgé (ex. `connector.send_email`).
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
    /// Artefacts structurés à déposer dans `C07` (avec récupération `/artifacts/read`).
    pub artifacts: Vec<ArtifactInputSpec>,
    /// Résumé final court expurgé (publié dans l'événement terminal `/events`, `<= 256` car.).
    pub summary_message: Option<String>,
    /// Compteur d'appels LLM réalisés pendant l'étape.
    pub llm_calls: u64,
    /// Compteur d'appels outils réalisés pendant l'étape.
    pub tool_calls: u64,
    /// Nombre d'étapes achevées.
    pub steps_completed: u64,
    /// Nombre total d'étapes du run.
    pub steps_total: u64,
}

/// Décision retournée par le gestionnaire métier `worker-missions.v2`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerStepDecision {
    /// Exécution achevée : déposer les artefacts et clôturer sur `/events`.
    Complete(WorkerStepOutput),
    /// Action sensible soumise à approbation humaine : sauvegarder `/checkpoint` et quitter proprement Pod 1.
    RequireApproval(PendingApprovalSpec),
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
            .field("has_review_context", &self.review_context.is_some())
            .finish_non_exhaustive()
    }
}

impl WorkerV2StepContext {
    /// Publie un jalon d'exécution borné (`<= 8 KiB`, zéro secret) sur `/events` avec numéro
    /// de séquence strictement monotone.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] si le libellé contient un secret/JSON brut ou si `/events` échoue.
    pub async fn publish_milestone(
        &self,
        phase: &str,
        step_id: &str,
        progress_pct: u8,
        status: WorkerEventStatus,
        counters: WorkerEventCounters,
        message: Option<String>,
    ) -> Result<WorkerEventReceipt, BootstrapError> {
        let seq = self
            .next_event_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .saturating_add(1);
        let req = WorkerEventRequest::new(
            self.claim_start.mission_id,
            self.claim_start.attempt_id,
            self.mission_kind,
            seq,
            phase.to_owned(),
            step_id.to_owned(),
            progress_pct,
            status,
            counters,
            message,
        )?;
        self.client.publish_event(&req).await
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
        model_hint: &str,
        messages: Vec<LlmRelayMessage>,
        max_output_tokens: u32,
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
        validate_step_identifier(step_id, "step_id")?;
        let key_uuid = derive_uuid(
            "llm-relay-idempotency",
            &[
                self.claim_start.mission_id.as_bytes(),
                self.claim_start.attempt_id.as_bytes(),
                self.claim_start.claim_id.as_bytes(),
                step_id.as_bytes(),
            ],
        );
        let req = WorkerLlmRelayRequest::new(
            self.claim_start.mission_id,
            self.claim_start.attempt_id,
            step_id.to_owned(),
            format!("llm-{key_uuid}"),
            model_hint.to_owned(),
            messages,
            max_output_tokens,
            self.allow_external,
        )?;
        self.client.relay_llm(&req).await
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
    /// Identifiant d'évaluation `GuardPort v1.1` en attente de décision humaine.
    pub approval_request_id: String,
    /// UUID de l'action suspendue.
    pub action_id: Uuid,
    /// Digest canonique `sha256:<64hex>` de l'intention d'action.
    pub action_intent_digest: String,
    /// Identifiant de l'étape suspendue.
    pub step_id: String,
    /// Empreinte `sha256:<64hex>` du blob checkpoint persisté.
    pub checkpoint_sha256: String,
    /// Horodatage Unix serveur de sauvegarde du checkpoint.
    pub recorded_at: i64,
    /// Confirme qu'aucun effet externe sensible n'a été exécuté avant approbation (`0`).
    pub external_effects_executed: u64,
    /// Chemin du journal local `0600` de checkpoint.
    pub checkpoint_journal_path: PathBuf,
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
    /// Nombre d'artefacts réconciliés via `/artifacts/read` après perte de réponse.
    pub recovered_artifacts: usize,
    /// Détail complet `review-report` lorsque `mission_kind == commit_review`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_outcome: Option<WorkerRunOutcome>,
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
    /// Endpoint HTTPS explicite du Tool Proxy `C15` (surcharge `config` / `/resume-context`).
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
    /// Statut terminal (`"executed"`, `"denied"`, ou `"revoked"`).
    pub status: String,
    /// UUID de la mission.
    pub mission_id: Uuid,
    /// UUID de la tentative Pod 2.
    pub attempt_id: Uuid,
    /// Preuve `claim-start` fraîche (`emit_once`) du Pod 2.
    pub claim_start: ClaimStartOutcome,
    /// Décision fermée appliquée (`approved`, `denied`, `revoked`).
    pub decision: ResumeApprovalDecision,
    /// Identifiant du reçu d'approbation `C15`.
    pub approval_id: String,
    /// Identifiant d'évaluation Phase 1 corrélé (`== approval_request_id`).
    pub previous_evaluation_id: String,
    /// UUID de l'action ciblée.
    pub action_id: Uuid,
    /// Digest canonique de l'intention d'action.
    pub action_intent_digest: String,
    /// Digest vérifié du checkpoint restauré.
    pub checkpoint_sha256: String,
    /// Nombre d'effets externes déclenchés (`1` si `approved`, strictement `0` si `denied`/`revoked`).
    pub external_effects_executed: u64,
    /// Référence d'exécution retournée par le Tool Proxy `C15` lorsque `decision == approved`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_ref: Option<String>,
    /// Empreinte `sha256:<64hex>` du résultat côté Tool Proxy `C15`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_digest: Option<String>,
}

/// Exécute le pipeline universel `worker-missions.v2` pour les 5 [`MissionKind`]s (`workflow_run`,
/// `automation_replay`, `code_diagnostic_j05`, `web_research`, `commit_review`).
///
/// - Enforce `allow_external=false` avant tout I/O réseau lorsqu'un relais cloud est requis ;
/// - Délègue `commit_review` au parcours `abc@7` (`review-context` -> `review-report`) ;
/// - Publie des jalons bornés sans secret sur `/events`, dépose des artefacts > 32 KiB sur
///   `/artifacts` avec récupération `/artifacts/read`, ou sauvegarde `/checkpoint` et quitte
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
    let claim_start = internal.claim_outcome;
    let http_client = internal.http_client;
    let next_event_seq = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));

    // Délégation stricte de `commit_review` au parcours historique `abc@7` sans exiger `/events`.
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
        claim_start: claim_start.clone(),
        client: http_client.clone(),
        allow_external: internal.effective_allow_external,
        model_policy: internal.effective_model_policy,
        egress_profile: internal.effective_egress_profile,
        review_context: None,
        next_event_seq: std::sync::Arc::clone(&next_event_seq),
    };

    step_ctx
        .publish_milestone(
            "claim_start",
            "claim_start",
            10,
            WorkerEventStatus::Started,
            WorkerEventCounters {
                steps_completed: 0,
                steps_total: 1,
                llm_calls: 0,
                artifacts_deposited: 0,
                tool_calls: 0,
            },
            Some(format!("Mission {mission_kind} démarrée")),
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
                pending,
                &options.review.bootstrap,
                &next_event_seq,
                &clock_now_secs,
            )
            .await?;
            Ok(WorkerV2Outcome::WaitingHumanApproval(Box::new(report)))
        }
        WorkerStepDecision::Complete(output) => {
            let report = complete_v2_step_with_artifacts(
                &http_client,
                mission_kind,
                claim_start,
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
        claim_start: claim_start.clone(),
        client: http_client.clone(),
        allow_external,
        model_policy,
        egress_profile,
        review_context: Some(context.clone()),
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
    })
}

fn build_checkpoint_request_from_pending(
    mission_kind: MissionKind,
    claim_start: &ClaimStartOutcome,
    pending: &PendingApprovalSpec,
) -> Result<(WorkerCheckpointRequest, String), BootstrapError> {
    validate_step_identifier(&pending.step_id, "step_id")?;
    validate_sanitized_action_payload(&pending.action_payload)?;

    let blob = SuspendedCheckpointBlob {
        schema_version: String::from(crate::wire_v2::SCHEMA_CHECKPOINT_BLOB_V2),
        mission_id: claim_start.mission_id.hyphenated().to_string(),
        attempt_id: Some(claim_start.attempt_id.hyphenated().to_string()),
        mission_kind: Some(mission_kind),
        run_id: Some(claim_start.run_id.hyphenated().to_string()),
        step_id: Some(pending.step_id.clone()),
        approval_request_id: pending.approval_request_id.clone(),
        action_id: pending.action_id.hyphenated().to_string(),
        action_intent_digest: pending.action_intent_digest.clone(),
        action_verb: Some(pending.action_verb.clone()),
        target_scope: Some(pending.target_scope.clone()),
        action_payload: Some(pending.action_payload.clone()),
        local_state_cursor: pending.local_state_cursor.clone(),
    };
    let (checkpoint_blob, checkpoint_sha256) = blob.to_canonical_json_with_sha256()?;
    let ckpt_req = WorkerCheckpointRequest::new(
        claim_start.mission_id,
        claim_start.attempt_id,
        claim_start.acknowledgement_id,
        claim_start.claim_id,
        pending.approval_request_id.clone(),
        pending.action_id,
        pending.action_intent_digest.clone(),
        pending.step_id.clone(),
        checkpoint_blob,
        checkpoint_sha256.clone(),
    )?;
    Ok((ckpt_req, checkpoint_sha256))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Enregistrement checkpoint Pod 1 + journal 0600 + événement WaitingHumanApproval"
)]
async fn suspend_pod1_with_checkpoint(
    http_client: &AifmHttpClient,
    checkpoint_journal_path: &Path,
    mission_kind: MissionKind,
    claim_start: &ClaimStartOutcome,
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

    let (ckpt_req, checkpoint_sha256) =
        build_checkpoint_request_from_pending(mission_kind, claim_start, &pending)?;

    let receipt: WorkerCheckpointReceipt = save_checkpoint_with_retry(
        http_client,
        &ckpt_req,
        claim_start.aifm_report.expires_at,
        options,
        clock_now_secs,
    )
    .await?;

    let persisted = PersistedCheckpointState {
        schema_version: String::from(SCHEMA_CHECKPOINT_JOURNAL_V2),
        stage: CheckpointJournalStage::WaitingHumanApproval,
        mission_id: claim_start.mission_id.hyphenated().to_string(),
        attempt_id: claim_start.attempt_id.hyphenated().to_string(),
        mission_kind,
        state: String::from(CHECKPOINT_STATE_WAITING_HUMAN_APPROVAL),
        approval_request_id: pending.approval_request_id.clone(),
        action_id: pending.action_id.hyphenated().to_string(),
        action_intent_digest: pending.action_intent_digest.clone(),
        step_id: pending.step_id.clone(),
        checkpoint_sha256: checkpoint_sha256.clone(),
        recorded_at: receipt.recorded_at,
    };
    save_checkpoint_state(checkpoint_journal_path, &persisted)?;

    let seq = next_event_seq
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        .saturating_add(1);
    let wait_event = WorkerEventRequest::new(
        claim_start.mission_id,
        claim_start.attempt_id,
        mission_kind,
        seq,
        String::from("approval"),
        pending.step_id.clone(),
        50,
        WorkerEventStatus::WaitingHumanApproval,
        WorkerEventCounters {
            steps_completed: 0,
            steps_total: 1,
            llm_calls: 0,
            artifacts_deposited: 0,
            tool_calls: 0,
        },
        Some(String::from(
            "Pod 1 checkpoint saved awaiting human approval",
        )),
    )?;
    let _ev_rcpt = http_client.publish_event(&wait_event).await?;

    Ok(CheckpointSuspendReport {
        schema_version: String::from(SCHEMA_CHECKPOINT_SUSPEND_REPORT_V2),
        status: String::from("waiting_human_approval"),
        mission_id: claim_start.mission_id,
        attempt_id: claim_start.attempt_id,
        mission_kind,
        acknowledgement_id: claim_start.acknowledgement_id,
        claim_id: claim_start.claim_id,
        approval_request_id: pending.approval_request_id,
        action_id: pending.action_id,
        action_intent_digest: pending.action_intent_digest,
        step_id: pending.step_id,
        checkpoint_sha256,
        recorded_at: receipt.recorded_at,
        external_effects_executed: 0,
        checkpoint_journal_path: checkpoint_journal_path.to_path_buf(),
    })
}

async fn complete_v2_step_with_artifacts(
    http_client: &AifmHttpClient,
    mission_kind: MissionKind,
    claim_start: ClaimStartOutcome,
    output: WorkerStepOutput,
    next_event_seq: &std::sync::Arc<std::sync::atomic::AtomicU64>,
) -> Result<WorkerV2CompletionReport, BootstrapError> {
    let mut receipts = Vec::with_capacity(output.artifacts.len());
    let mut recovered_artifacts = 0_usize;

    for (idx, item) in output.artifacts.iter().enumerate() {
        validate_step_identifier(&item.step_id, "artifact.step_id")?;
        let artifact_id = derive_uuid(
            "worker-artifact-id",
            &[
                claim_start.mission_id.as_bytes(),
                claim_start.attempt_id.as_bytes(),
                claim_start.claim_id.as_bytes(),
                item.step_id.as_bytes(),
                &idx.to_be_bytes(),
            ],
        );
        let idempotency_key = format!("art-{artifact_id}");
        let req = WorkerArtifactRequest::new(
            claim_start.mission_id,
            claim_start.attempt_id,
            artifact_id,
            idempotency_key,
            item.content_type.clone(),
            &item.payload,
            WorkerArtifactMetadata {
                mission_kind,
                step_id: item.step_id.clone(),
                source_refs: item.source_refs.clone(),
            },
        )?;
        let (rcpt, recovered) = http_client.deposit_artifact_with_recovery(&req).await?;
        if recovered {
            recovered_artifacts = recovered_artifacts.saturating_add(1);
        }
        receipts.push(rcpt);
    }

    let seq = next_event_seq
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        .saturating_add(1);
    let artifacts_u64 = u64::try_from(receipts.len()).unwrap_or(u64::MAX);
    let done_event = WorkerEventRequest::new(
        claim_start.mission_id,
        claim_start.attempt_id,
        mission_kind,
        seq,
        String::from("complete"),
        String::from("complete"),
        100,
        WorkerEventStatus::Completed,
        WorkerEventCounters {
            steps_completed: output.steps_completed.max(1),
            steps_total: output.steps_total.max(1),
            llm_calls: output.llm_calls,
            artifacts_deposited: artifacts_u64,
            tool_calls: output.tool_calls,
        },
        output
            .summary_message
            .or_else(|| Some(format!("Mission {mission_kind} completed"))),
    )?;
    let _ev_rcpt = http_client.publish_event(&done_event).await?;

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
    })
}

/// Exécute la reprise Pod 2 (`unleash worker resume`, `ADR-25` Lot 2) après approbation ou refus
/// `C15` / `GuardPort v1.1` :
/// - Bootstrap + `/claim-start` (`emit_once`) frais sur Pod 2 ;
/// - Lecture et vérification cryptographique complète de `/resume-context` (`checkpoint_sha256`,
///   `mission_id`, `action_id`, `action_intent_digest`, `previous_evaluation_id == approval_request_id`) ;
/// - Si `denied` ou `revoked` : `0` appel Tool Proxy, journalisation locale + événement terminal ;
/// - Si `approved` : écrit le journal `Dispatching` **avant** l'unique appel Tool Proxy `C15` (zéro
///   jeton OAuth dans le worker) et bascule en `UncertainStartState` (`Unknown`) sur toute perte de
///   réponse/timeout sans jamais réessayer silencieusement.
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
    let cli_proxy_override = match options.tool_proxy_endpoint {
        Some(ref url) => Some(validate_strict_https_endpoint_url(
            url,
            "tool_proxy_endpoint",
        )?),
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

    let _resume_lock = acquire_lock_blocking(&resume_journal_path).await?;
    if let Some(prev) =
        load_resume_dispatch_state(&resume_journal_path, cfg.mission_id(), cfg.attempt_id())?
    {
        return Err(BootstrapError::UncertainStartState {
            stage: prev.stage.as_str().to_owned(),
            reason: String::from(
                "reprise Pod 2 déjà engagée ou terminée pour cette tentative ; aucun réenvoi Tool Proxy autorisé",
            ),
        });
    }

    let internal = run_worker_claim_start_internal(cfg, options.bootstrap, &clock_now_secs).await?;
    let claim_start = internal.claim_outcome;
    let http_client = internal.http_client;
    let mission_kind = internal.mission_kind;

    let resumed_event = WorkerEventRequest::new(
        claim_start.mission_id,
        claim_start.attempt_id,
        mission_kind,
        1,
        String::from("resume"),
        String::from("resume_context"),
        25,
        WorkerEventStatus::Resumed,
        WorkerEventCounters::default(),
        Some(String::from("Pod 2 fetching resume context")),
    )?;
    let _ev1 = http_client.publish_event(&resumed_event).await?;

    let resume_req = WorkerResumeContextRequest::new(
        claim_start.mission_id,
        claim_start.attempt_id,
        claim_start.acknowledgement_id,
        claim_start.claim_id,
    );
    let resume_ctx = fetch_resume_context_with_retry(
        &http_client,
        &resume_req,
        claim_start.aifm_report.expires_at,
        &options.bootstrap,
        &clock_now_secs,
    )
    .await?;
    let blob = resume_ctx.validate()?;

    if let Some(exp) = resume_ctx.expires_at
        && clock_now_secs() >= exp
    {
        return Err(BootstrapError::AifmRejected {
            status: 403,
            code: String::from("RESUME_CONTEXT_EXPIRED"),
            retryable: false,
            retry_after_secs: None,
        });
    }

    if let Some(saved_ckpt) =
        load_checkpoint_state(&checkpoint_journal_path, claim_start.mission_id)?
        && (saved_ckpt.checkpoint_sha256 != resume_ctx.checkpoint_sha256
            || saved_ckpt.approval_request_id != resume_ctx.previous_evaluation_id
            || saved_ckpt.action_id != resume_ctx.action_id
            || saved_ckpt.action_intent_digest != resume_ctx.action_intent_digest)
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("resume-context diverge du checkpoint local persisté sur Pod 1"),
        });
    }

    let action_id = require_canonical_uuid(&resume_ctx.action_id, "action_id")?;

    if matches!(
        resume_ctx.decision,
        ResumeApprovalDecision::Denied | ResumeApprovalDecision::Revoked
    ) {
        let terminal_journal = PersistedResumeDispatchState {
            schema_version: String::from(SCHEMA_RESUME_JOURNAL_V2),
            mission_id: claim_start.mission_id.hyphenated().to_string(),
            attempt_id: claim_start.attempt_id.hyphenated().to_string(),
            stage: ResumeDispatchStage::DeniedOrRevoked,
            approval_id: resume_ctx.approval_id.clone(),
            previous_evaluation_id: resume_ctx.previous_evaluation_id.clone(),
            decision: resume_ctx.decision,
            action_id: resume_ctx.action_id.clone(),
            action_intent_digest: resume_ctx.action_intent_digest.clone(),
            dispatch_id: None,
            tool_proxy_url: None,
            execution_ref: None,
            output_digest: None,
        };
        save_resume_dispatch_state(&resume_journal_path, &terminal_journal)?;

        let ev_status = match resume_ctx.decision {
            ResumeApprovalDecision::Denied => WorkerEventStatus::Denied,
            ResumeApprovalDecision::Revoked => WorkerEventStatus::Revoked,
            ResumeApprovalDecision::Approved => WorkerEventStatus::Completed,
        };
        let end_event = WorkerEventRequest::new(
            claim_start.mission_id,
            claim_start.attempt_id,
            mission_kind,
            2,
            String::from("approval"),
            blob.step_id
                .unwrap_or_else(|| String::from("approval_gate")),
            100,
            ev_status,
            WorkerEventCounters::default(),
            Some(format!(
                "Execution halted on {} with zero external effects",
                resume_ctx.decision.as_str()
            )),
        )?;
        let _ev2 = http_client.publish_event(&end_event).await?;

        return Ok(WorkerResumeOutcome {
            schema_version: String::from(SCHEMA_WORKER_RESUME_OUTCOME_V2),
            status: resume_ctx.decision.as_str().to_owned(),
            mission_id: claim_start.mission_id,
            attempt_id: claim_start.attempt_id,
            claim_start,
            decision: resume_ctx.decision,
            approval_id: resume_ctx.approval_id,
            previous_evaluation_id: resume_ctx.previous_evaluation_id,
            action_id,
            action_intent_digest: resume_ctx.action_intent_digest,
            checkpoint_sha256: resume_ctx.checkpoint_sha256,
            external_effects_executed: 0,
            execution_ref: None,
            output_digest: None,
        });
    }

    let resolved_proxy_url = cli_proxy_override
        .or_else(|| cfg.tool_proxy_url().map(ToOwned::to_owned))
        .or_else(|| resume_ctx.tool_proxy_url.clone())
        .ok_or_else(|| BootstrapError::ConfigValidation {
            reason: String::from(
                "tool_proxy_url C15 requis pour exécuter l'effet approuvé sur Pod 2",
            ),
        })?;
    let proxy_url = validate_strict_https_endpoint_url(&resolved_proxy_url, "tool_proxy_url")?;

    let sanitized_payload = sanitize_empty_action_payload(blob.action_payload);
    validate_sanitized_action_payload(&sanitized_payload)?;

    let dispatch_id = derive_uuid(
        "tool-proxy-dispatch",
        &[
            claim_start.mission_id.as_bytes(),
            claim_start.attempt_id.as_bytes(),
            claim_start.claim_id.as_bytes(),
            action_id.as_bytes(),
            resume_ctx.approval_id.as_bytes(),
        ],
    );
    let proxy_req = ToolProxyExecuteRequest {
        schema_version: String::from(SCHEMA_TOOL_PROXY_EXECUTE_REQUEST_V1),
        mission_id: claim_start.mission_id.hyphenated().to_string(),
        attempt_id: claim_start.attempt_id.hyphenated().to_string(),
        dispatch_id: dispatch_id.hyphenated().to_string(),
        approval_id: resume_ctx.approval_id.clone(),
        previous_evaluation_id: resume_ctx.previous_evaluation_id.clone(),
        approval_digest: resume_ctx.approval_digest.clone(),
        action_id: resume_ctx.action_id.clone(),
        action_intent_digest: resume_ctx.action_intent_digest.clone(),
        payload: sanitized_payload,
    };

    // Écrire le marqueur Dispatching AVANT tout envoi réseau vers Tool Proxy C15 (at-most-once strict).
    let mut dispatch_state = PersistedResumeDispatchState {
        schema_version: String::from(SCHEMA_RESUME_JOURNAL_V2),
        mission_id: claim_start.mission_id.hyphenated().to_string(),
        attempt_id: claim_start.attempt_id.hyphenated().to_string(),
        stage: ResumeDispatchStage::Dispatching,
        approval_id: resume_ctx.approval_id.clone(),
        previous_evaluation_id: resume_ctx.previous_evaluation_id.clone(),
        decision: resume_ctx.decision,
        action_id: resume_ctx.action_id.clone(),
        action_intent_digest: resume_ctx.action_intent_digest.clone(),
        dispatch_id: Some(dispatch_id.hyphenated().to_string()),
        tool_proxy_url: Some(proxy_url.clone()),
        execution_ref: None,
        output_digest: None,
    };
    save_resume_dispatch_state(&resume_journal_path, &dispatch_state)?;

    let proxy_resp = match http_client
        .execute_tool_proxy_once(&proxy_url, &proxy_req)
        .await
    {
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

    dispatch_state.stage = ResumeDispatchStage::Executed;
    dispatch_state.execution_ref = Some(proxy_resp.execution_ref.clone());
    dispatch_state.output_digest = Some(proxy_resp.output_digest.clone());
    save_resume_dispatch_state(&resume_journal_path, &dispatch_state)?;

    let done_event = WorkerEventRequest::new(
        claim_start.mission_id,
        claim_start.attempt_id,
        mission_kind,
        2,
        String::from("complete"),
        blob.step_id
            .unwrap_or_else(|| String::from("tool_proxy_execute")),
        100,
        WorkerEventStatus::Completed,
        WorkerEventCounters {
            steps_completed: 1,
            steps_total: 1,
            llm_calls: 0,
            artifacts_deposited: 0,
            tool_calls: 1,
        },
        Some(String::from(
            "Approved action executed once via Tool Proxy C15",
        )),
    )?;
    let _ev2 = http_client.publish_event(&done_event).await?;

    Ok(WorkerResumeOutcome {
        schema_version: String::from(SCHEMA_WORKER_RESUME_OUTCOME_V2),
        status: String::from("executed"),
        mission_id: claim_start.mission_id,
        attempt_id: claim_start.attempt_id,
        claim_start,
        decision: resume_ctx.decision,
        approval_id: resume_ctx.approval_id,
        previous_evaluation_id: resume_ctx.previous_evaluation_id,
        action_id,
        action_intent_digest: resume_ctx.action_intent_digest,
        checkpoint_sha256: resume_ctx.checkpoint_sha256,
        external_effects_executed: 1,
        execution_ref: Some(proxy_resp.execution_ref),
        output_digest: Some(proxy_resp.output_digest),
    })
}

async fn save_checkpoint_with_retry(
    client: &AifmHttpClient,
    req: &WorkerCheckpointRequest,
    expires_at: i64,
    options: &BootstrapOptions,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<WorkerCheckpointReceipt, BootstrapError> {
    let mut attempt: u32 = 0;
    loop {
        attempt = attempt.saturating_add(1);
        match client.save_checkpoint_attempt(req).await? {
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
    req: &WorkerResumeContextRequest,
    expires_at: i64,
    options: &BootstrapOptions,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<WorkerResumeContext, BootstrapError> {
    let mut attempt: u32 = 0;
    loop {
        attempt = attempt.saturating_add(1);
        match client.fetch_resume_context_attempt(req).await? {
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
                "AIFM worker v2 waiting_human_approval: mission={} attempt={} approval_request_id={} action_id={} checkpoint_sha256={}",
                suspend.mission_id,
                suspend.attempt_id,
                suspend.approval_request_id,
                suspend.action_id,
                suspend.checkpoint_sha256,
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
        "AIFM worker resume {}: mission={} attempt={} approval_id={} action_id={} external_effects={}",
        outcome.status,
        outcome.mission_id,
        outcome.attempt_id,
        outcome.approval_id,
        outcome.action_id,
        outcome.external_effects_executed,
    );
    out
}
