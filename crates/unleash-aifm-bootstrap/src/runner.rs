// SPDX-License-Identifier: Apache-2.0
//! Exécution Tranche 2 AIFM C12 (`ADR-24`) : `claim-start` atomique, `CreateRun`/`StartRun`
//! épinglés, récupération `review-context` et réconciliation durable `review-report` / `/read`.

use std::fmt::Write as _;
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
    connect_and_preflight_daemon, derive_uuid, execute_bootstrap_to_ack_confirmed,
    extract_daemon_identity, object_from_value, send_checked_command,
    verify_pinned_workflow_readback_matches_report, wait_before_503_retry,
};
use crate::client::{AifmHttpClient, EndpointOutcome};
use crate::config::{AifmBootstrapConfig, ValidatedAifmBootstrapConfig};
use crate::error::BootstrapError;
use crate::journal::{
    BootstrapStage, PersistedBootstrapState, PersistedReviewState, ReviewStage,
    SCHEMA_REVIEW_JOURNAL_V1, acquire_lock_blocking, default_review_journal_path,
    load_bootstrap_state, load_review_state, save_bootstrap_state, save_review_state,
};
use crate::wire::{
    AppliedWorkflowReport, ERR_REVIEW_REPORT_CONFLICT, ERR_REVIEW_REPORT_NOT_RECORDED,
    SCHEMA_REVIEW_REPORT_V1, STATUS_WORKER_REVIEW_RECORDED, StartClaimDisposition,
    WorkerReviewContext, WorkerReviewContextRequest, WorkerReviewReportReadRequest,
    WorkerReviewReportReceipt, WorkerReviewReportRequest, WorkerStartClaim,
    WorkerStartClaimRequest, canonical_ascii_json_bytes, parse_canonical_uuid, prefixed_sha256,
    validate_git_revision_40, validate_report_markdown,
};

/// Version de schéma de la sortie structurée `ClaimStartOutcome`.
pub const SCHEMA_CLAIM_START_OUTCOME_V1: &str = "unleash.aifm-claim-start-outcome.v1";

/// Version de schéma de la sortie structurée `WorkerRunOutcome`.
pub const SCHEMA_WORKER_RUN_OUTCOME_V1: &str = "unleash.aifm-worker-run-outcome.v1";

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

/// Exécute `claim-start` + démarrage métier unique avec options explicites.
///
/// # Errors
/// Retourne [`BootstrapError::UncertainStartState`] si le journal est déjà en `claiming`,
/// `starting` ou `finished`, si `/claim-start` retourne `already_consumed` ou subit une issue
/// inconnue, ou si l'échéance expire après `emit_once`.
#[expect(
    clippy::too_many_lines,
    reason = "Machine à états séquentielle stricte at-most-once du bootstrap jusqu'au StartRun"
)]
pub async fn run_worker_claim_start_with_options(
    cfg: &AifmBootstrapConfig,
    options: BootstrapOptions,
    clock_now_secs: impl Fn() -> i64,
) -> Result<ClaimStartOutcome, BootstrapError> {
    let state_path = require_state_file_path(cfg)?;
    let (validated, material) = cfg.validate_and_load()?;
    let http_client = AifmHttpClient::new(&validated.trust, &material)?;
    drop(material);

    let mut ipc = connect_and_preflight_daemon(&validated, &options, &clock_now_secs).await?;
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
                "démarrage déjà engagé ou terminé pour cette tentative ; aucun redémarrage implicite autorisé",
            ),
        });
    }

    let mut state = match existing {
        Some(prev)
            if prev.effective_stage() == BootstrapStage::AckConfirmed
                && prev.report.is_some()
                && prev.run_id.is_some()
                && prev.tenant_id.is_some()
                && prev.policy_digest.is_some() =>
        {
            prev
        }
        other => {
            let (_outcome, confirmed) = execute_bootstrap_to_ack_confirmed(
                &validated,
                &http_client,
                &mut ipc,
                &daemon_identity,
                other.as_ref(),
                &options,
                &clock_now_secs,
            )
            .await?;
            confirmed
        }
    };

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

    Ok(ClaimStartOutcome {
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
    })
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
    cfg: &AifmBootstrapConfig,
    options: &ReviewRunOptions,
    require_finished_run: bool,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<(AifmHttpClient, PathBuf, ExpectedReviewBinding), BootstrapError> {
    let state_path = require_state_file_path(cfg)?;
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

fn resolve_review_journal_path(
    state_path: &Path,
    explicit: Option<&Path>,
) -> Result<PathBuf, BootstrapError> {
    match explicit {
        Some(path) => {
            assert_not_under_claude(path)?;
            if path == state_path {
                return Err(BootstrapError::ConfigValidation {
                    reason: String::from(
                        "review_journal_path doit être distinct de state_file_path",
                    ),
                });
            }
            Ok(path.to_path_buf())
        }
        None => default_review_journal_path(state_path),
    }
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
