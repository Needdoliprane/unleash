// SPDX-License-Identifier: Apache-2.0
//! Client HTTPS `mTLS` strict vers AIFM C12 (`reqwest` + `rustls`, `ADR-24`).

use std::path::PathBuf;
use std::time::Duration;

use reqwest::header::{
    AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER,
};
use reqwest::{Certificate, Client, Identity, StatusCode};
use unleash_platform::redact_url_for_audit;
use zeroize::Zeroizing;

use crate::config::{InstallationTrustConfig, LoadedTrustMaterial, read_bearer_token_file};
use crate::error::BootstrapError;
use crate::v2::{
    MAX_BATCH_REPORT_REQUEST_BYTES, MAX_WORKER_ARTIFACT_REQUEST_BYTES, MAX_WORKER_CHECKPOINT_BYTES,
    MAX_WORKER_EVENTS_PER_BATCH, MAX_WORKER_EVENTS_REQUEST_BYTES, WorkerArtifactUploadReceipt,
    WorkerArtifactUploadRequest, WorkerBatchReportReceipt, WorkerBatchReportRequest,
    WorkerCheckpointReceipt as BatchWorkerCheckpointReceipt,
    WorkerCheckpointRequest as BatchWorkerCheckpointRequest, WorkerEventBatchReceipt,
    WorkerEventBatchRequest, WorkerResumeContext as BatchWorkerResumeContext,
    WorkerResumeContextRequest as BatchWorkerResumeContextRequest,
    decode_batch_report_receipt_strict, decode_worker_artifact_receipt_strict,
    decode_worker_checkpoint_receipt_strict, decode_worker_events_receipt_strict,
    decode_worker_resume_context_strict,
};
use crate::wire::{
    AifmErrorCode, HEADER_MANIFEST_SHA256, HEADER_RECEIPT_SHA256, MAX_MANIFEST_BYTES,
    MAX_RECEIPT_BYTES, MAX_REQUEST_BYTES, MAX_REVIEW_BYTES, WorkerAcknowledgementReadRequest,
    WorkerAcknowledgementReceipt, WorkerAcknowledgementRequest, WorkerMissionManifest,
    WorkerMissionRequest, WorkerReviewContext, WorkerReviewContextRequest,
    WorkerReviewReportReadRequest, WorkerReviewReportReceipt, WorkerReviewReportRequest,
    WorkerStartClaim, WorkerStartClaimRequest, decode_error_strict, decode_manifest_strict,
    decode_receipt_strict, decode_review_context_strict, decode_review_report_strict,
    decode_start_claim_strict, encode_bounded_request_with_limit, verify_sha256_header,
};
use crate::wire_v2::{
    ERR_ARTIFACT_CONFLICT, ERR_ARTIFACT_NOT_RECORDED, MAX_ARTIFACT_RECEIPT_BYTES,
    MAX_ARTIFACT_REQUEST_BYTES, MAX_CHECKPOINT_REQUEST_BYTES, MAX_EVENT_REQUEST_BYTES,
    MAX_LLM_RELAY_REQUEST_BYTES, MAX_LLM_RELAY_RESPONSE_BYTES, MAX_RESUME_CONTEXT_BYTES,
    MAX_TOOL_PROXY_BYTES, ToolProxyExecuteRequest, ToolProxyExecuteResponse,
    WorkerArtifactReadRequest, WorkerArtifactReceipt, WorkerArtifactRequest,
    WorkerCheckpointReceipt, WorkerCheckpointRequest, WorkerEventReceipt, WorkerEventRequest,
    WorkerLlmRelayRequest, WorkerLlmRelayResponse, WorkerResumeContext, WorkerResumeContextRequest,
    decode_artifact_receipt_strict, decode_checkpoint_receipt_strict, decode_event_receipt_strict,
    decode_llm_relay_response_strict, decode_resume_context_strict,
    decode_tool_proxy_response_strict, extract_v2_conflict_code, validate_sanitized_action_payload,
    validate_strict_https_endpoint_url,
};

const FETCH_PATH: &str = "/internal/v1/worker-missions/fetch";
const ACKNOWLEDGE_PATH: &str = "/internal/v1/worker-missions/acknowledge";
const ACKNOWLEDGEMENT_READ_PATH: &str = "/internal/v1/worker-missions/acknowledgement";
const CLAIM_START_PATH: &str = "/internal/v1/worker-missions/claim-start";
const REVIEW_CONTEXT_PATH: &str = "/internal/v1/worker-missions/review-context";
const REVIEW_REPORT_PATH: &str = "/internal/v1/worker-missions/review-report";
const REVIEW_REPORT_READ_PATH: &str = "/internal/v1/worker-missions/review-report/read";
const LLM_RELAY_PATH: &str = "/internal/v1/worker-missions/llm-relay";
const ARTIFACTS_PATH: &str = "/internal/v1/worker-missions/artifacts";
const ARTIFACTS_READ_PATH: &str = "/internal/v1/worker-missions/artifacts/read";
const EVENTS_PATH: &str = "/internal/v1/worker-missions/events";
const CHECKPOINT_PATH: &str = "/internal/v1/worker-missions/checkpoint";
const RESUME_CONTEXT_PATH: &str = "/internal/v1/worker-missions/resume-context";
const WORKER_BATCH_REPORT_PATH: &str = "/internal/v1/worker-missions/batch-report";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Résultat d'un appel POST à AIFM C12 distinguant le succès, un `503` réessayable et un refus.
#[derive(Debug)]
pub(crate) enum EndpointOutcome<T> {
    Ok(T),
    Unavailable {
        status: u16,
        code: String,
        retry_after_secs: Option<u64>,
    },
}

/// Client HTTPS `mTLS` épinglé sur la CA serveur d'installation, sans proxy ni redirections.
#[derive(Clone)]
pub struct AifmHttpClient {
    http: Client,
    base_origin: String,
    bearer_token_path: Option<PathBuf>,
    fallback_bearer_token: Option<Zeroizing<String>>,
    allow_external: bool,
}

impl std::fmt::Debug for AifmHttpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AifmHttpClient")
            .field("base_origin", &redact_url_for_audit(&self.base_origin))
            .field("allow_external", &self.allow_external)
            .field(
                "bearer_token_path",
                &self.bearer_token_path.as_ref().map(|_| "<REDACTED_PATH>"),
            )
            .field(
                "bearer_token",
                &self
                    .bearer_token_path
                    .as_ref()
                    .map(|_| "<DYNAMIC_REDACTED>")
                    .or(self.fallback_bearer_token.as_ref().map(|_| "<REDACTED>")),
            )
            .finish_non_exhaustive()
    }
}

impl AifmHttpClient {
    /// Construit un client `reqwest` adossé à `rustls` avec épinglage CA exclusif et identité mTLS.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::TlsConfiguration`] si la CA ou l'identité client PEM est invalide.
    pub fn new(
        trust: &InstallationTrustConfig,
        material: &LoadedTrustMaterial,
    ) -> Result<Self, BootstrapError> {
        let ca_certs = Certificate::from_pem_bundle(&material.server_ca_pem).map_err(|err| {
            BootstrapError::TlsConfiguration {
                reason: format!("certificat CA serveur PEM invalide : {err}"),
            }
        })?;
        if ca_certs.is_empty() {
            return Err(BootstrapError::TlsConfiguration {
                reason: String::from("aucun certificat CA trouvé dans server_ca_pem_path"),
            });
        }
        let identity = Identity::from_pem(&material.client_identity_pem).map_err(|err| {
            BootstrapError::TlsConfiguration {
                reason: format!("identité client mTLS PEM invalide : {err}"),
            }
        })?;

        let http = Client::builder()
            .tls_backend_rustls()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .tls_certs_only(ca_certs)
            .identity(identity)
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|err| BootstrapError::TlsConfiguration {
                reason: format!("construction du client HTTPS mTLS échouée : {err}"),
            })?;

        Ok(Self {
            http,
            base_origin: trust.base_origin.clone(),
            bearer_token_path: trust.bearer_token_path.clone(),
            fallback_bearer_token: if trust.bearer_token_path.is_some() {
                None
            } else {
                material.bearer_token.clone()
            },
            allow_external: trust.allow_external,
        })
    }

    /// Force explicitement le drapeau de souveraineté `allow_external` pour ce client.
    #[must_use]
    pub const fn with_allow_external(mut self, allow_external: bool) -> Self {
        self.allow_external = allow_external;
        self
    }

    /// Indique si les appels relais LLM externes (`aifm_c14_relay`) sont autorisés.
    #[must_use]
    pub const fn allow_external(&self) -> bool {
        self.allow_external
    }

    /// Exécute `POST /internal/v1/worker-missions/fetch` avec vérification du digest HTTP exact.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas d'échec transport, rejet HTTP, dépassement de taille ou
    /// divergence `X-AIFM-Manifest-SHA256` / schéma.
    pub async fn fetch_manifest(
        &self,
        req: &WorkerMissionRequest,
    ) -> Result<WorkerMissionManifest, BootstrapError> {
        match self.fetch_manifest_attempt(req).await? {
            EndpointOutcome::Ok(manifest) => Ok(manifest),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(BootstrapError::AifmUnavailable {
                attempts: 1,
                last_status: Some(status),
                code: Some(code),
                reason: String::from("réponse 503 reçue sur /fetch"),
            }),
        }
    }

    /// Exécute `POST /internal/v1/worker-missions/acknowledge` avec vérification du reçu.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas d'échec transport, conflit `409`, rejet HTTP ou défaut
    /// d'intégrité du reçu.
    pub async fn acknowledge(
        &self,
        req: &WorkerAcknowledgementRequest,
    ) -> Result<WorkerAcknowledgementReceipt, BootstrapError> {
        match self.acknowledge_attempt(req).await? {
            EndpointOutcome::Ok(receipt) => Ok(receipt),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(BootstrapError::AifmUnavailable {
                attempts: 1,
                last_status: Some(status),
                code: Some(code),
                reason: String::from("réponse 503 reçue sur /acknowledge"),
            }),
        }
    }

    /// Exécute `POST /internal/v1/worker-missions/acknowledgement` pour relire le reçu durable.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas d'échec transport, absence (`409`), rejet HTTP ou
    /// défaut d'intégrité du reçu.
    pub async fn read_acknowledgement(
        &self,
        req: &WorkerAcknowledgementReadRequest,
    ) -> Result<WorkerAcknowledgementReceipt, BootstrapError> {
        match self.read_acknowledgement_attempt(req).await? {
            EndpointOutcome::Ok(receipt) => Ok(receipt),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(BootstrapError::AifmUnavailable {
                attempts: 1,
                last_status: Some(status),
                code: Some(code),
                reason: String::from("réponse 503 reçue sur /acknowledgement"),
            }),
        }
    }

    /// Exécute `POST /internal/v1/worker-missions/claim-start` pour consommer au plus une fois
    /// la permission atomique de démarrage métier.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas d'échec transport, conflit `409 START_CLAIM_CONFLICT`,
    /// rejet HTTP, `503` ou défaut d'intégrité du reçu.
    pub async fn claim_start(
        &self,
        req: &WorkerStartClaimRequest,
    ) -> Result<WorkerStartClaim, BootstrapError> {
        match self.claim_start_attempt(req).await? {
            EndpointOutcome::Ok(claim) => Ok(claim),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(BootstrapError::AifmUnavailable {
                attempts: 1,
                last_status: Some(status),
                code: Some(code),
                reason: String::from("réponse 503 reçue sur /claim-start"),
            }),
        }
    }

    /// Exécute `POST /internal/v1/worker-missions/review-context` pour obtenir le mandat métier figé.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas d'échec transport, rejet HTTP, `503` ou divergence de
    /// `task_digest` / `X-AIFM-Receipt-SHA256`.
    pub async fn fetch_review_context(
        &self,
        req: &WorkerReviewContextRequest,
    ) -> Result<WorkerReviewContext, BootstrapError> {
        match self.fetch_review_context_attempt(req).await? {
            EndpointOutcome::Ok(ctx) => Ok(ctx),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(BootstrapError::AifmUnavailable {
                attempts: 1,
                last_status: Some(status),
                code: Some(code),
                reason: String::from("réponse 503 reçue sur /review-context"),
            }),
        }
    }

    /// Exécute `POST /internal/v1/worker-missions/review-report` (`<= 64 KiB` JSON canonique).
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas de dépassement de taille, conflit `409`, rejet HTTP ou
    /// défaut d'intégrité du reçu.
    pub async fn submit_review_report(
        &self,
        req: &WorkerReviewReportRequest,
    ) -> Result<WorkerReviewReportReceipt, BootstrapError> {
        match self.submit_review_report_attempt(req).await? {
            EndpointOutcome::Ok(receipt) => Ok(receipt),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(BootstrapError::AifmUnavailable {
                attempts: 1,
                last_status: Some(status),
                code: Some(code),
                reason: String::from("réponse 503 reçue sur /review-report"),
            }),
        }
    }

    /// Exécute `POST /internal/v1/worker-missions/review-report/read` pour réconcilier un reçu.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] si aucun rapport n'est encore enregistré (`REVIEW_REPORT_NOT_RECORDED`),
    /// en cas de conflit, de rejet HTTP ou de défaut d'intégrité.
    pub async fn read_review_report(
        &self,
        req: &WorkerReviewReportReadRequest,
    ) -> Result<WorkerReviewReportReceipt, BootstrapError> {
        match self.read_review_report_attempt(req).await? {
            EndpointOutcome::Ok(receipt) => Ok(receipt),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(BootstrapError::AifmUnavailable {
                attempts: 1,
                last_status: Some(status),
                code: Some(code),
                reason: String::from("réponse 503 reçue sur /review-report/read"),
            }),
        }
    }

    /// Publie un lot borné d'événements d'exécution vers `POST /internal/v1/worker-missions/events` (`ADR-26`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] si le lot dépasse [`MAX_WORKER_EVENTS_PER_BATCH`], si le serveur
    /// répond `503`/rejet ou si le reçu viole le contrat d'intégrité.
    pub async fn publish_worker_events(
        &self,
        req: &WorkerEventBatchRequest,
    ) -> Result<WorkerEventBatchReceipt, BootstrapError> {
        if req.events.is_empty() || req.events.len() > MAX_WORKER_EVENTS_PER_BATCH {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "lot /events hors bornes ({} événement(s), attendu 1..={MAX_WORKER_EVENTS_PER_BATCH})",
                    req.events.len()
                ),
            });
        }
        match self
            .post_json(
                "events",
                EVENTS_PATH,
                req,
                MAX_WORKER_EVENTS_REQUEST_BYTES,
                HEADER_RECEIPT_SHA256,
                MAX_RECEIPT_BYTES,
            )
            .await?
        {
            EndpointOutcome::Ok(bytes) => decode_worker_events_receipt_strict(&bytes),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/events", status, code)),
        }
    }

    /// Dépose de façon idempotente un artefact structuré vers `POST /internal/v1/worker-missions/artifacts` (`C07`, `ADR-26`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas d'échec transport, rejet HTTP, conflit ou défaut d'intégrité.
    pub async fn upload_worker_artifact(
        &self,
        req: &WorkerArtifactUploadRequest,
    ) -> Result<WorkerArtifactUploadReceipt, BootstrapError> {
        match self
            .post_json(
                "artifacts",
                ARTIFACTS_PATH,
                req,
                MAX_WORKER_ARTIFACT_REQUEST_BYTES,
                HEADER_RECEIPT_SHA256,
                MAX_RECEIPT_BYTES,
            )
            .await?
        {
            EndpointOutcome::Ok(bytes) => decode_worker_artifact_receipt_strict(&bytes),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/artifacts", status, code)),
        }
    }

    /// Persiste un checkpoint vérifié (enveloppe `v2` batch) avant libération du Pod (`POST /internal/v1/worker-missions/checkpoint`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas d'échec transport, rejet HTTP ou défaut d'intégrité.
    pub async fn save_worker_checkpoint(
        &self,
        req: &BatchWorkerCheckpointRequest,
    ) -> Result<BatchWorkerCheckpointReceipt, BootstrapError> {
        match self
            .post_json(
                "checkpoint",
                CHECKPOINT_PATH,
                req,
                MAX_WORKER_CHECKPOINT_BYTES,
                HEADER_RECEIPT_SHA256,
                MAX_RECEIPT_BYTES,
            )
            .await?
        {
            EndpointOutcome::Ok(bytes) => decode_worker_checkpoint_receipt_strict(&bytes),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/checkpoint", status, code)),
        }
    }

    /// Recharge le checkpoint vérifié (enveloppe `v2` batch) sur Pod 2 (`POST /internal/v1/worker-missions/resume-context`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas d'échec transport, rejet HTTP ou défaut d'intégrité.
    pub async fn fetch_worker_resume_context(
        &self,
        req: &BatchWorkerResumeContextRequest,
    ) -> Result<BatchWorkerResumeContext, BootstrapError> {
        match self
            .post_json(
                "resume-context",
                RESUME_CONTEXT_PATH,
                req,
                MAX_REQUEST_BYTES,
                HEADER_RECEIPT_SHA256,
                MAX_WORKER_CHECKPOINT_BYTES,
            )
            .await?
        {
            EndpointOutcome::Ok(bytes) => decode_worker_resume_context_strict(&bytes),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/resume-context", status, code)),
        }
    }

    /// Soumet le rapport fermé par item d'un shard `per_event` ou `micro_batch` (`POST /internal/v1/worker-missions/batch-report`, `ADR-26`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas d'échec transport, rejet HTTP, conflit ou défaut d'intégrité.
    pub async fn submit_batch_report(
        &self,
        req: &WorkerBatchReportRequest,
    ) -> Result<WorkerBatchReportReceipt, BootstrapError> {
        match self
            .post_json(
                "batch-report",
                WORKER_BATCH_REPORT_PATH,
                req,
                MAX_BATCH_REPORT_REQUEST_BYTES,
                HEADER_RECEIPT_SHA256,
                MAX_RECEIPT_BYTES,
            )
            .await?
        {
            EndpointOutcome::Ok(bytes) => decode_batch_report_receipt_strict(&bytes),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/batch-report", status, code)),
        }
    }

    /// Exécute `POST /internal/v1/worker-missions/llm-relay` (relais LLM Zero-Secret `C14`).
    ///
    /// Refuse immédiatement **avant tout appel réseau** si `allow_external == false` (`LocalPro`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError::ConfigValidation`] si `allow_external == false`, ou
    /// [`BootstrapError`] en cas d'erreur de transport, rejet ou divergence d'identifiants.
    pub async fn relay_llm(
        &self,
        req: &WorkerLlmRelayRequest,
    ) -> Result<WorkerLlmRelayResponse, BootstrapError> {
        match self.relay_llm_attempt(req).await? {
            EndpointOutcome::Ok(resp) => Ok(resp),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/llm-relay", status, code)),
        }
    }

    /// Exécute `POST /internal/v1/worker-missions/artifacts` (`<= 16 MiB` utiles) avec vérification
    /// SHA-256 stricte sur requête et reçu.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas de dépassement de taille, défaut SHA-256, conflit `409` ou
    /// indisponibilité `503`.
    pub async fn deposit_artifact(
        &self,
        req: &WorkerArtifactRequest,
    ) -> Result<WorkerArtifactReceipt, BootstrapError> {
        match self.deposit_artifact_attempt(req).await? {
            EndpointOutcome::Ok(receipt) => Ok(receipt),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/artifacts", status, code)),
        }
    }

    /// Exécute `POST /internal/v1/worker-missions/artifacts/read` pour réconcilier un dépôt `C07`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] si l'artefact n'est pas enregistré (`409 ARTIFACT_NOT_RECORDED`
    /// ou `404`), en cas de conflit ou de défaut d'intégrité.
    pub async fn read_artifact(
        &self,
        req: &WorkerArtifactReadRequest,
    ) -> Result<WorkerArtifactReceipt, BootstrapError> {
        match self.read_artifact_attempt(req).await? {
            EndpointOutcome::Ok(receipt) => Ok(receipt),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/artifacts/read", status, code)),
        }
    }

    /// Dépose un artefact sur `/artifacts` et réconcilie automatiquement sur `/artifacts/read` en
    /// cas de perte de réponse ou de `503`, sans jamais changer `(artifact_id, idempotency_key)`.
    ///
    /// Retourne `(receipt, recovered_via_read)`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas de conflit durable `ARTIFACT_CONFLICT`, de défaut
    /// d'intégrité ou d'échec persistant après réconciliation.
    pub async fn deposit_artifact_with_recovery(
        &self,
        req: &WorkerArtifactRequest,
    ) -> Result<(WorkerArtifactReceipt, bool), BootstrapError> {
        let _decoded = req.validate_and_decode_bytes()?;
        match self.deposit_artifact_attempt(req).await {
            Ok(EndpointOutcome::Ok(receipt)) => return Ok((receipt, false)),
            Err(BootstrapError::AifmConflict {
                status,
                code,
                reason,
            }) if code == ERR_ARTIFACT_CONFLICT => {
                return Err(BootstrapError::AifmConflict {
                    status,
                    code,
                    reason,
                });
            }
            Err(
                err @ (BootstrapError::ConfigValidation { .. }
                | BootstrapError::IntegrityViolation { .. }),
            ) => return Err(err),
            Ok(EndpointOutcome::Unavailable { .. }) | Err(_) => {}
        }

        let mission_uuid = crate::wire_v2::require_canonical_uuid(&req.mission_id, "mission_id")?;
        let attempt_uuid = crate::wire_v2::require_canonical_uuid(&req.attempt_id, "attempt_id")?;
        let artifact_uuid =
            crate::wire_v2::require_canonical_uuid(&req.artifact_id, "artifact_id")?;
        let read_req = WorkerArtifactReadRequest::new(
            mission_uuid,
            attempt_uuid,
            artifact_uuid,
            req.idempotency_key.clone(),
        );
        match self.read_artifact_attempt(&read_req).await {
            Ok(EndpointOutcome::Ok(receipt)) => {
                verify_artifact_receipt_matches(&receipt, req)?;
                Ok((receipt, true))
            }
            Err(BootstrapError::AifmConflict { ref code, .. })
                if code == ERR_ARTIFACT_NOT_RECORDED =>
            {
                let receipt = self.deposit_artifact(req).await?;
                Ok((receipt, false))
            }
            Err(BootstrapError::AifmRejected { status: 404, .. }) => {
                let receipt = self.deposit_artifact(req).await?;
                Ok((receipt, false))
            }
            Ok(EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            }) => Err(endpoint_unavailable_error("/artifacts/read", status, code)),
            Err(err) => Err(err),
        }
    }

    /// Publie un jalon d'exécution expurgé sur `POST /internal/v1/worker-missions/events` (`<= 8 KiB`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] si le texte contient un secret/payload brut, dépasse `8 KiB`
    /// ou est rejeté par AIFM.
    pub async fn publish_event(
        &self,
        req: &WorkerEventRequest,
    ) -> Result<WorkerEventReceipt, BootstrapError> {
        match self.publish_event_attempt(req).await? {
            EndpointOutcome::Ok(receipt) => Ok(receipt),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/events", status, code)),
        }
    }

    /// Persiste un checkpoint suspendu (`WAITING_HUMAN_APPROVAL`) avant arrêt propre du Pod 1.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas de digest invalide, rejet HTTP, `503` ou reçu divergent.
    pub async fn save_checkpoint(
        &self,
        req: &WorkerCheckpointRequest,
    ) -> Result<WorkerCheckpointReceipt, BootstrapError> {
        match self.save_checkpoint_attempt(req).await? {
            EndpointOutcome::Ok(receipt) => Ok(receipt),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/checkpoint", status, code)),
        }
    }

    /// Récupère et vérifie le checkpoint et le reçu `C15`/`GuardPort v1.1` pour Pod 2.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas d'échec transport, rejet HTTP, `503` ou falsification du
    /// digest/évaluation/mission.
    pub async fn fetch_resume_context(
        &self,
        req: &WorkerResumeContextRequest,
    ) -> Result<WorkerResumeContext, BootstrapError> {
        match self.fetch_resume_context_attempt(req).await? {
            EndpointOutcome::Ok(ctx) => Ok(ctx),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/resume-context", status, code)),
        }
    }

    /// Émet **au plus une fois** (zéro retry automatique) la requête d'exécution approuvée vers le
    /// Tool Proxy `C15` (`POST <tool_proxy_url>`).
    ///
    /// Toute coupure réseau, expiration ou `503` est remontée telle quelle pour bascule en issue
    /// inconnue (`OutcomeUnknown` / `UncertainStartState`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas d'URL non HTTPS, payload sensible, transport incertain,
    /// rejet HTTP ou divergence du reçu d'exécution.
    pub async fn execute_tool_proxy_once(
        &self,
        tool_proxy_url: &str,
        req: &ToolProxyExecuteRequest,
    ) -> Result<ToolProxyExecuteResponse, BootstrapError> {
        let normalized_url = validate_strict_https_endpoint_url(tool_proxy_url, "tool_proxy_url")?;
        validate_sanitized_action_payload(&req.payload)?;
        let audit_origin = reqwest::Url::parse(&normalized_url).map_or_else(
            |_| normalized_url.clone(),
            |u| match (u.host_str(), u.port()) {
                (Some(h), Some(p)) => format!("https://{h}:{p}"),
                (Some(h), None) => format!("https://{h}"),
                _ => normalized_url.clone(),
            },
        );
        match self
            .post_json_to_url(
                "tool-proxy/execute",
                (&normalized_url, &audit_origin),
                req,
                MAX_TOOL_PROXY_BYTES,
                (HEADER_RECEIPT_SHA256, false),
                MAX_TOOL_PROXY_BYTES,
            )
            .await?
        {
            EndpointOutcome::Ok(bytes) => {
                let resp = decode_tool_proxy_response_strict(&bytes)?;
                if resp.mission_id != req.mission_id
                    || resp.action_id != req.action_id
                    || resp.action_intent_digest != req.action_intent_digest
                    || resp.approval_id != req.approval_id
                    || resp.dispatch_id != req.dispatch_id
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "réponse Tool Proxy C15 divergente des identifiants/digest approuvés",
                        ),
                    });
                }
                Ok(resp)
            }
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(BootstrapError::UncertainStartState {
                stage: String::from("dispatching"),
                reason: format!(
                    "réponse HTTP {status} ({code}) après émission unique vers Tool Proxy C15 ; aucun retry automatique"
                ),
            }),
        }
    }

    pub(crate) async fn relay_llm_attempt(
        &self,
        req: &WorkerLlmRelayRequest,
    ) -> Result<EndpointOutcome<WorkerLlmRelayResponse>, BootstrapError> {
        if !self.allow_external || !req.allow_external {
            return Err(BootstrapError::ConfigValidation {
                reason: String::from(
                    "relais LLM externe /llm-relay refusé (allow_external=false, profil Hector Local Pro)",
                ),
            });
        }
        req.validate()?;
        match self
            .post_decoded(
                "llm-relay",
                LLM_RELAY_PATH,
                req,
                MAX_LLM_RELAY_REQUEST_BYTES,
                MAX_LLM_RELAY_RESPONSE_BYTES,
                decode_llm_relay_response_strict,
            )
            .await?
        {
            EndpointOutcome::Ok(resp) => {
                if resp.mission_id != req.mission_id
                    || resp.attempt_id != req.attempt_id
                    || resp.step_id != req.step_id
                    || resp.idempotency_key != req.idempotency_key
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "réponse /llm-relay divergente de (mission_id, attempt_id, step_id, idempotency_key)",
                        ),
                    });
                }
                Ok(EndpointOutcome::Ok(resp))
            }
            unavailable @ EndpointOutcome::Unavailable { .. } => Ok(unavailable),
        }
    }

    pub(crate) async fn deposit_artifact_attempt(
        &self,
        req: &WorkerArtifactRequest,
    ) -> Result<EndpointOutcome<WorkerArtifactReceipt>, BootstrapError> {
        let _ = req.validate_and_decode_bytes()?;
        match self
            .post_decoded(
                "artifacts",
                ARTIFACTS_PATH,
                req,
                MAX_ARTIFACT_REQUEST_BYTES,
                MAX_ARTIFACT_RECEIPT_BYTES,
                decode_artifact_receipt_strict,
            )
            .await?
        {
            EndpointOutcome::Ok(receipt) => {
                verify_artifact_receipt_matches(&receipt, req)?;
                Ok(EndpointOutcome::Ok(receipt))
            }
            unavailable @ EndpointOutcome::Unavailable { .. } => Ok(unavailable),
        }
    }

    pub(crate) async fn read_artifact_attempt(
        &self,
        req: &WorkerArtifactReadRequest,
    ) -> Result<EndpointOutcome<WorkerArtifactReceipt>, BootstrapError> {
        match self
            .post_decoded(
                "artifacts/read",
                ARTIFACTS_READ_PATH,
                req,
                MAX_REQUEST_BYTES,
                MAX_ARTIFACT_RECEIPT_BYTES,
                decode_artifact_receipt_strict,
            )
            .await?
        {
            EndpointOutcome::Ok(receipt) => {
                if receipt.mission_id != req.mission_id
                    || receipt.attempt_id != req.attempt_id
                    || receipt.artifact_id != req.artifact_id
                    || receipt.idempotency_key != req.idempotency_key
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "reçu /artifacts/read divergent de l'artefact ou de l'idempotency_key demandée",
                        ),
                    });
                }
                Ok(EndpointOutcome::Ok(receipt))
            }
            unavailable @ EndpointOutcome::Unavailable { .. } => Ok(unavailable),
        }
    }

    pub(crate) async fn publish_event_attempt(
        &self,
        req: &WorkerEventRequest,
    ) -> Result<EndpointOutcome<WorkerEventReceipt>, BootstrapError> {
        req.validate()?;
        match self
            .post_decoded(
                "events",
                EVENTS_PATH,
                req,
                MAX_EVENT_REQUEST_BYTES,
                MAX_EVENT_REQUEST_BYTES,
                decode_event_receipt_strict,
            )
            .await?
        {
            EndpointOutcome::Ok(receipt) => {
                if receipt.mission_id != req.mission_id
                    || receipt.attempt_id != req.attempt_id
                    || receipt.event_seq != req.event_seq
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "reçu /events divergent de (mission_id, attempt_id, event_seq)",
                        ),
                    });
                }
                Ok(EndpointOutcome::Ok(receipt))
            }
            unavailable @ EndpointOutcome::Unavailable { .. } => Ok(unavailable),
        }
    }

    pub(crate) async fn save_checkpoint_attempt(
        &self,
        req: &WorkerCheckpointRequest,
    ) -> Result<EndpointOutcome<WorkerCheckpointReceipt>, BootstrapError> {
        req.validate()?;
        match self
            .post_decoded(
                "checkpoint",
                CHECKPOINT_PATH,
                req,
                MAX_CHECKPOINT_REQUEST_BYTES,
                MAX_ARTIFACT_RECEIPT_BYTES,
                decode_checkpoint_receipt_strict,
            )
            .await?
        {
            EndpointOutcome::Ok(receipt) => {
                if receipt.mission_id != req.mission_id
                    || receipt.attempt_id != req.attempt_id
                    || receipt.state != req.state
                    || receipt.approval_request_id != req.approval_request_id
                    || receipt.action_id != req.action_id
                    || receipt.action_intent_digest != req.action_intent_digest
                    || receipt.step_id != req.step_id
                    || receipt.checkpoint_sha256 != req.checkpoint_sha256
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "reçu /checkpoint divergent de l'état, digest ou approbation émise",
                        ),
                    });
                }
                Ok(EndpointOutcome::Ok(receipt))
            }
            unavailable @ EndpointOutcome::Unavailable { .. } => Ok(unavailable),
        }
    }

    pub(crate) async fn fetch_resume_context_attempt(
        &self,
        req: &WorkerResumeContextRequest,
    ) -> Result<EndpointOutcome<WorkerResumeContext>, BootstrapError> {
        match self
            .post_decoded(
                "resume-context",
                RESUME_CONTEXT_PATH,
                req,
                MAX_REQUEST_BYTES,
                MAX_RESUME_CONTEXT_BYTES,
                decode_resume_context_strict,
            )
            .await?
        {
            EndpointOutcome::Ok(ctx) => {
                if ctx.mission_id != req.mission_id || ctx.attempt_id != req.attempt_id {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "réponse /resume-context divergente de (mission_id, attempt_id)",
                        ),
                    });
                }
                Ok(EndpointOutcome::Ok(ctx))
            }
            unavailable @ EndpointOutcome::Unavailable { .. } => Ok(unavailable),
        }
    }

    async fn post_decoded<Req: serde::Serialize, Resp>(
        &self,
        operation: &'static str,
        path: &str,
        req: &Req,
        max_request_bytes: usize,
        max_success_bytes: usize,
        decode: fn(&[u8]) -> Result<Resp, BootstrapError>,
    ) -> Result<EndpointOutcome<Resp>, BootstrapError> {
        match self
            .post_json(
                operation,
                path,
                req,
                max_request_bytes,
                HEADER_RECEIPT_SHA256,
                max_success_bytes,
            )
            .await?
        {
            EndpointOutcome::Ok(bytes) => decode(&bytes).map(EndpointOutcome::Ok),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            } => Ok(EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            }),
        }
    }

    pub(crate) async fn fetch_manifest_attempt(
        &self,
        req: &WorkerMissionRequest,
    ) -> Result<EndpointOutcome<WorkerMissionManifest>, BootstrapError> {
        match self
            .post_json(
                "fetch",
                FETCH_PATH,
                req,
                MAX_REQUEST_BYTES,
                HEADER_MANIFEST_SHA256,
                MAX_MANIFEST_BYTES,
            )
            .await?
        {
            EndpointOutcome::Ok(bytes) => decode_manifest_strict(&bytes).map(EndpointOutcome::Ok),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            } => Ok(EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            }),
        }
    }

    pub(crate) async fn acknowledge_attempt(
        &self,
        req: &WorkerAcknowledgementRequest,
    ) -> Result<EndpointOutcome<WorkerAcknowledgementReceipt>, BootstrapError> {
        match self
            .post_json(
                "acknowledge",
                ACKNOWLEDGE_PATH,
                req,
                MAX_REQUEST_BYTES,
                HEADER_RECEIPT_SHA256,
                MAX_RECEIPT_BYTES,
            )
            .await?
        {
            EndpointOutcome::Ok(bytes) => decode_receipt_strict(&bytes).map(EndpointOutcome::Ok),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            } => Ok(EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            }),
        }
    }

    pub(crate) async fn read_acknowledgement_attempt(
        &self,
        req: &WorkerAcknowledgementReadRequest,
    ) -> Result<EndpointOutcome<WorkerAcknowledgementReceipt>, BootstrapError> {
        match self
            .post_json(
                "acknowledgement",
                ACKNOWLEDGEMENT_READ_PATH,
                req,
                MAX_REQUEST_BYTES,
                HEADER_RECEIPT_SHA256,
                MAX_RECEIPT_BYTES,
            )
            .await?
        {
            EndpointOutcome::Ok(bytes) => decode_receipt_strict(&bytes).map(EndpointOutcome::Ok),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            } => Ok(EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            }),
        }
    }

    pub(crate) async fn claim_start_attempt(
        &self,
        req: &WorkerStartClaimRequest,
    ) -> Result<EndpointOutcome<WorkerStartClaim>, BootstrapError> {
        match self
            .post_json(
                "claim-start",
                CLAIM_START_PATH,
                req,
                MAX_REQUEST_BYTES,
                HEADER_RECEIPT_SHA256,
                MAX_RECEIPT_BYTES,
            )
            .await?
        {
            EndpointOutcome::Ok(bytes) => {
                decode_start_claim_strict(&bytes).map(EndpointOutcome::Ok)
            }
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            } => Ok(EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            }),
        }
    }

    pub(crate) async fn fetch_review_context_attempt(
        &self,
        req: &WorkerReviewContextRequest,
    ) -> Result<EndpointOutcome<WorkerReviewContext>, BootstrapError> {
        match self
            .post_json(
                "review-context",
                REVIEW_CONTEXT_PATH,
                req,
                MAX_REQUEST_BYTES,
                HEADER_RECEIPT_SHA256,
                MAX_REVIEW_BYTES,
            )
            .await?
        {
            EndpointOutcome::Ok(bytes) => {
                decode_review_context_strict(&bytes).map(EndpointOutcome::Ok)
            }
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            } => Ok(EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            }),
        }
    }

    pub(crate) async fn submit_review_report_attempt(
        &self,
        req: &WorkerReviewReportRequest,
    ) -> Result<EndpointOutcome<WorkerReviewReportReceipt>, BootstrapError> {
        req.validate()?;
        match self
            .post_json(
                "review-report",
                REVIEW_REPORT_PATH,
                req,
                MAX_REVIEW_BYTES,
                HEADER_RECEIPT_SHA256,
                MAX_REVIEW_BYTES,
            )
            .await?
        {
            EndpointOutcome::Ok(bytes) => {
                decode_review_report_strict(&bytes).map(EndpointOutcome::Ok)
            }
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            } => Ok(EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            }),
        }
    }

    pub(crate) async fn read_review_report_attempt(
        &self,
        req: &WorkerReviewReportReadRequest,
    ) -> Result<EndpointOutcome<WorkerReviewReportReceipt>, BootstrapError> {
        match self
            .post_json(
                "review-report/read",
                REVIEW_REPORT_READ_PATH,
                req,
                MAX_REQUEST_BYTES,
                HEADER_RECEIPT_SHA256,
                MAX_REVIEW_BYTES,
            )
            .await?
        {
            EndpointOutcome::Ok(bytes) => {
                decode_review_report_strict(&bytes).map(EndpointOutcome::Ok)
            }
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            } => Ok(EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs,
            }),
        }
    }

    async fn post_json<T: serde::Serialize>(
        &self,
        operation: &'static str,
        path: &str,
        payload: &T,
        max_request_bytes: usize,
        sha_header_name: &str,
        max_success_bytes: usize,
    ) -> Result<EndpointOutcome<Vec<u8>>, BootstrapError> {
        let url = format!("{}{}", self.base_origin, path);
        self.post_json_to_url(
            operation,
            (&url, &self.base_origin),
            payload,
            max_request_bytes,
            (sha_header_name, true),
            max_success_bytes,
        )
        .await
    }

    async fn post_json_to_url<T: serde::Serialize>(
        &self,
        operation: &'static str,
        target: (&str, &str),
        payload: &T,
        max_request_bytes: usize,
        sha_header: (&str, bool),
        max_success_bytes: usize,
    ) -> Result<EndpointOutcome<Vec<u8>>, BootstrapError> {
        let (url, audit_origin) = target;
        let body_bytes = encode_bounded_request_with_limit(payload, max_request_bytes)?;
        let content_len = body_bytes.len();
        let (sha_header_name, mandatory_sha_header) = sha_header;

        // Relire dynamiquement le jeton porteur projeté à chaque requête POST (`ADR-24`).
        let dynamic_token = if let Some(ref token_path) = self.bearer_token_path {
            let path_owned = token_path.clone();
            let token = tokio::task::spawn_blocking(move || read_bearer_token_file(&path_owned))
                .await
                .map_err(|err| BootstrapError::ConfigValidation {
                    reason: format!("lecture du jeton porteur interrompue : {err}"),
                })??;
            Some(token)
        } else {
            self.fallback_bearer_token.clone()
        };

        let mut builder = self
            .http
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .header(CONTENT_LENGTH, content_len);
        if let Some(ref token) = dynamic_token {
            builder = builder.header(AUTHORIZATION, build_sensitive_bearer_header(token)?);
        }
        let mut response =
            builder
                .body(body_bytes)
                .send()
                .await
                .map_err(|err| BootstrapError::HttpTransport {
                    operation,
                    timed_out: !err.is_connect(),
                    reason: sanitize_reqwest_error(&err, audit_origin),
                })?;

        let status = response.status();
        let headers = response.headers().clone();

        if status == StatusCode::OK {
            let raw = read_bounded_response(
                &mut response,
                max_success_bytes,
                operation,
                false,
                audit_origin,
            )
            .await?;
            let header_strs = collect_header_values(&headers, sha_header_name)?;
            if mandatory_sha_header || !header_strs.is_empty() {
                verify_sha256_header(sha_header_name, &header_strs, &raw)?;
            }
            return Ok(EndpointOutcome::Ok(raw));
        }

        let err_bytes = read_bounded_response(
            &mut response,
            MAX_REQUEST_BYTES,
            operation,
            true,
            audit_origin,
        )
        .await?;
        classify_error_response(operation, status, &headers, &err_bytes)
    }
}

fn verify_artifact_receipt_matches(
    receipt: &WorkerArtifactReceipt,
    req: &WorkerArtifactRequest,
) -> Result<(), BootstrapError> {
    if receipt.mission_id != req.mission_id
        || receipt.attempt_id != req.attempt_id
        || receipt.artifact_id != req.artifact_id
        || receipt.idempotency_key != req.idempotency_key
        || receipt.content_type != req.content_type
        || receipt.sha256 != req.sha256
        || receipt.byte_len != req.byte_len
        || receipt.metadata != req.metadata
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "reçu /artifacts divergent de l'artefact, sha256 ou métadonnées émises",
            ),
        });
    }
    Ok(())
}

fn endpoint_unavailable_error(operation: &str, status: u16, code: String) -> BootstrapError {
    BootstrapError::AifmUnavailable {
        attempts: 1,
        last_status: Some(status),
        code: Some(code),
        reason: format!("réponse 503 reçue sur {operation}"),
    }
}

fn build_sensitive_bearer_header(token: &Zeroizing<String>) -> Result<HeaderValue, BootstrapError> {
    let auth_header = Zeroizing::new(format!("Bearer {}", token.as_str()));
    let mut header_val = HeaderValue::from_str(auth_header.as_str()).map_err(|_| {
        BootstrapError::ConfigValidation {
            reason: String::from("jeton porteur incompatible avec un en-tête HTTP Authorization"),
        }
    })?;
    header_val.set_sensitive(true);
    Ok(header_val)
}

fn classify_error_response<T>(
    operation: &'static str,
    status: StatusCode,
    headers: &HeaderMap,
    err_bytes: &[u8],
) -> Result<EndpointOutcome<T>, BootstrapError> {
    let parsed_err = if err_bytes.is_empty() {
        None
    } else {
        match decode_error_strict(err_bytes) {
            Ok(err) => Some(err),
            Err(err) => {
                if status != StatusCode::CONFLICT || extract_v2_conflict_code(err_bytes).is_none() {
                    tracing::warn!(
                        operation,
                        status = status.as_u16(),
                        reason = %err,
                        "Réponse d'erreur AIFM malformée ou hors contrat : repli HTTP générique"
                    );
                }
                None
            }
        }
    };
    let retry_after_secs = parse_retry_after(headers);
    let code = parsed_err.as_ref().map_or_else(
        || {
            if status == StatusCode::CONFLICT
                && let Some(v2_code) = extract_v2_conflict_code(err_bytes)
            {
                return v2_code;
            }
            format!("HTTP_{}", status.as_u16())
        },
        |e| e.code.as_str().to_owned(),
    );
    let retryable = parsed_err.as_ref().is_some_and(|e| e.retryable);
    let is_retryable_503 = status == StatusCode::SERVICE_UNAVAILABLE
        && parsed_err
            .as_ref()
            .is_some_and(|e| e.code == AifmErrorCode::MissionUnavailable || e.retryable);

    if is_retryable_503 {
        return Ok(EndpointOutcome::Unavailable {
            status: status.as_u16(),
            code,
            retry_after_secs,
        });
    }
    if status == StatusCode::CONFLICT {
        return Err(BootstrapError::AifmConflict {
            status: status.as_u16(),
            code,
            reason: format!("conflit signalé sur '{operation}'"),
        });
    }
    Err(BootstrapError::AifmRejected {
        status: status.as_u16(),
        code,
        retryable,
        retry_after_secs,
    })
}

async fn read_bounded_response(
    response: &mut reqwest::Response,
    max_bytes: usize,
    operation: &'static str,
    allow_empty: bool,
    base_origin: &str,
) -> Result<Vec<u8>, BootstrapError> {
    let max_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    if let Some(len) = response.content_length()
        && len > max_u64
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "réponse '{operation}' trop volumineuse selon Content-Length ({len} > {max_bytes})"
            ),
        });
    }
    let mut out = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| BootstrapError::HttpTransport {
            operation,
            timed_out: true,
            reason: sanitize_reqwest_error(&err, base_origin),
        })?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!("réponse '{operation}' dépasse le plafond de {max_bytes} octets"),
            });
        }
        out.extend_from_slice(&chunk);
    }
    if out.is_empty() && !allow_empty {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!("réponse HTTP 200 '{operation}' vide"),
        });
    }
    Ok(out)
}

fn collect_header_values<'a>(
    headers: &'a HeaderMap,
    header_name: &str,
) -> Result<Vec<&'a str>, BootstrapError> {
    let mut out = Vec::new();
    for value in headers.get_all(header_name) {
        let text = value
            .to_str()
            .map_err(|_| BootstrapError::IntegrityViolation {
                reason: format!("en-tête {header_name} non ASCII"),
            })?;
        out.push(text);
    }
    Ok(out)
}

fn parse_retry_after(headers: &HeaderMap) -> Option<u64> {
    let mut values = headers.get_all(RETRY_AFTER).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    first.to_str().ok()?.trim().parse::<u64>().ok()
}

fn sanitize_reqwest_error(err: &reqwest::Error, base_origin: &str) -> String {
    let redacted_origin = redact_url_for_audit(base_origin);
    if err.is_timeout() {
        return format!("délai expiré lors de l'échange avec {redacted_origin}");
    }
    if err.is_connect() {
        return format!("connexion HTTPS mTLS impossible vers {redacted_origin}");
    }
    format!("erreur réseau ou perte de réponse envers {redacted_origin}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_header_is_marked_sensitive_and_hidden_in_debug() {
        let token = Zeroizing::new(String::from("top-secret-jwt-value"));
        let val = build_sensitive_bearer_header(&token).unwrap();
        assert!(val.is_sensitive());
        let dbg = format!("{val:?}");
        assert!(!dbg.contains("top-secret-jwt-value"));
        assert!(dbg.contains("Sensitive"));
    }

    #[test]
    fn empty_403_409_503_and_non_retryable_503_are_classified_cleanly() {
        let headers = HeaderMap::new();

        let err_403 =
            classify_error_response::<()>("acknowledge", StatusCode::FORBIDDEN, &headers, &[])
                .unwrap_err();
        assert!(matches!(
            err_403,
            BootstrapError::AifmRejected {
                status: 403,
                retryable: false,
                ..
            }
        ));

        let err_409 =
            classify_error_response::<()>("acknowledge", StatusCode::CONFLICT, &headers, &[])
                .unwrap_err();
        assert!(matches!(
            err_409,
            BootstrapError::AifmConflict { status: 409, .. }
        ));

        let err_empty_503 =
            classify_error_response::<()>("fetch", StatusCode::SERVICE_UNAVAILABLE, &headers, &[])
                .unwrap_err();
        assert!(matches!(
            err_empty_503,
            BootstrapError::AifmRejected {
                status: 503,
                retryable: false,
                ..
            }
        ));

        // Code absent de l'enum fermé aifm.worker-mission-error.v1 -> branche de réponse malformée (`HTTP_503`, `retryable: false`).
        let non_retry_body = br#"{"schema_version":"aifm.worker-mission-error.v1","code":"GATEWAY_DISABLED","retryable":false}"#;
        let err_json_503 = classify_error_response::<()>(
            "fetch",
            StatusCode::SERVICE_UNAVAILABLE,
            &headers,
            non_retry_body,
        )
        .unwrap_err();
        assert!(matches!(
            err_json_503,
            BootstrapError::AifmRejected {
                status: 503,
                ref code,
                retryable: false,
                ..
            } if code == "HTTP_503"
        ));

        let contract_non_retry_503 = br#"{"schema_version":"aifm.worker-mission-error.v1","code":"INVALID_REQUEST","retryable":false}"#;
        let err_contract_503 = classify_error_response::<()>(
            "fetch",
            StatusCode::SERVICE_UNAVAILABLE,
            &headers,
            contract_non_retry_503,
        )
        .unwrap_err();
        assert!(matches!(
            err_contract_503,
            BootstrapError::AifmRejected {
                status: 503,
                ref code,
                retryable: false,
                ..
            } if code == "INVALID_REQUEST"
        ));

        let mut retry_headers = HeaderMap::new();
        retry_headers.insert(RETRY_AFTER, HeaderValue::from_static("3"));
        let ok_503 = br#"{"schema_version":"aifm.worker-mission-error.v1","code":"MISSION_UNAVAILABLE","retryable":true}"#;
        let outcome = classify_error_response::<()>(
            "fetch",
            StatusCode::SERVICE_UNAVAILABLE,
            &retry_headers,
            ok_503,
        )
        .unwrap();
        assert!(matches!(
            outcome,
            EndpointOutcome::Unavailable {
                status: 503,
                retry_after_secs: Some(3),
                ..
            }
        ));
    }
}
