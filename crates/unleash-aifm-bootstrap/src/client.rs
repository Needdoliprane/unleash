// SPDX-License-Identifier: Apache-2.0
//! Client HTTPS `mTLS` strict vers AIFM C12 (`reqwest` + `rustls`, `ADR-24`).

use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, RETRY_AFTER};
use reqwest::{Certificate, Client, Identity, StatusCode};
use unleash_platform::redact_url_for_audit;
use zeroize::Zeroizing;

use crate::config::{InstallationTrustConfig, LoadedTrustMaterial};
use crate::error::BootstrapError;
use crate::wire::{
    HEADER_MANIFEST_SHA256, HEADER_RECEIPT_SHA256, MAX_MANIFEST_BYTES, MAX_RECEIPT_BYTES,
    MAX_REQUEST_BYTES, WorkerAcknowledgementReadRequest, WorkerAcknowledgementReceipt,
    WorkerAcknowledgementRequest, WorkerMissionManifest, WorkerMissionRequest, decode_error_strict,
    decode_manifest_strict, decode_receipt_strict, encode_bounded_request, verify_sha256_header,
};

const FETCH_PATH: &str = "/internal/v1/worker-missions/fetch";
const ACKNOWLEDGE_PATH: &str = "/internal/v1/worker-missions/acknowledge";
const ACKNOWLEDGEMENT_READ_PATH: &str = "/internal/v1/worker-missions/acknowledgement";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Résultat d'un appel POST à AIFM C12 distinguant le succès, un `503` réessayable et un refus.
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
    bearer_token: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for AifmHttpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AifmHttpClient")
            .field("base_origin", &redact_url_for_audit(&self.base_origin))
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "<REDACTED>"),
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
            bearer_token: material.bearer_token.clone(),
        })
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

    pub(crate) async fn fetch_manifest_attempt(
        &self,
        req: &WorkerMissionRequest,
    ) -> Result<EndpointOutcome<WorkerMissionManifest>, BootstrapError> {
        match self
            .post_json(
                "fetch",
                FETCH_PATH,
                req,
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

    async fn post_json<T: serde::Serialize>(
        &self,
        operation: &'static str,
        path: &str,
        payload: &T,
        sha_header_name: &str,
        max_success_bytes: usize,
    ) -> Result<EndpointOutcome<Vec<u8>>, BootstrapError> {
        let body_bytes = encode_bounded_request(payload)?;
        let content_len = body_bytes.len();
        let url = format!("{}{}", self.base_origin, path);

        let mut builder = self
            .http
            .post(&url)
            .header(CONTENT_TYPE, "application/json")
            .header(CONTENT_LENGTH, content_len);
        if let Some(ref token) = self.bearer_token {
            let auth_header = Zeroizing::new(format!("Bearer {}", token.as_str()));
            builder = builder.header(AUTHORIZATION, auth_header.as_str());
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
            let raw = read_bounded_response(&mut response, max_success_bytes, operation).await?;
            let header_strs = collect_header_values(&headers, sha_header_name)?;
            verify_sha256_header(sha_header_name, &header_strs, &raw)?;
            return Ok(EndpointOutcome::Ok(raw));
        }

        let err_bytes = read_bounded_response(&mut response, MAX_REQUEST_BYTES, operation).await?;
        let parsed_err = decode_error_strict(&err_bytes).ok();
        let retry_after_secs = parse_retry_after(&headers);
        let code = parsed_err
            .as_ref()
            .map_or_else(|| format!("HTTP_{}", status.as_u16()), |e| e.code.clone());
        let retryable = parsed_err
            .as_ref()
            .map_or(status == StatusCode::SERVICE_UNAVAILABLE, |e| e.retryable);

        if status == StatusCode::SERVICE_UNAVAILABLE {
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
}

async fn read_bounded_response(
    response: &mut reqwest::Response,
    max_bytes: usize,
    operation: &'static str,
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
            reason: format!("lecture interrompue de la réponse HTTP : {err}"),
        })?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!("réponse '{operation}' dépasse le plafond de {max_bytes} octets"),
            });
        }
        out.extend_from_slice(&chunk);
    }
    if out.is_empty() {
        if operation == "acknowledge" {
            return Err(BootstrapError::HttpTransport {
                operation,
                timed_out: true,
                reason: String::from("réponse HTTP vide après envoi sur /acknowledge"),
            });
        }
        return Err(BootstrapError::IntegrityViolation {
            reason: format!("réponse HTTP '{operation}' vide"),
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
