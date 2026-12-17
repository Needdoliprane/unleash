// SPDX-License-Identifier: Apache-2.0
//! Client HTTPS `mTLS` strict vers AIFM C12 (`reqwest` + `rustls`, `ADR-24`, `ADR-25`, `ADR-26`).
//!
//! Implémente :
//! - les 7 routes historiques `AIFM-023` (`aifm.worker-mission-error.v1`, `X-AIFM-Manifest-SHA256`
//!   sur `/fetch` v1/v2, `X-AIFM-Receipt-SHA256` sur les autres) ;
//! - les 9 routes canoniques `worker-missions.v2` (`worker-missions-v2.openapi.yaml`) avec
//!   en-têtes obligatoires `X-Correlation-Id`, `Idempotency-Key`, `X-Request-Digest` (SHA-256
//!   RFC 8785 UTF-8), vérification stricte de `X-AIFM-Receipt-SHA256`, `Cache-Control: no-store`,
//!   `X-Correlation-Id` en réponse et enveloppe fermée `ErrorResponse` v2.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{
    ACCEPT, AUTHORIZATION, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderValue,
    RETRY_AFTER,
};
use reqwest::{Certificate, Client, Identity, StatusCode};
use unleash_platform::redact_url_for_audit;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::config::{InstallationTrustConfig, LoadedTrustMaterial, read_bearer_token_file};
use crate::error::BootstrapError;
use crate::v2::{
    MAX_BATCH_REPORT_READ_RESPONSE_BYTES, MAX_BATCH_REPORT_REQUEST_BYTES,
    MAX_ITEM_COMMIT_REQUEST_BYTES, MAX_SHARD_CONTEXT_REQUEST_BYTES, MAX_SHARD_RESPONSE_BYTES,
    WorkerAttemptReceiptStatusResponse, WorkerBatchReportReceipt, WorkerBatchReportRequest,
    WorkerItemCommitReceipt, WorkerItemCommitRequest, WorkerShardContextRequest,
    WorkerShardContextResponse, decode_attempt_receipt_status_response_strict,
    decode_batch_report_receipt_strict, decode_item_commit_receipt_strict,
    decode_shard_context_strict,
};
use crate::wire::{
    AifmErrorCode, HEADER_MANIFEST_SHA256, HEADER_RECEIPT_SHA256, MAX_ATTACHMENT_PAGE_BYTES,
    MAX_MANIFEST_BYTES, MAX_RECEIPT_BYTES, MAX_REQUEST_BYTES, MAX_REVIEW_BYTES,
    WorkerAcknowledgementReadRequest, WorkerAcknowledgementReceipt, WorkerAcknowledgementRequest,
    WorkerMissionManifest, WorkerMissionRequest, WorkerReviewContext, WorkerReviewContextRequest,
    WorkerReviewReportReadRequest, WorkerReviewReportReceipt, WorkerReviewReportRequest,
    WorkerStartClaim, WorkerStartClaimRequest, WorkerWebhookAttachmentPageRequest,
    WorkerWebhookAttachmentPageResponse, WorkflowExecutionBundleV1, decode_error_strict,
    decode_manifest_strict, decode_receipt_strict, decode_review_context_strict,
    decode_review_report_strict, decode_start_claim_strict, decode_webhook_attachment_page_strict,
    encode_bounded_request_with_limit, encode_bounded_utf8_request_with_limit, prefixed_sha256,
    verify_sha256_header,
};
use crate::wire_v2::{
    ERR_IDEMPOTENCY_CONFLICT, ERR_TOOL_PROXY_OUTCOME_UNKNOWN, HEADER_CORRELATION_ID,
    HEADER_IDEMPOTENCY_KEY, HEADER_OVPT_WORKSPACE_ID, HEADER_REQUEST_DIGEST,
    HEADER_REQUEST_DIGEST_MODE, MAX_ARTIFACT_RECEIPT_BYTES, MAX_ARTIFACT_REQUEST_BYTES,
    MAX_CHECKPOINT_REQUEST_BYTES, MAX_EVENT_REQUEST_BYTES, MAX_LLM_RELAY_REQUEST_BYTES,
    MAX_LLM_RELAY_RESPONSE_BYTES, MAX_RESUME_CONTEXT_BYTES, MAX_RESUME_CONTEXT_REQUEST_BYTES,
    MAX_TOOL_PROXY_BYTES, REQUEST_DIGEST_MODE_RAW_BYTES_V1, ToolProxyExecuteRequest,
    ToolProxyExecuteResponse, WorkerArtifactReceipt, WorkerArtifactRequest,
    WorkerCheckpointReceipt, WorkerCheckpointRequest, WorkerEventReceipt, WorkerEventRequest,
    WorkerLlmRelayRequest, WorkerLlmRelayResponse, WorkerResumeContext, WorkerResumeContextRequest,
    decode_artifact_receipt_strict, decode_checkpoint_receipt_strict, decode_event_receipt_strict,
    decode_llm_relay_response_strict, decode_resume_context_strict,
    decode_tool_proxy_response_strict, decode_v2_error_strict, validate_idempotency_key,
    validate_strict_https_endpoint_url,
};
use crate::workspace_scope::DataWorkspaceScope;

const FETCH_PATH: &str = "/internal/v1/worker-missions/fetch";
const WEBHOOK_ATTACHMENT_PAGE_PATH: &str = "/internal/v1/worker-missions/webhook-attachment-page";

/// Résolveur DNS anti-SSRF / anti-IMDS partagé par les clients sortants `unleash-aifm-bootstrap`.
///
/// Filtre toutes les adresses IP interdites (`169.254.0.0/16`, `fe80::/10`, `0.0.0.0`, `::`,
/// multicast, broadcast) tout en autorisant les IP privées LAN/Kubernetes et loopback pour les
/// tests locaux et déploiements AIFM C12 on-prem.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AifmBootstrapDnsResolver;

impl reqwest::dns::Resolve for AifmBootstrapDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let trimmed = host.trim_start_matches('[').trim_end_matches(']');
            let candidates: Vec<SocketAddr> = if let Ok(ip) = trimmed.parse::<IpAddr>() {
                vec![SocketAddr::new(ip, 0)]
            } else {
                tokio::net::lookup_host((trimmed, 0)).await?.collect()
            };
            let allowed: Vec<SocketAddr> = candidates
                .into_iter()
                .filter(|addr| !unleash_protocol::is_forbidden_remote_ip(addr.ip()))
                .collect();
            if allowed.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "AIFM bootstrap endpoint resolved to a forbidden IMDS/link-local/unspecified IP",
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            let addrs: reqwest::dns::Addrs = Box::new(allowed.into_iter());
            Ok(addrs)
        })
    }
}
const ACKNOWLEDGE_PATH: &str = "/internal/v1/worker-missions/acknowledge";
const ACKNOWLEDGEMENT_READ_PATH: &str = "/internal/v1/worker-missions/acknowledgement";
const CLAIM_START_PATH: &str = "/internal/v1/worker-missions/claim-start";
const REVIEW_CONTEXT_PATH: &str = "/internal/v1/worker-missions/review-context";
const REVIEW_REPORT_PATH: &str = "/internal/v1/worker-missions/review-report";
const REVIEW_REPORT_READ_PATH: &str = "/internal/v1/worker-missions/review-report/read";

const LLM_RELAY_PATH: &str = "/internal/v1/worker-missions/llm-relay";
const ARTIFACTS_PATH: &str = "/internal/v1/worker-missions/artifacts";
const EVENTS_PATH: &str = "/internal/v1/worker-missions/events";
const CHECKPOINT_PATH: &str = "/internal/v1/worker-missions/checkpoint";
const RESUME_CONTEXT_PATH: &str = "/internal/v1/worker-missions/resume-context";
const TOOL_PROXY_EXECUTE_PATH: &str = "/internal/v1/worker-missions/tool-proxy/execute";
const SHARD_CONTEXT_PATH: &str = "/internal/v1/worker-missions/shard-context";
const ITEM_COMMIT_PATH: &str = "/internal/v1/worker-missions/item-commit";
const WORKER_BATCH_REPORT_PATH: &str = "/internal/v1/worker-missions/batch-report";
const WORKER_SHARDS_PREFIX: &str = "/internal/v1/worker-missions/shards";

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

struct V2HttpReply {
    status: StatusCode,
    correlation_id: String,
    body: Vec<u8>,
}

/// Client HTTPS `mTLS` épinglé sur la CA serveur d'installation, sans proxy ni redirections.
#[derive(Clone)]
pub struct AifmHttpClient {
    http: Client,
    base_origin: String,
    bearer_token_path: Option<PathBuf>,
    fallback_bearer_token: Option<Zeroizing<String>>,
    allow_external: bool,
    data_workspace_scope: Option<DataWorkspaceScope>,
}

impl std::fmt::Debug for AifmHttpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AifmHttpClient")
            .field("base_origin", &redact_url_for_audit(&self.base_origin))
            .field("allow_external", &self.allow_external)
            .field("data_workspace_scope", &self.data_workspace_scope)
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
            .min_tls_version(reqwest::tls::Version::TLS_1_2)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .dns_resolver(Arc::new(AifmBootstrapDnsResolver))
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
            data_workspace_scope: trust.data_workspace_scope.clone(),
        })
    }

    /// Force explicitement le drapeau de souveraineté `allow_external` pour ce client.
    #[must_use]
    pub const fn with_allow_external(mut self, allow_external: bool) -> Self {
        self.allow_external = allow_external;
        self
    }

    /// Verrouille le périmètre Workspace métier/données pour tous les appels C12 / C14 / RAG.
    #[must_use]
    pub fn with_data_workspace_scope(mut self, scope: Option<DataWorkspaceScope>) -> Self {
        self.data_workspace_scope = scope;
        self
    }

    /// Retourne le périmètre Workspace métier/données verrouillé, le cas échéant.
    #[must_use]
    pub const fn data_workspace_scope(&self) -> Option<&DataWorkspaceScope> {
        self.data_workspace_scope.as_ref()
    }

    /// Défense en profondeur pré-réseau pour les outils documentaires / RAG AIFM :
    /// rejette localement tout accès vers un autre workspace que celui verrouillé
    /// (hors lecture seule sur `public` lorsque `allow_public_workspace_read == true`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError::ConfigValidation`] si la cible sort du périmètre verrouillé.
    pub fn enforce_scoped_document_access(
        &self,
        requested_workspace_id: Option<Uuid>,
        requested_slug: Option<&str>,
        is_write: bool,
    ) -> Result<Option<Uuid>, BootstrapError> {
        let Some(ref scope) = self.data_workspace_scope else {
            return Ok(requested_workspace_id);
        };
        let resolved =
            scope.enforce_target_workspace(requested_workspace_id, requested_slug, is_write)?;
        Ok(Some(resolved))
    }

    /// Indique si les appels relais LLM externes (`aifm_c14_relay`) sont autorisés.
    #[must_use]
    pub const fn allow_external(&self) -> bool {
        self.allow_external
    }

    /// Retourne l'origine HTTPS normalisée du serveur AIFM C12 cible.
    #[must_use]
    pub fn base_origin(&self) -> &str {
        &self.base_origin
    }

    // -------------------------------------------------------------------------
    // Routes historiques AIFM-023 (v1 + /fetch v1/v2)
    // -------------------------------------------------------------------------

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

    /// Exécute `POST /internal/v1/worker-missions/webhook-attachment-page` pour télécharger une
    /// page rasterisée CDR propre (PNG) et vérifie sa signature PNG ainsi que son empreinte SHA-256
    /// contre le bundle `aifm.workflow-execution.v1`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas d'échec transport, rejet HTTP (`403`/`404`/`503`),
    /// dépassement de taille ou divergence de digest SHA-256 / PNG.
    pub async fn fetch_webhook_attachment_page(
        &self,
        req: &WorkerWebhookAttachmentPageRequest,
        bundle: &WorkflowExecutionBundleV1,
    ) -> Result<(WorkerWebhookAttachmentPageResponse, Vec<u8>), BootstrapError> {
        bundle
            .validate()
            .map_err(|reason| BootstrapError::IntegrityViolation { reason })?;
        match self
            .post_v1_json(
                "webhook-attachment-page",
                WEBHOOK_ATTACHMENT_PAGE_PATH,
                req,
                MAX_REQUEST_BYTES,
                HEADER_RECEIPT_SHA256,
                MAX_ATTACHMENT_PAGE_BYTES,
            )
            .await?
        {
            EndpointOutcome::Ok(bytes) => {
                let resp = decode_webhook_attachment_page_strict(&bytes)?;
                if resp.attachment_id != req.attachment_id || resp.page_number != req.page_number {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "réponse /webhook-attachment-page divergente de (attachment_id, page_number)",
                        ),
                    });
                }
                let png_bytes = resp.decode_and_verify_png(bundle)?;
                Ok((resp, png_bytes))
            }
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(BootstrapError::AifmUnavailable {
                attempts: 1,
                last_status: Some(status),
                code: Some(code),
                reason: String::from("réponse 503 reçue sur /webhook-attachment-page"),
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

    // -------------------------------------------------------------------------
    // 9 routes canoniques worker-missions.v2 (OpenAPI 3.1)
    // -------------------------------------------------------------------------

    /// Route v2 — Exécute `POST /internal/v1/worker-missions/llm-relay` (relais LLM Zero-Secret `C14`).
    ///
    /// Refuse immédiatement **avant tout appel réseau** si `allow_external == false` (`LocalPro`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError::ConfigValidation`] si `allow_external == false`, ou
    /// [`BootstrapError`] en cas d'erreur de transport, rejet ou divergence d'identifiants.
    pub async fn relay_llm(
        &self,
        idempotency_key: &str,
        req: &WorkerLlmRelayRequest,
    ) -> Result<WorkerLlmRelayResponse, BootstrapError> {
        match self.relay_llm_attempt(idempotency_key, req).await? {
            EndpointOutcome::Ok(resp) => Ok(resp),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/llm-relay", status, code)),
        }
    }

    /// Route v2 — Exécute `POST /internal/v1/worker-missions/artifacts` (`<= 4 MiB` inline, accepte `201`
    /// création et `200` rejeu idempotent).
    ///
    /// Retourne `(receipt, replayed)` où `replayed == true` sur HTTP `200`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas de dépassement de taille, défaut SHA-256, conflit `409`
    /// ou indisponibilité `503`.
    pub async fn deposit_artifact(
        &self,
        idempotency_key: &str,
        req: &WorkerArtifactRequest,
    ) -> Result<(WorkerArtifactReceipt, bool), BootstrapError> {
        match self.deposit_artifact_attempt(idempotency_key, req).await? {
            EndpointOutcome::Ok(pair) => Ok(pair),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/artifacts", status, code)),
        }
    }

    /// Dépose un artefact sur `POST /internal/v1/worker-missions/artifacts` et effectue un rejeu
    /// idempotent sur la **même route** (même `Idempotency-Key` et même `X-Request-Digest`,
    /// zéro appel vers `/artifacts/read`) en cas de perte de réponse TCP ou de `503` réessayable.
    ///
    /// Retourne `(receipt, recovered_via_replay)`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas de conflit durable `idempotency_conflict`, de défaut
    /// d'intégrité ou d'échec persistant après rejeu idempotent.
    pub async fn deposit_artifact_with_recovery(
        &self,
        idempotency_key: &str,
        req: &WorkerArtifactRequest,
    ) -> Result<(WorkerArtifactReceipt, bool), BootstrapError> {
        validate_idempotency_key(idempotency_key)?;
        let _decoded = req.validate_and_decode_bytes()?;
        let correlation_id = Uuid::new_v4();
        match self
            .deposit_artifact_attempt_with_correlation(idempotency_key, correlation_id, req)
            .await
        {
            Ok(EndpointOutcome::Ok((receipt, replayed))) => return Ok((receipt, replayed)),
            Err(BootstrapError::AifmConflict {
                status,
                code,
                reason,
            }) if code == ERR_IDEMPOTENCY_CONFLICT => {
                return Err(BootstrapError::AifmConflict {
                    status,
                    code,
                    reason,
                });
            }
            Err(
                err @ (BootstrapError::ConfigValidation { .. }
                | BootstrapError::IntegrityViolation { .. }
                | BootstrapError::AifmRejected {
                    retryable: false, ..
                }),
            ) => return Err(err),
            Ok(EndpointOutcome::Unavailable { .. }) | Err(_) => {}
        }

        // Reprise après perte de réponse : rejeu idempotent strict de POST /artifacts avec
        // la même Idempotency-Key, le même X-Correlation-Id et le même X-Request-Digest
        // (200 replay ou 201 création).
        match self
            .deposit_artifact_attempt_with_correlation(idempotency_key, correlation_id, req)
            .await?
        {
            EndpointOutcome::Ok(pair) => Ok(pair),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/artifacts", status, code)),
        }
    }

    /// Route v2 — Publie un jalon d'exécution expurgé sur `POST /internal/v1/worker-missions/events`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] si la requête viole le schéma fermé ou est rejetée par AIFM.
    pub async fn publish_event(
        &self,
        idempotency_key: &str,
        req: &WorkerEventRequest,
    ) -> Result<WorkerEventReceipt, BootstrapError> {
        match self.publish_event_attempt(idempotency_key, req).await? {
            EndpointOutcome::Ok(receipt) => Ok(receipt),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/events", status, code)),
        }
    }

    /// Route v2 — Persiste un checkpoint (`WAITING_HUMAN_APPROVAL` ou `PAUSED_RETRYABLE`) avant libération Pod 1.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas de digest invalide, rejet HTTP, `503` ou reçu divergent.
    pub async fn save_checkpoint(
        &self,
        idempotency_key: &str,
        req: &WorkerCheckpointRequest,
    ) -> Result<WorkerCheckpointReceipt, BootstrapError> {
        match self.save_checkpoint_attempt(idempotency_key, req).await? {
            EndpointOutcome::Ok(receipt) => Ok(receipt),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/checkpoint", status, code)),
        }
    }

    /// Route v2 — Récupère et vérifie le checkpoint et `ApprovalResolutionV1_1` sur Pod 2.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas d'échec transport, rejet `403 APPROVAL_DENIED_OR_REVOKED`,
    /// `409 POD1_NOT_TERMINATED`, `503` ou défaut d'intégrité.
    pub async fn fetch_resume_context(
        &self,
        idempotency_key: &str,
        req: &WorkerResumeContextRequest,
    ) -> Result<WorkerResumeContext, BootstrapError> {
        match self
            .fetch_resume_context_attempt(idempotency_key, req)
            .await?
        {
            EndpointOutcome::Ok(ctx) => Ok(ctx),
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/resume-context", status, code)),
        }
    }

    /// Route v2 — Émet **au plus une fois** (zéro retry automatique) la requête d'exécution approuvée vers
    /// la route canonique `POST /internal/v1/worker-missions/tool-proxy/execute` sur l'origine mTLS C12.
    ///
    /// Toute coupure réseau, expiration, `503` ou `409 TOOL_PROXY_OUTCOME_UNKNOWN` bascule en
    /// [`BootstrapError::UncertainStartState`] sans jamais réémettre silencieusement.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas de payload sensible, transport incertain, rejet HTTP,
    /// conflit nonce ou divergence du reçu d'exécution.
    pub async fn execute_tool_proxy_once(
        &self,
        idempotency_key: &str,
        req: &ToolProxyExecuteRequest,
    ) -> Result<ToolProxyExecuteResponse, BootstrapError> {
        let url = format!("{}{}", self.base_origin, TOOL_PROXY_EXECUTE_PATH);
        self.execute_tool_proxy_once_at(&url, idempotency_key, req)
            .await
    }

    /// Variante de [`Self::execute_tool_proxy_once`] autorisant une surcharge explicite d'URL HTTPS
    /// (utilisée uniquement si `--tool-proxy-endpoint` ou `tool_proxy_url` est configuré).
    ///
    /// # Errors
    /// Identiques à [`Self::execute_tool_proxy_once`], plus rejet d'URL non HTTPS.
    pub async fn execute_tool_proxy_once_at(
        &self,
        tool_proxy_url: &str,
        idempotency_key: &str,
        req: &ToolProxyExecuteRequest,
    ) -> Result<ToolProxyExecuteResponse, BootstrapError> {
        validate_idempotency_key(idempotency_key)?;
        let normalized_url = validate_strict_https_endpoint_url(tool_proxy_url, "tool_proxy_url")?;
        req.validate()?;
        let audit_origin = reqwest::Url::parse(&normalized_url).map_or_else(
            |_| normalized_url.clone(),
            |u| match (u.host_str(), u.port()) {
                (Some(h), Some(p)) => format!("https://{h}:{p}"),
                (Some(h), None) => format!("https://{h}"),
                _ => normalized_url.clone(),
            },
        );
        match self
            .post_v2_json_to_url(
                "tool-proxy/execute",
                (&normalized_url, &audit_origin),
                idempotency_key,
                Uuid::new_v4(),
                req,
                MAX_TOOL_PROXY_BYTES,
                MAX_TOOL_PROXY_BYTES,
                false,
            )
            .await
        {
            Ok(EndpointOutcome::Ok(reply)) => {
                let resp = decode_tool_proxy_response_strict(&reply.body)?;
                // En cas de rejeu idempotent (`replayed == true`), AIFM C12 restitue le corps JSON
                // original mis en cache (avec le `correlation_id` initial) tout en renvoyant le
                // `X-Correlation-Id` de la requête courante dans l'en-tête HTTP (déjà vérifié).
                if (!resp.replayed && resp.correlation_id != reply.correlation_id)
                    || resp.mission_id != req.mission_id
                    || resp.attempt_id != req.attempt_id
                    || resp.action_id != req.action_id
                    || resp.connector_id != req.connector_id
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "réponse /tool-proxy/execute divergente des identifiants/corrélation émis",
                        ),
                    });
                }
                Ok(resp)
            }
            Ok(EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            }) => Err(BootstrapError::UncertainStartState {
                stage: String::from("dispatching"),
                reason: format!(
                    "réponse HTTP {status} ({code}) après émission unique vers Tool Proxy C15 ; aucun retry automatique"
                ),
            }),
            Err(BootstrapError::AifmConflict { ref code, .. })
                if code == ERR_TOOL_PROXY_OUTCOME_UNKNOWN =>
            {
                Err(BootstrapError::UncertainStartState {
                    stage: String::from("unknown"),
                    reason: String::from(
                        "Tool Proxy C15 signale TOOL_PROXY_OUTCOME_UNKNOWN (INV-035) ; réconciliation requise",
                    ),
                })
            }
            Err(err) => Err(err),
        }
    }

    /// Route v2 — Récupère un shard `per_event` ou `micro_batch` et `resume_after_index` via
    /// `POST /internal/v1/worker-missions/shard-context` (`ADR 0012` / `AIFM-033`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas d'échec transport, rejet HTTP, `409 STALE_ATTEMPT_FENCED`
    /// ou défaut d'intégrité du shard.
    pub async fn fetch_shard_context(
        &self,
        idempotency_key: &str,
        req: &WorkerShardContextRequest,
    ) -> Result<WorkerShardContextResponse, BootstrapError> {
        validate_idempotency_key(idempotency_key)?;
        req.validate()?;
        match self
            .post_v2_json(
                "shard-context",
                SHARD_CONTEXT_PATH,
                idempotency_key,
                Uuid::new_v4(),
                req,
                MAX_SHARD_CONTEXT_REQUEST_BYTES,
                MAX_SHARD_RESPONSE_BYTES,
                false,
            )
            .await?
        {
            EndpointOutcome::Ok(reply) => {
                let resp = decode_shard_context_strict(&reply.body)?;
                if resp.correlation_id != reply.correlation_id
                    || resp.shard.shard_id != req.shard_id
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "réponse /shard-context divergente de (correlation_id, shard_id)",
                        ),
                    });
                }
                Ok(resp)
            }
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/shard-context", status, code)),
        }
    }

    /// Route v2 — Persiste immédiatement l'issue d'un item pré-crash via
    /// `POST /internal/v1/worker-missions/item-commit` (`ADR 0012` / `AIFM-033`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas de conflit `409 STALE_ATTEMPT_FENCED`, rejet HTTP,
    /// `503` ou divergence du reçu monotone `last_committed_index`.
    pub async fn commit_shard_item(
        &self,
        idempotency_key: &str,
        req: &WorkerItemCommitRequest,
    ) -> Result<WorkerItemCommitReceipt, BootstrapError> {
        validate_idempotency_key(idempotency_key)?;
        req.validate()?;
        match self
            .post_v2_json(
                "item-commit",
                ITEM_COMMIT_PATH,
                idempotency_key,
                Uuid::new_v4(),
                req,
                MAX_ITEM_COMMIT_REQUEST_BYTES,
                MAX_RECEIPT_BYTES,
                false,
            )
            .await?
        {
            EndpointOutcome::Ok(reply) => {
                let receipt = decode_item_commit_receipt_strict(&reply.body)?;
                if receipt.correlation_id != reply.correlation_id
                    || receipt.shard_id != req.shard_id
                    || receipt.item_index != req.item.item_index
                    || receipt.last_committed_index < req.item.item_index
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "reçu /item-commit divergent de (correlation_id, shard_id, item_index) ou non monotone",
                        ),
                    });
                }
                Ok(receipt)
            }
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/item-commit", status, code)),
        }
    }

    /// Route v2 — Soumet le rapport final canonique ASCII d'un shard `per_event` ou `micro_batch` via
    /// `POST /internal/v1/worker-missions/batch-report` (`ADR 0012` / `AIFM-033`) avec les 3 en-têtes
    /// v2 obligatoires (`X-Correlation-Id`, `Idempotency-Key`, `X-Request-Digest`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas d'échec transport, conflit `409 STALE_ATTEMPT_FENCED` /
    /// `409 REPORT_DIGEST_CONFLICT`, rejet HTTP ou défaut d'intégrité.
    pub async fn submit_batch_report(
        &self,
        idempotency_key: &str,
        req: &WorkerBatchReportRequest,
    ) -> Result<WorkerBatchReportReceipt, BootstrapError> {
        validate_idempotency_key(idempotency_key)?;
        req.validate()?;
        match self
            .post_v2_json(
                "batch-report",
                WORKER_BATCH_REPORT_PATH,
                idempotency_key,
                Uuid::new_v4(),
                req,
                MAX_BATCH_REPORT_REQUEST_BYTES,
                MAX_RECEIPT_BYTES,
                false,
            )
            .await?
        {
            EndpointOutcome::Ok(reply) => {
                let receipt = decode_batch_report_receipt_strict(&reply.body)?;
                if receipt.shard_id != req.report.shard_id
                    || receipt.report_sha256 != req.report_sha256
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "reçu /batch-report divergent de (shard_id, report_sha256)",
                        ),
                    });
                }
                Ok(receipt)
            }
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/batch-report", status, code)),
        }
    }

    /// Route v2 (`ASTRA-030`) — Soumet exactement les octets canoniques persistés d'un `/batch-report`
    /// avec sa clé d'idempotence d'origine (zéro re-sérialisation, zéro recalcul d'horodatage).
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] si la taille dépasse 2 Mio, si la clé est invalide, si le
    /// transport échoue ou si le reçu diverge de `(expected_shard_id, expected_report_sha256)`.
    pub async fn submit_batch_report_raw_bytes(
        &self,
        idempotency_key: &str,
        expected_shard_id: &str,
        expected_report_sha256: &str,
        canonical_request_bytes: Vec<u8>,
    ) -> Result<WorkerBatchReportReceipt, BootstrapError> {
        validate_idempotency_key(idempotency_key)?;
        if canonical_request_bytes.len() > MAX_BATCH_REPORT_REQUEST_BYTES {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "corps /batch-report dépasse {MAX_BATCH_REPORT_REQUEST_BYTES} octets ({})",
                    canonical_request_bytes.len()
                ),
            });
        }
        let url = format!("{}{}", self.base_origin, WORKER_BATCH_REPORT_PATH);
        match self
            .post_v2_raw_bytes_to_url_with_workspace(
                "batch-report",
                (&url, &self.base_origin),
                idempotency_key,
                Uuid::new_v4(),
                canonical_request_bytes,
                MAX_BATCH_REPORT_REQUEST_BYTES,
                MAX_RECEIPT_BYTES,
                false,
                None,
            )
            .await?
        {
            EndpointOutcome::Ok(reply) => {
                let receipt = decode_batch_report_receipt_strict(&reply.body)?;
                if receipt.shard_id != expected_shard_id
                    || receipt.report_sha256 != expected_report_sha256
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "reçu /batch-report divergent de (shard_id, report_sha256)",
                        ),
                    });
                }
                Ok(receipt)
            }
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error("/batch-report", status, code)),
        }
    }

    /// Route v2 lecture seule (`ASTRA-030`) — Consulte le reçu terminal durable d'une tentative
    /// de shard via `GET /internal/v1/worker-missions/shards/{shard_id}/attempts/{attempt_id}/receipt?mission_id={mission_id}`
    /// sans déclencher aucune collecte, clôture ni publication côté `C12`.
    ///
    /// Vérifie que la réponse porte exactement le quadruplet d'origine `(tenant_id, mission_id,
    /// shard_id, attempt_id)` afin de ne jamais substituer `current_attempt_id` à la tentative
    /// initiale.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] si le transport échoue, si `C12` est indisponible ou si la
    /// réponse viole le contrat strict ou diverge des coordonnées d'origine.
    pub async fn read_batch_report_receipt(
        &self,
        tenant_id: Uuid,
        mission_id: Uuid,
        shard_id: Uuid,
        attempt_id: Uuid,
    ) -> Result<WorkerAttemptReceiptStatusResponse, BootstrapError> {
        let tenant_str = tenant_id.hyphenated().to_string();
        let mission_str = mission_id.hyphenated().to_string();
        let shard_str = shard_id.hyphenated().to_string();
        let attempt_str = attempt_id.hyphenated().to_string();
        let path = format!(
            "{WORKER_SHARDS_PREFIX}/{shard_str}/attempts/{attempt_str}/receipt?mission_id={mission_str}"
        );
        match self
            .get_v2_json(
                "attempt-receipt-read",
                &path,
                &mission_str,
                &attempt_str,
                Uuid::new_v4(),
                MAX_BATCH_REPORT_READ_RESPONSE_BYTES,
            )
            .await?
        {
            EndpointOutcome::Ok(reply) => {
                let resp = decode_attempt_receipt_status_response_strict(&reply.body)?;
                if resp.correlation_id != reply.correlation_id
                    || resp.tenant_id != tenant_str
                    || resp.mission_id != mission_str
                    || resp.shard_id != shard_str
                    || resp.attempt_id != attempt_str
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "réponse attempt-receipt-status divergente des coordonnées d'origine (tenant_id, mission_id, shard_id, attempt_id)",
                        ),
                    });
                }
                Ok(resp)
            }
            EndpointOutcome::Unavailable {
                status,
                code,
                retry_after_secs: _,
            } => Err(endpoint_unavailable_error(
                "/shards/{shard_id}/attempts/{attempt_id}/receipt",
                status,
                code,
            )),
        }
    }

    // -------------------------------------------------------------------------
    // Tentatives internes (utilisées par les boucles de retry 503 de runner.rs)
    // -------------------------------------------------------------------------

    pub(crate) async fn relay_llm_attempt(
        &self,
        idempotency_key: &str,
        req: &WorkerLlmRelayRequest,
    ) -> Result<EndpointOutcome<WorkerLlmRelayResponse>, BootstrapError> {
        if !self.allow_external || !req.allow_external {
            return Err(BootstrapError::ConfigValidation {
                reason: String::from(
                    "relais LLM externe /llm-relay refusé (allow_external=false, profil Hector Local Pro)",
                ),
            });
        }
        validate_idempotency_key(idempotency_key)?;
        req.validate()
            .map_err(|err| BootstrapError::IntegrityViolation {
                reason: err.to_string(),
            })?;

        // Défense en profondeur pré-réseau (Mandat 55, ovpt.workspaces.v1) :
        // verrouiller le workspace_id avant tout appel C14 / RAG et bloquer tout override.
        let mut scoped_req = req.clone();
        let header_workspace_override = if let Some(ref scope) = self.data_workspace_scope {
            let requested_ws =
                match scoped_req.workspace_id.as_deref() {
                    Some(raw) => Some(Uuid::parse_str(raw).map_err(|_| {
                        BootstrapError::ConfigValidation {
                            reason: String::from(
                                "workspace_id invalide dans la requête relais LLM C14",
                            ),
                        }
                    })?),
                    None => None,
                };
            let resolved_ws = scope.enforce_target_workspace(requested_ws, None, false)?;
            scoped_req.workspace_id = Some(resolved_ws.hyphenated().to_string());
            Some(resolved_ws)
        } else {
            scoped_req
                .workspace_id
                .as_deref()
                .and_then(|raw| Uuid::parse_str(raw).ok())
        };

        let url = format!("{}{}", self.base_origin, LLM_RELAY_PATH);
        match self
            .post_v2_json_to_url_with_workspace(
                "llm-relay",
                (&url, &self.base_origin),
                idempotency_key,
                Uuid::new_v4(),
                &scoped_req,
                MAX_LLM_RELAY_REQUEST_BYTES,
                MAX_LLM_RELAY_RESPONSE_BYTES,
                false,
                header_workspace_override,
            )
            .await?
        {
            EndpointOutcome::Ok(reply) => {
                let resp = decode_llm_relay_response_strict(&reply.body)?;
                resp.validate_against_request(&scoped_req, &reply.correlation_id)
                    .map_err(|err| BootstrapError::IntegrityViolation {
                        reason: err.to_string(),
                    })?;
                Ok(EndpointOutcome::Ok(resp))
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

    pub(crate) async fn deposit_artifact_attempt(
        &self,
        idempotency_key: &str,
        req: &WorkerArtifactRequest,
    ) -> Result<EndpointOutcome<(WorkerArtifactReceipt, bool)>, BootstrapError> {
        self.deposit_artifact_attempt_with_correlation(idempotency_key, Uuid::new_v4(), req)
            .await
    }

    pub(crate) async fn deposit_artifact_attempt_with_correlation(
        &self,
        idempotency_key: &str,
        correlation_id: Uuid,
        req: &WorkerArtifactRequest,
    ) -> Result<EndpointOutcome<(WorkerArtifactReceipt, bool)>, BootstrapError> {
        validate_idempotency_key(idempotency_key)?;
        let decoded = req.validate_and_decode_bytes()?;
        let expected_len = u64::try_from(decoded.len()).unwrap_or(u64::MAX);
        match self
            .post_v2_json(
                "artifacts",
                ARTIFACTS_PATH,
                idempotency_key,
                correlation_id,
                req,
                MAX_ARTIFACT_REQUEST_BYTES,
                MAX_ARTIFACT_RECEIPT_BYTES,
                true,
            )
            .await?
        {
            EndpointOutcome::Ok(reply) => {
                let receipt = decode_artifact_receipt_strict(&reply.body)?;
                let replayed = reply.status == StatusCode::OK;
                // Sur création (201 Created), le corps JSON porte exactement le correlation_id émis.
                // Sur rejeu idempotent (200 OK), AIFM C12 retourne le corps JSON original mis en cache
                // (correlation_id initial valide) tandis que l'en-tête HTTP X-Correlation-Id porte
                // celui de la requête courante (déjà vérifié par verify_v2_response_headers).
                if (!replayed && receipt.correlation_id != reply.correlation_id)
                    || receipt.sha256 != req.sha256
                    || receipt.byte_length != expected_len
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "reçu /artifacts divergent de (correlation_id, sha256, byte_length)",
                        ),
                    });
                }
                Ok(EndpointOutcome::Ok((receipt, replayed)))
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

    pub(crate) async fn publish_event_attempt(
        &self,
        idempotency_key: &str,
        req: &WorkerEventRequest,
    ) -> Result<EndpointOutcome<WorkerEventReceipt>, BootstrapError> {
        validate_idempotency_key(idempotency_key)?;
        req.validate()?;
        match self
            .post_v2_json(
                "events",
                EVENTS_PATH,
                idempotency_key,
                Uuid::new_v4(),
                req,
                MAX_EVENT_REQUEST_BYTES,
                MAX_EVENT_REQUEST_BYTES,
                false,
            )
            .await?
        {
            EndpointOutcome::Ok(reply) => {
                let receipt = decode_event_receipt_strict(&reply.body)?;
                // Sur rejeu idempotent cross-processus (`_lookup_idempotency`), AIFM C12 retourne le
                // corps JSON original mis en cache (avec le `correlation_id` initial non-nil, vérifié
                // par `decode_event_receipt_strict`) tout en renvoyant le `X-Correlation-Id` courant
                // dans l'en-tête HTTP (déjà strictement vérifié par `verify_v2_response_headers`).
                if receipt.sequence != req.sequence {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from("reçu /events divergent de sequence"),
                    });
                }
                Ok(EndpointOutcome::Ok(receipt))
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

    pub(crate) async fn save_checkpoint_attempt(
        &self,
        idempotency_key: &str,
        req: &WorkerCheckpointRequest,
    ) -> Result<EndpointOutcome<WorkerCheckpointReceipt>, BootstrapError> {
        self.save_checkpoint_attempt_with_correlation(idempotency_key, Uuid::new_v4(), req)
            .await
    }

    pub(crate) async fn save_checkpoint_attempt_with_correlation(
        &self,
        idempotency_key: &str,
        correlation_id: Uuid,
        req: &WorkerCheckpointRequest,
    ) -> Result<EndpointOutcome<WorkerCheckpointReceipt>, BootstrapError> {
        validate_idempotency_key(idempotency_key)?;
        req.validate()?;
        match self
            .post_v2_json(
                "checkpoint",
                CHECKPOINT_PATH,
                idempotency_key,
                correlation_id,
                req,
                MAX_CHECKPOINT_REQUEST_BYTES,
                MAX_ARTIFACT_RECEIPT_BYTES,
                false,
            )
            .await?
        {
            EndpointOutcome::Ok(reply) => {
                let receipt = decode_checkpoint_receipt_strict(&reply.body)?;
                // Sur rejeu idempotent cross-processus (`_lookup_idempotency`), AIFM C12 retourne le
                // corps JSON original mis en cache (avec le `correlation_id` initial non-nil, vérifié
                // par `decode_checkpoint_receipt_strict`) tout en renvoyant le `X-Correlation-Id`
                // courant dans l'en-tête HTTP (déjà vérifié par `verify_v2_response_headers`).
                if receipt.mission_id != req.mission_id
                    || receipt.attempt_id != req.attempt_id
                    || receipt.checkpoint_digest != req.checkpoint_digest
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "reçu /checkpoint divergent de (mission_id, attempt_id, checkpoint_digest)",
                        ),
                    });
                }
                Ok(EndpointOutcome::Ok(receipt))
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

    pub(crate) async fn fetch_resume_context_attempt(
        &self,
        idempotency_key: &str,
        req: &WorkerResumeContextRequest,
    ) -> Result<EndpointOutcome<WorkerResumeContext>, BootstrapError> {
        self.fetch_resume_context_attempt_with_correlation(idempotency_key, Uuid::new_v4(), req)
            .await
    }

    pub(crate) async fn fetch_resume_context_attempt_with_correlation(
        &self,
        idempotency_key: &str,
        correlation_id: Uuid,
        req: &WorkerResumeContextRequest,
    ) -> Result<EndpointOutcome<WorkerResumeContext>, BootstrapError> {
        validate_idempotency_key(idempotency_key)?;
        req.validate()?;
        match self
            .post_v2_json(
                "resume-context",
                RESUME_CONTEXT_PATH,
                idempotency_key,
                correlation_id,
                req,
                MAX_RESUME_CONTEXT_REQUEST_BYTES,
                MAX_RESUME_CONTEXT_BYTES,
                false,
            )
            .await?
        {
            EndpointOutcome::Ok(reply) => {
                let ctx = decode_resume_context_strict(&reply.body)?;
                // Sur rejeu idempotent cross-processus (`_lookup_idempotency`), AIFM C12 retourne le
                // corps JSON original mis en cache (avec le `correlation_id` initial non-nil, vérifié
                // par `decode_resume_context_strict`) tout en renvoyant le `X-Correlation-Id` courant
                // dans l'en-tête HTTP (déjà vérifié par `verify_v2_response_headers`).
                if ctx.mission_id != req.mission_id
                    || ctx.attempt_id != req.attempt_id
                    || ctx.checkpoint_digest != req.checkpoint_digest
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "réponse /resume-context divergente de (mission_id, attempt_id, checkpoint_digest)",
                        ),
                    });
                }
                Ok(EndpointOutcome::Ok(ctx))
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

    pub(crate) async fn fetch_manifest_attempt(
        &self,
        req: &WorkerMissionRequest,
    ) -> Result<EndpointOutcome<WorkerMissionManifest>, BootstrapError> {
        match self
            .post_v1_json(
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
            .post_v1_json(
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
            .post_v1_json(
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
            .post_v1_json(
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
            .post_v1_json(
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
            .post_v1_json(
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
            .post_v1_json(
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

    // -------------------------------------------------------------------------
    // Transport HTTP mTLS bas niveau (v1 historique vs v2 OpenAPI 3.1)
    // -------------------------------------------------------------------------

    async fn load_dynamic_bearer_token(&self) -> Result<Option<Zeroizing<String>>, BootstrapError> {
        // Relire dynamiquement le jeton porteur projeté à chaque requête POST (`ADR-24`).
        if let Some(ref token_path) = self.bearer_token_path {
            let path_owned = token_path.clone();
            let token = tokio::task::spawn_blocking(move || read_bearer_token_file(&path_owned))
                .await
                .map_err(|err| BootstrapError::ConfigValidation {
                    reason: format!("lecture du jeton porteur interrompue : {err}"),
                })??;
            Ok(Some(token))
        } else {
            Ok(self.fallback_bearer_token.clone())
        }
    }

    async fn post_v1_json<T: serde::Serialize>(
        &self,
        operation: &'static str,
        path: &str,
        payload: &T,
        max_request_bytes: usize,
        sha_header_name: &str,
        max_success_bytes: usize,
    ) -> Result<EndpointOutcome<Vec<u8>>, BootstrapError> {
        let url = format!("{}{}", self.base_origin, path);
        let body_bytes = encode_bounded_request_with_limit(payload, max_request_bytes)?;
        let content_len = body_bytes.len();
        let dynamic_token = self.load_dynamic_bearer_token().await?;

        let mut builder = self
            .http
            .post(&url)
            .header(CONTENT_TYPE, "application/json")
            .header(CONTENT_LENGTH, content_len);
        if let Some(ref scope) = self.data_workspace_scope {
            builder = builder.header(HEADER_OVPT_WORKSPACE_ID, scope.workspace_id_str());
        }
        if let Some(trace_ctx) = unleash_platform::logging::current_trace_context() {
            builder = builder
                .header("x-request-id", trace_ctx.request_id.as_str())
                .header("traceparent", trace_ctx.traceparent());
        }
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
                    reason: sanitize_reqwest_error(&err, &self.base_origin),
                })?;

        let status = response.status();
        let headers = response.headers().clone();

        if status == StatusCode::OK {
            let raw = read_bounded_response(
                &mut response,
                max_success_bytes,
                operation,
                false,
                &self.base_origin,
            )
            .await?;
            let header_strs = collect_header_values(&headers, sha_header_name)?;
            verify_sha256_header(sha_header_name, &header_strs, &raw)?;
            return Ok(EndpointOutcome::Ok(raw));
        }

        let err_bytes = read_bounded_response(
            &mut response,
            MAX_REQUEST_BYTES,
            operation,
            true,
            &self.base_origin,
        )
        .await?;
        classify_v1_error_response(operation, status, &headers, &err_bytes)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Enveloppe interne unifiée des 9 routes worker-missions.v2"
    )]
    async fn post_v2_json<T: serde::Serialize>(
        &self,
        operation: &'static str,
        path: &str,
        idempotency_key: &str,
        correlation_id: Uuid,
        payload: &T,
        max_request_bytes: usize,
        max_success_bytes: usize,
        accept_created_201: bool,
    ) -> Result<EndpointOutcome<V2HttpReply>, BootstrapError> {
        let url = format!("{}{}", self.base_origin, path);
        self.post_v2_json_to_url(
            operation,
            (&url, &self.base_origin),
            idempotency_key,
            correlation_id,
            payload,
            max_request_bytes,
            max_success_bytes,
            accept_created_201,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Envoi HTTP v2 avec en-têtes X-Correlation-Id, Idempotency-Key et X-Request-Digest"
    )]
    async fn post_v2_json_to_url<T: serde::Serialize>(
        &self,
        operation: &'static str,
        target: (&str, &str),
        idempotency_key: &str,
        correlation_id: Uuid,
        payload: &T,
        max_request_bytes: usize,
        max_success_bytes: usize,
        accept_created_201: bool,
    ) -> Result<EndpointOutcome<V2HttpReply>, BootstrapError> {
        self.post_v2_json_to_url_with_workspace(
            operation,
            target,
            idempotency_key,
            correlation_id,
            payload,
            max_request_bytes,
            max_success_bytes,
            accept_created_201,
            None,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Envoi HTTP v2 avec en-têtes X-Correlation-Id, Idempotency-Key, X-Request-Digest et X-OVPT-Workspace-Id"
    )]
    async fn post_v2_json_to_url_with_workspace<T: serde::Serialize>(
        &self,
        operation: &'static str,
        target: (&str, &str),
        idempotency_key: &str,
        correlation_id: Uuid,
        payload: &T,
        max_request_bytes: usize,
        max_success_bytes: usize,
        accept_created_201: bool,
        workspace_override: Option<Uuid>,
    ) -> Result<EndpointOutcome<V2HttpReply>, BootstrapError> {
        let body_bytes = encode_bounded_utf8_request_with_limit(payload, max_request_bytes)?;
        self.post_v2_raw_bytes_to_url_with_workspace(
            operation,
            target,
            idempotency_key,
            correlation_id,
            body_bytes,
            max_request_bytes,
            max_success_bytes,
            accept_created_201,
            workspace_override,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Envoi HTTP v2 brut préservant au bit près le corps canonique persisté (ASTRA-030)"
    )]
    async fn post_v2_raw_bytes_to_url_with_workspace(
        &self,
        operation: &'static str,
        target: (&str, &str),
        idempotency_key: &str,
        correlation_id: Uuid,
        body_bytes: Vec<u8>,
        max_request_bytes: usize,
        max_success_bytes: usize,
        accept_created_201: bool,
        workspace_override: Option<Uuid>,
    ) -> Result<EndpointOutcome<V2HttpReply>, BootstrapError> {
        let (url, audit_origin) = target;
        validate_idempotency_key(idempotency_key)?;
        if body_bytes.len() > max_request_bytes {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "corps de requête {operation} dépasse {max_request_bytes} octets ({})",
                    body_bytes.len()
                ),
            });
        }
        let content_len = body_bytes.len();
        let request_digest = prefixed_sha256(&body_bytes);
        let correlation_str = correlation_id.hyphenated().to_string();

        let dynamic_token = self.load_dynamic_bearer_token().await?;

        let mut builder = self
            .http
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .header(CONTENT_LENGTH, content_len)
            .header(HEADER_CORRELATION_ID, correlation_str.as_str())
            .header(HEADER_IDEMPOTENCY_KEY, idempotency_key)
            .header(HEADER_REQUEST_DIGEST, request_digest.as_str())
            .header(HEADER_REQUEST_DIGEST_MODE, REQUEST_DIGEST_MODE_RAW_BYTES_V1);
        if let Some(ws_id) = workspace_override.or_else(|| {
            self.data_workspace_scope
                .as_ref()
                .map(|s| s.data_workspace_id)
        }) {
            builder = builder.header(HEADER_OVPT_WORKSPACE_ID, ws_id.hyphenated().to_string());
        }
        if let Some(trace_ctx) = unleash_platform::logging::current_trace_context() {
            builder = builder
                .header("x-request-id", trace_ctx.request_id.as_str())
                .header("traceparent", trace_ctx.traceparent());
        }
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

        let is_expected_2xx =
            status == StatusCode::OK || (accept_created_201 && status == StatusCode::CREATED);
        if is_expected_2xx {
            verify_v2_response_headers(&headers, &correlation_str)?;
            let raw = read_bounded_response(
                &mut response,
                max_success_bytes,
                operation,
                false,
                audit_origin,
            )
            .await?;
            let header_strs = collect_header_values(&headers, HEADER_RECEIPT_SHA256)?;
            verify_sha256_header(HEADER_RECEIPT_SHA256, &header_strs, &raw)?;
            return Ok(EndpointOutcome::Ok(V2HttpReply {
                status,
                correlation_id: correlation_str,
                body: raw,
            }));
        }

        let err_bytes =
            read_bounded_response(&mut response, 16 * 1024, operation, true, audit_origin).await?;
        classify_v2_error_response(operation, status, &headers, &err_bytes)
    }

    async fn get_v2_json(
        &self,
        operation: &'static str,
        path_and_query: &str,
        mission_id: &str,
        attempt_id: &str,
        correlation_id: Uuid,
        max_success_bytes: usize,
    ) -> Result<EndpointOutcome<V2HttpReply>, BootstrapError> {
        let url = format!("{}{}", self.base_origin, path_and_query);
        let audit_origin = self.base_origin.as_str();
        let correlation_str = correlation_id.hyphenated().to_string();

        let dynamic_token = self.load_dynamic_bearer_token().await?;

        let mut builder = self
            .http
            .get(&url)
            .header(ACCEPT, "application/json")
            .header(HEADER_CORRELATION_ID, correlation_str.as_str())
            .header("X-Mission-Id", mission_id)
            .header("X-Attempt-Id", attempt_id);
        if let Some(ws_id) = self
            .data_workspace_scope
            .as_ref()
            .map(|s| s.data_workspace_id)
        {
            builder = builder.header(HEADER_OVPT_WORKSPACE_ID, ws_id.hyphenated().to_string());
        }
        if let Some(trace_ctx) = unleash_platform::logging::current_trace_context() {
            builder = builder
                .header("x-request-id", trace_ctx.request_id.as_str())
                .header("traceparent", trace_ctx.traceparent());
        }
        if let Some(ref token) = dynamic_token {
            builder = builder.header(AUTHORIZATION, build_sensitive_bearer_header(token)?);
        }

        let mut response = builder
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
            verify_v2_response_headers(&headers, &correlation_str)?;
            let raw = read_bounded_response(
                &mut response,
                max_success_bytes,
                operation,
                false,
                audit_origin,
            )
            .await?;
            let header_strs = collect_header_values(&headers, HEADER_RECEIPT_SHA256)?;
            verify_sha256_header(HEADER_RECEIPT_SHA256, &header_strs, &raw)?;
            return Ok(EndpointOutcome::Ok(V2HttpReply {
                status,
                correlation_id: correlation_str,
                body: raw,
            }));
        }

        let err_bytes =
            read_bounded_response(&mut response, 16 * 1024, operation, true, audit_origin).await?;
        classify_v2_error_response(operation, status, &headers, &err_bytes)
    }
}

fn verify_v2_response_headers(
    headers: &HeaderMap,
    expected_correlation_id: &str,
) -> Result<(), BootstrapError> {
    let ct_vals = collect_header_values(headers, CONTENT_TYPE.as_str())?;
    if ct_vals.len() != 1 {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("en-tête Content-Type unique obligatoire sur réponse v2"),
        });
    }
    let Some(ct_first) = ct_vals.first() else {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("en-tête Content-Type manquant sur réponse v2"),
        });
    };
    let media = ct_first.split(';').next().unwrap_or("").trim();
    if !media.eq_ignore_ascii_case("application/json")
        && !media.to_ascii_lowercase().ends_with("+json")
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("Content-Type non JSON rejeté sur réponse v2"),
        });
    }

    let cache_control_vals = collect_header_values(headers, CACHE_CONTROL.as_str())?;
    if cache_control_vals.len() != 1
        || cache_control_vals
            .first()
            .is_none_or(|v| v.trim() != "no-store")
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("en-tête Cache-Control: no-store obligatoire sur réponse v2"),
        });
    }

    let corr_vals = collect_header_values(headers, HEADER_CORRELATION_ID)?;
    if corr_vals.len() != 1
        || corr_vals
            .first()
            .is_none_or(|v| v.trim() != expected_correlation_id)
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("en-tête X-Correlation-Id manquant ou divergent sur réponse v2"),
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

fn classify_v1_error_response<T>(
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
                tracing::warn!(
                    operation,
                    status = status.as_u16(),
                    reason = %err,
                    "Réponse d'erreur AIFM v1 malformée ou hors contrat : repli HTTP générique"
                );
                None
            }
        }
    };
    let retry_after_secs = parse_retry_after(headers);
    let code = parsed_err.as_ref().map_or_else(
        || format!("HTTP_{}", status.as_u16()),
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

fn classify_v2_error_response<T>(
    operation: &'static str,
    status: StatusCode,
    headers: &HeaderMap,
    err_bytes: &[u8],
) -> Result<EndpointOutcome<T>, BootstrapError> {
    let parsed_err = if err_bytes.is_empty() {
        None
    } else {
        match decode_v2_error_strict(err_bytes) {
            Ok(err) => Some(err),
            Err(err) => {
                tracing::warn!(
                    operation,
                    status = status.as_u16(),
                    reason = %err,
                    "Réponse ErrorResponse v2 malformée ou hors contrat : repli HTTP générique"
                );
                None
            }
        }
    };
    let retry_after_secs = parse_retry_after(headers);
    let code = parsed_err
        .as_ref()
        .map_or_else(|| format!("HTTP_{}", status.as_u16()), |e| e.code.clone());
    let retryable = parsed_err.as_ref().is_some_and(|e| e.retryable);

    // Seul un 503 explicitement retryable=true devient Unavailable (ex. provider_unavailable_no_external_fallback
    // porte retryable=false et échoue immédiatement sans retry).
    if status == StatusCode::SERVICE_UNAVAILABLE && retryable {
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

pub(crate) async fn read_bounded_response(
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
            reason: format!("réponse HTTP 2xx '{operation}' vide"),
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
    fn v1_error_classification_preserves_legacy_aifm023_behavior() {
        let headers = HeaderMap::new();

        let err_403 =
            classify_v1_error_response::<()>("acknowledge", StatusCode::FORBIDDEN, &headers, &[])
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
            classify_v1_error_response::<()>("acknowledge", StatusCode::CONFLICT, &headers, &[])
                .unwrap_err();
        assert!(matches!(
            err_409,
            BootstrapError::AifmConflict { status: 409, .. }
        ));

        let mut retry_headers = HeaderMap::new();
        retry_headers.insert(RETRY_AFTER, HeaderValue::from_static("3"));
        let ok_503 = br#"{"schema_version":"aifm.worker-mission-error.v1","code":"MISSION_UNAVAILABLE","retryable":true}"#;
        let outcome = classify_v1_error_response::<()>(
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

    #[test]
    fn v2_error_classification_handles_all_openapi_error_codes_strictly() {
        let headers = HeaderMap::new();
        let corr = "11111111-1111-4111-8111-111111111111";

        let secret_err = format!(
            r#"{{"code":"SECRET_MATERIAL_FORBIDDEN","message":"secret detected","correlation_id":"{corr}","retryable":false}}"#
        );
        let res_400 = classify_v2_error_response::<()>(
            "events",
            StatusCode::BAD_REQUEST,
            &headers,
            secret_err.as_bytes(),
        )
        .unwrap_err();
        assert!(matches!(
            res_400,
            BootstrapError::AifmRejected { status: 400, ref code, retryable: false, .. }
                if code == "SECRET_MATERIAL_FORBIDDEN"
        ));

        for conflict_code in [
            "idempotency_conflict",
            "POD1_NOT_TERMINATED",
            "TOOL_PROXY_NONCE_ALREADY_CONSUMED",
            "TOOL_PROXY_OUTCOME_UNKNOWN",
            "STALE_ATTEMPT_FENCED",
            "REPORT_DIGEST_CONFLICT",
        ] {
            let body = format!(
                r#"{{"code":"{conflict_code}","message":"conflict","correlation_id":"{corr}","retryable":false}}"#
            );
            let res = classify_v2_error_response::<()>(
                "batch-report",
                StatusCode::CONFLICT,
                &headers,
                body.as_bytes(),
            )
            .unwrap_err();
            assert!(matches!(
                res,
                BootstrapError::AifmConflict { status: 409, ref code, .. } if code == conflict_code
            ));
        }

        // 503 provider_unavailable_no_external_fallback (retryable: false) -> AifmRejected (no retry!)
        let no_fb = format!(
            r#"{{"code":"provider_unavailable_no_external_fallback","message":"local unavailable","correlation_id":"{corr}","retryable":false}}"#
        );
        let res_no_fb = classify_v2_error_response::<()>(
            "llm-relay",
            StatusCode::SERVICE_UNAVAILABLE,
            &headers,
            no_fb.as_bytes(),
        )
        .unwrap_err();
        assert!(matches!(
            res_no_fb,
            BootstrapError::AifmRejected { status: 503, ref code, retryable: false, .. }
                if code == "provider_unavailable_no_external_fallback"
        ));

        // 503 with retryable: true -> Unavailable
        let mut retry_headers = HeaderMap::new();
        retry_headers.insert(RETRY_AFTER, HeaderValue::from_static("2"));
        let retry_503 = format!(
            r#"{{"code":"SERVICE_UNAVAILABLE","message":"transient","correlation_id":"{corr}","retryable":true}}"#
        );
        let res_retry = classify_v2_error_response::<()>(
            "checkpoint",
            StatusCode::SERVICE_UNAVAILABLE,
            &retry_headers,
            retry_503.as_bytes(),
        )
        .unwrap();
        assert!(matches!(
            res_retry,
            EndpointOutcome::Unavailable {
                status: 503,
                retry_after_secs: Some(2),
                ..
            }
        ));
    }

    #[test]
    fn v2_response_headers_reject_duplicate_content_type() {
        let corr = "11111111-1111-4111-8111-111111111111";
        let mut headers = HeaderMap::new();
        headers.append(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.append(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert(HEADER_CORRELATION_ID, HeaderValue::from_static(corr));
        assert!(matches!(
            verify_v2_response_headers(&headers, corr),
            Err(BootstrapError::IntegrityViolation { .. })
        ));
    }
}
