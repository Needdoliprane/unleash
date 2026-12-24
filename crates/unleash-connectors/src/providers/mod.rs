// SPDX-License-Identifier: Apache-2.0
//! Trait commun [`DocumentConnector`], helpers partagés et adaptateurs des trois services F013.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::header::{CONTENT_TYPE, ETAG, HeaderMap, HeaderName, HeaderValue};
use serde::Deserialize;
use unleash_domain::{ClockPort, Sha256Digest, TimestampMs};
use url::Url;

use crate::http::{
    MAX_METADATA_RESPONSE_BYTES, RequestMode, apply_bearer_auth, build_client, execute_validated,
    execute_validated_tagged, sanitize_source_uri,
};
use crate::oauth::{ValidatedOidcIdentity, parse_scope_list};
use crate::policy::{
    ABSOLUTE_MAX_DOCUMENT_BYTES, EndpointSecurityPolicy, HttpTimeouts, authorize_grant_operation,
    validate_remote_id, validate_write_request,
};
use crate::types::{
    CaptureConsistency, ConnectorCapability, ConnectorError, ConnectorGrant, ConnectorProvider,
    ConnectorSecret, DocumentChangesPage, DocumentListPage, DocumentMetadata, DocumentPayload,
    DocumentProvenance, DocumentTargetRequest, ListChangesRequest, ListDocumentsRequest,
    McpAccountObservation, PrincipalSubjectType, ReadDocumentRequest, WriteDocumentRequest,
    WriteDocumentResult,
};

pub mod google_drive;
pub mod notion;
pub mod onedrive;
pub mod ovpt_dam;

pub use google_drive::GoogleDriveConnector;
pub use notion::NotionConnector;
pub use onedrive::OneDriveConnector;
pub use ovpt_dam::{
    DamActorContext, DamAuditEntry, DamAuditEventKind, DamAuthzCheckResponse, DamAuthzDecision,
    DamAuthzTuple, DamCapabilitiesResponse, DamExecutionRecord, DamExecutionRecordState,
    DamGrantExecuteInput, DamGrantExecutionLedger, DamGrantExecutionOutcome, DamGrantOperation,
    DamGrantProposal, DamMandatedGrant, DamServiceLimits, DamWorkspaceCapabilitiesResponse,
    OVPT_DAM_AUDIENCE, OVPT_DAM_CONTRACT, OVPT_DAM_DEFAULT_SIGNATURE_TTL_SECS,
    OVPT_DAM_FORBIDDEN_AUDIENCE_AIFM, OVPT_DAM_INTEGRATION_ID, OVPT_DAM_MAX_AUTHZ_TUPLES,
    OVPT_DAM_MAX_CLOCK_SKEW_SECS, OVPT_DAM_MAX_RESPONSE_BYTES, OVPT_DAM_MAX_SIGNATURE_WINDOW_SECS,
    OvptDamConfig, OvptDamConnector, OvptDamEndpointPolicy, verify_no_storage_credentials,
};

/// Version courante de l'extracteur/normaliseur F013.
pub(crate) const EXTRACTION_VERSION: &str = "unleash.connector.v1";

/// Future boîte et `Send` utilisée par le port objet-safe [`DocumentConnector`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Horloge système par défaut implémentant [`ClockPort`].
#[derive(Debug, Default)]
pub struct SystemConnectorClock;

impl ClockPort for SystemConnectorClock {
    fn now_ms(&self) -> TimestampMs {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0_i64, |duration| {
                i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
            });
        TimestampMs::new(millis)
    }
}

/// Configuration partagée de construction d'un adaptateur de connecteur.
#[derive(Clone)]
pub struct ConnectorConfig {
    /// URL de base de l'API REST du fournisseur.
    pub base_url: String,
    /// URL de base optionnelle dédiée à l'upload (ex. `Google Drive` `/upload/drive/v3`).
    pub upload_base_url: Option<String>,
    /// Politique de sécurité réseau des endpoints.
    pub security_policy: EndpointSecurityPolicy,
    /// Délais bornés HTTP.
    pub timeouts: HttpTimeouts,
    /// Horloge injectée pour la provenance et le contrôle d'expiration.
    pub clock: Arc<dyn ClockPort>,
    /// En-tête `Notion-Version` épinglé pour le connecteur Notion.
    pub notion_version: String,
}

impl std::fmt::Debug for ConnectorConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectorConfig")
            .field("base_url", &self.base_url)
            .field("upload_base_url", &self.upload_base_url)
            .field("security_policy", &self.security_policy)
            .field("timeouts", &self.timeouts)
            .field("notion_version", &self.notion_version)
            .finish_non_exhaustive()
    }
}

impl ConnectorConfig {
    /// Construit une configuration de production `StrictHttps` pour un endpoint officiel.
    #[must_use]
    pub fn production(base_url: impl Into<String>, clock: Arc<dyn ClockPort>) -> Self {
        Self {
            base_url: base_url.into(),
            upload_base_url: None,
            security_policy: EndpointSecurityPolicy::StrictHttps,
            timeouts: HttpTimeouts::default(),
            clock,
            notion_version: "2022-06-28".to_owned(),
        }
    }

    /// Construit une configuration de test loopback (`127.0.0.1` / `[::1]`).
    #[must_use]
    pub fn for_loopback_test(base_url: impl Into<String>, clock: Arc<dyn ClockPort>) -> Self {
        Self {
            base_url: base_url.into(),
            upload_base_url: None,
            security_policy: EndpointSecurityPolicy::LoopbackHttpForTest,
            timeouts: HttpTimeouts::default(),
            clock,
            notion_version: "2022-06-28".to_owned(),
        }
    }
}

/// Contrat unifié des adaptateurs documentaires (`Google Drive`, `OneDrive`, `Notion`).
pub trait DocumentConnector: Send + Sync {
    /// Fournisseur servi par cet adaptateur.
    fn provider(&self) -> ConnectorProvider;

    /// Parcourt ou recherche les documents sous une racine autorisée avec pagination opaque.
    ///
    /// # Sûreté à l'annulation
    /// Lecture paginée idempotente sans effet externe ; l'annulation abandonne la requête HTTP
    /// en cours sans muter l'état local ni distant.
    fn list_documents<'a>(
        &'a self,
        grant: &'a ConnectorGrant,
        request: ListDocumentsRequest,
    ) -> BoxFuture<'a, Result<DocumentListPage, ConnectorError>>;

    /// Relève incrémentalement les changements et suppressions (`tombstones`) sous une racine
    /// autorisée depuis un curseur opaque (`REQ-DOC-005`).
    ///
    /// # Sûreté à l'annulation
    /// Lecture incrémentale idempotente sans effet externe ; le curseur précédent demeure valide
    /// tant que l'appelant n'a pas persisté `next_cursor` après retour réussi.
    fn list_changes<'a>(
        &'a self,
        grant: &'a ConnectorGrant,
        request: ListChangesRequest,
    ) -> BoxFuture<'a, Result<DocumentChangesPage, ConnectorError>>;

    /// Récupère et normalise les métadonnées d'un document précis.
    ///
    /// # Sûreté à l'annulation
    /// Lecture idempotente sans effet externe ; l'annulation ferme simplement la requête HTTP.
    fn get_metadata<'a>(
        &'a self,
        grant: &'a ConnectorGrant,
        request: DocumentTargetRequest,
    ) -> BoxFuture<'a, Result<DocumentMetadata, ConnectorError>>;

    /// Télécharge ou exporte le document en streaming borné avec `SHA-256` et provenance canonique.
    ///
    /// # Sûreté à l'annulation
    /// Lecture en streaming borné en mémoire sans écriture partielle durable ni effet externe.
    fn read_document<'a>(
        &'a self,
        grant: &'a ConnectorGrant,
        request: ReadDocumentRequest,
    ) -> BoxFuture<'a, Result<DocumentPayload, ConnectorError>>;

    /// Crée ou met à jour un document ou des blocs sous précondition et clé d'idempotence.
    ///
    /// Ne réessaye jamais automatiquement après envoi : toute interruption post-dispatch
    /// retourne [`ConnectorError::OutcomeUnknown`].
    ///
    /// # Sûreté à l'annulation
    /// Effet externe non idempotent côté transport : une annulation après l'envoi HTTP laisse
    /// l'issue inconnue (`INV-035`, `REQ-REC-004`) ; l'appelant doit persister l'intention avant
    /// appel et réconcilier par la clé d'idempotence.
    fn write_document<'a>(
        &'a self,
        grant: &'a ConnectorGrant,
        request: WriteDocumentRequest,
    ) -> BoxFuture<'a, Result<WriteDocumentResult, ConnectorError>>;
}

/// Paramètres d'envoi d'une requête d'écriture validée.
pub(crate) struct WriteDispatch<'a> {
    pub(crate) method: reqwest::Method,
    pub(crate) url: Url,
    pub(crate) body_bytes: Vec<u8>,
    pub(crate) content_type: &'a str,
    pub(crate) operation: &'static str,
    pub(crate) resource_hint: &'a str,
    pub(crate) idempotency_key: &'a str,
    pub(crate) expected_revision: Option<&'a str>,
    pub(crate) extra_headers: &'a [(HeaderName, HeaderValue)],
}

/// Résumé d'une écriture distante confirmée avant construction de [`WriteDocumentResult`].
pub(crate) struct WriteResultParams {
    pub(crate) remote_id: String,
    pub(crate) remote_revision_or_etag: Option<String>,
    pub(crate) content_sha256: Sha256Digest,
    pub(crate) byte_len: usize,
    pub(crate) written_at_ms: TimestampMs,
    pub(crate) source_uri: String,
    pub(crate) idempotency_key: String,
}

/// Contexte HTTP validé partagé par les trois adaptateurs de connecteur.
#[derive(Clone)]
pub(crate) struct ValidatedConnectorBase {
    pub(crate) provider: ConnectorProvider,
    pub(crate) base_url: Url,
    pub(crate) upload_base_url: Url,
    pub(crate) security_policy: EndpointSecurityPolicy,
    pub(crate) clock: Arc<dyn ClockPort>,
    pub(crate) client: reqwest::Client,
}

impl std::fmt::Debug for ValidatedConnectorBase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ValidatedConnectorBase")
            .field("provider", &self.provider)
            .field("base_url", &self.base_url.as_str())
            .field("upload_base_url", &self.upload_base_url.as_str())
            .field("security_policy", &self.security_policy)
            .finish_non_exhaustive()
    }
}

impl ValidatedConnectorBase {
    pub(crate) fn new(
        provider: ConnectorProvider,
        config: ConnectorConfig,
    ) -> Result<Self, ConnectorError> {
        let base_url = config.security_policy.validate_url(&config.base_url)?;
        let upload_base_url = match &config.upload_base_url {
            Some(upload) => config.security_policy.validate_url(upload)?,
            None => base_url.clone(),
        };
        let client = build_client(config.security_policy, config.timeouts)?;
        Ok(Self {
            provider,
            base_url,
            upload_base_url,
            security_policy: config.security_policy,
            clock: config.clock,
            client,
        })
    }

    pub(crate) fn endpoint_url(
        &self,
        use_upload_base: bool,
        relative_path: &str,
    ) -> Result<Url, ConnectorError> {
        let root = if use_upload_base {
            &self.upload_base_url
        } else {
            &self.base_url
        };
        let base_trimmed = root.as_str().trim_end_matches('/');
        let rel_trimmed = relative_path.trim_start_matches('/');
        let combined = format!("{base_trimmed}/{rel_trimmed}");
        self.security_policy.validate_url(&combined)
    }

    pub(crate) async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        grant: &ConnectorGrant,
        url: Url,
        extra_headers: &[(HeaderName, HeaderValue)],
        resource_hint: &str,
        allow_cursor_400: bool,
    ) -> Result<T, ConnectorError> {
        self.get_json_with_headers(grant, url, extra_headers, resource_hint, allow_cursor_400)
            .await
            .map(|(parsed, _)| parsed)
    }

    pub(crate) async fn get_json_with_headers<T: serde::de::DeserializeOwned>(
        &self,
        grant: &ConnectorGrant,
        url: Url,
        extra_headers: &[(HeaderName, HeaderValue)],
        resource_hint: &str,
        allow_cursor_400: bool,
    ) -> Result<(T, HeaderMap), ConnectorError> {
        let mut builder = apply_bearer_auth(self.client.get(url), grant.access_token());
        for (name, value) in extra_headers {
            builder = builder.header(name, value);
        }
        let req = builder
            .build()
            .map_err(|_| ConnectorError::InvalidConfiguration {
                reason: "impossible de construire la requête HTTP GET".to_owned(),
            })?;
        let (body, _, headers) = execute_validated(
            &self.client,
            req,
            RequestMode::Read { allow_cursor_400 },
            self.provider,
            resource_hint,
            None,
            MAX_METADATA_RESPONSE_BYTES,
            self.clock.now_ms(),
        )
        .await?;
        let parsed =
            serde_json::from_slice(&body).map_err(|_| ConnectorError::ContractViolation {
                reason: format!("réponse JSON {} invalide", self.provider),
            })?;
        Ok((parsed, headers))
    }

    pub(crate) async fn post_json<T: serde::de::DeserializeOwned>(
        &self,
        grant: &ConnectorGrant,
        url: Url,
        payload: &serde_json::Value,
        extra_headers: &[(HeaderName, HeaderValue)],
        resource_hint: &str,
        allow_cursor_400: bool,
    ) -> Result<T, ConnectorError> {
        let body_bytes =
            serde_json::to_vec(payload).map_err(|_| ConnectorError::InvalidConfiguration {
                reason: "impossible de sérialiser la requête JSON".to_owned(),
            })?;
        let mut builder = apply_bearer_auth(self.client.post(url), grant.access_token())
            .header(CONTENT_TYPE, "application/json")
            .body(body_bytes);
        for (name, value) in extra_headers {
            builder = builder.header(name, value);
        }
        let req = builder
            .build()
            .map_err(|_| ConnectorError::InvalidConfiguration {
                reason: "impossible de construire la requête HTTP POST".to_owned(),
            })?;
        let (body, _, _) = execute_validated(
            &self.client,
            req,
            RequestMode::Read { allow_cursor_400 },
            self.provider,
            resource_hint,
            None,
            MAX_METADATA_RESPONSE_BYTES,
            self.clock.now_ms(),
        )
        .await?;
        serde_json::from_slice(&body).map_err(|_| ConnectorError::ContractViolation {
            reason: format!("réponse JSON {} invalide", self.provider),
        })
    }

    pub(crate) async fn download_bounded(
        &self,
        grant: &ConnectorGrant,
        url: Url,
        extra_headers: &[(HeaderName, HeaderValue)],
        resource_hint: &str,
        max_bytes: usize,
    ) -> Result<(Vec<u8>, Sha256Digest, HeaderMap), ConnectorError> {
        let mut builder = apply_bearer_auth(self.client.get(url), grant.access_token());
        for (name, value) in extra_headers {
            builder = builder.header(name, value);
        }
        let req = builder
            .build()
            .map_err(|_| ConnectorError::InvalidConfiguration {
                reason: "impossible de construire la requête de téléchargement".to_owned(),
            })?;
        execute_validated(
            &self.client,
            req,
            RequestMode::Read {
                allow_cursor_400: false,
            },
            self.provider,
            resource_hint,
            None,
            max_bytes,
            self.clock.now_ms(),
        )
        .await
    }

    pub(crate) async fn dispatch_write(
        &self,
        grant: &ConnectorGrant,
        dispatch: WriteDispatch<'_>,
    ) -> Result<(Vec<u8>, HeaderMap), ConnectorError> {
        let mut builder = apply_bearer_auth(
            self.client.request(dispatch.method, dispatch.url),
            grant.access_token(),
        )
        .header(CONTENT_TYPE, dispatch.content_type)
        .header("Idempotency-Key", dispatch.idempotency_key)
        .body(dispatch.body_bytes);

        if let Some(expected_rev) = dispatch.expected_revision {
            builder = builder.header("If-Match", expected_rev);
        }
        for (name, value) in dispatch.extra_headers {
            builder = builder.header(name, value);
        }

        let built = builder
            .build()
            .map_err(|_| ConnectorError::InvalidConfiguration {
                reason: "impossible de construire la requête d'écriture".to_owned(),
            })?;

        let (response_bytes, _, headers) = execute_validated(
            &self.client,
            built,
            RequestMode::Write {
                operation: dispatch.operation,
            },
            self.provider,
            dispatch.resource_hint,
            dispatch.expected_revision.map(str::to_owned),
            MAX_METADATA_RESPONSE_BYTES,
            self.clock.now_ms(),
        )
        .await?;

        Ok((response_bytes, headers))
    }

    fn validate_paged_read(
        &self,
        grant: &ConnectorGrant,
        root_id: &str,
        container_id: Option<&str>,
        page_size: usize,
    ) -> Result<TimestampMs, ConnectorError> {
        let now_ms = self.clock.now_ms();
        authorize_grant_operation(
            grant,
            self.provider,
            ConnectorCapability::Read,
            root_id,
            now_ms,
        )?;
        if let Some(cid) = container_id {
            validate_remote_id(cid)?;
        }
        if page_size == 0 || page_size > 200 {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "page_size doit être compris entre 1 et 200".to_owned(),
            });
        }
        Ok(now_ms)
    }

    pub(crate) fn validate_list(
        &self,
        grant: &ConnectorGrant,
        request: &ListDocumentsRequest,
    ) -> Result<TimestampMs, ConnectorError> {
        self.validate_paged_read(
            grant,
            &request.root_id,
            request.container_id.as_deref(),
            request.page_size,
        )
    }

    pub(crate) fn validate_changes(
        &self,
        grant: &ConnectorGrant,
        request: &ListChangesRequest,
    ) -> Result<TimestampMs, ConnectorError> {
        self.validate_paged_read(
            grant,
            &request.root_id,
            request.container_id.as_deref(),
            request.page_size,
        )
    }

    pub(crate) fn validate_target(
        &self,
        grant: &ConnectorGrant,
        request: &DocumentTargetRequest,
    ) -> Result<TimestampMs, ConnectorError> {
        let now_ms = self.clock.now_ms();
        authorize_grant_operation(
            grant,
            self.provider,
            ConnectorCapability::Read,
            &request.root_id,
            now_ms,
        )?;
        validate_remote_id(&request.document_id)?;
        if let Some(container_id) = &request.container_id {
            validate_remote_id(container_id)?;
        }
        Ok(now_ms)
    }

    pub(crate) fn validate_read(
        &self,
        grant: &ConnectorGrant,
        request: &ReadDocumentRequest,
    ) -> Result<TimestampMs, ConnectorError> {
        let now_ms = self.clock.now_ms();
        authorize_grant_operation(
            grant,
            self.provider,
            ConnectorCapability::Read,
            &request.root_id,
            now_ms,
        )?;
        validate_remote_id(&request.document_id)?;
        if let Some(container_id) = &request.container_id {
            validate_remote_id(container_id)?;
        }
        if request.max_bytes == 0 || request.max_bytes > ABSOLUTE_MAX_DOCUMENT_BYTES {
            return Err(ConnectorError::InvalidConfiguration {
                reason: format!(
                    "max_bytes={} hors intervalle 1..={ABSOLUTE_MAX_DOCUMENT_BYTES}",
                    request.max_bytes
                ),
            });
        }
        Ok(now_ms)
    }

    pub(crate) fn validate_write(
        &self,
        grant: &ConnectorGrant,
        request: &WriteDocumentRequest,
    ) -> Result<TimestampMs, ConnectorError> {
        let now_ms = self.clock.now_ms();
        validate_write_request(grant, self.provider, request, now_ms)?;
        Ok(now_ms)
    }

    pub(crate) fn redact_uri(&self, raw: Option<&str>, fallback: &Url) -> String {
        sanitize_source_uri(raw, fallback, self.security_policy)
    }
}

pub(crate) fn url_without_query(url: &Url) -> Url {
    let mut cleaned = url.clone();
    cleaned.set_query(None);
    cleaned.set_fragment(None);
    cleaned
}

pub(crate) fn is_item_in_allowed_roots(
    grant: &ConnectorGrant,
    remote_id: &str,
    parent_ids: &[String],
) -> bool {
    grant.allowed_roots().contains(remote_id)
        || parent_ids
            .iter()
            .any(|parent| grant.allowed_roots().contains(parent))
}

pub(crate) fn is_item_in_root(
    grant: &ConnectorGrant,
    root_id: &str,
    remote_id: &str,
    parent_ids: &[String],
) -> bool {
    is_item_in_allowed_roots(grant, remote_id, parent_ids)
        && (remote_id == root_id || parent_ids.iter().any(|parent| parent == root_id))
}

pub(crate) fn ensure_item_in_root(
    grant: &ConnectorGrant,
    root_id: &str,
    expected_container_id: Option<&str>,
    metadata: &DocumentMetadata,
) -> Result<(), ConnectorError> {
    if !is_item_in_allowed_roots(grant, &metadata.remote_id, &metadata.parent_ids) {
        return Err(ConnectorError::ScopeDenied {
            reason: format!(
                "ressource '{}' hors des racines autorisées",
                metadata.remote_id
            ),
        });
    }
    if metadata.remote_id != root_id && !metadata.parent_ids.iter().any(|p| p == root_id) {
        return Err(ConnectorError::ScopeDenied {
            reason: format!(
                "ressource '{}' hors de la racine demandée '{root_id}'",
                metadata.remote_id
            ),
        });
    }
    if let (Some(expected_container), Some(observed_container)) =
        (expected_container_id, metadata.container_id.as_deref())
        && expected_container != observed_container
    {
        return Err(ConnectorError::ScopeDenied {
            reason: format!(
                "ressource '{}' hors du conteneur attendu '{expected_container}'",
                metadata.remote_id
            ),
        });
    }
    Ok(())
}

pub(crate) fn verify_expected_revision(
    expected: Option<&str>,
    observed: Option<&str>,
) -> Result<(), ConnectorError> {
    if let Some(exp) = expected
        && observed != Some(exp)
    {
        return Err(ConnectorError::RevisionConflict {
            expected: Some(exp.to_owned()),
            observed: observed.map(str::to_owned),
        });
    }
    Ok(())
}

pub(crate) fn filter_items_in_root(
    grant: &ConnectorGrant,
    root_id: &str,
    items: Vec<DocumentMetadata>,
) -> (Vec<DocumentMetadata>, usize) {
    let mut allowed = Vec::with_capacity(items.len());
    let mut filtered = 0_usize;
    for item in items {
        if is_item_in_root(grant, root_id, &item.remote_id, &item.parent_ids) {
            allowed.push(item);
        } else {
            filtered = filtered.saturating_add(1);
        }
    }
    (allowed, filtered)
}

pub(crate) fn is_textual_mime(mime: &str) -> bool {
    let lower = mime.trim().to_ascii_lowercase();
    lower.starts_with("text/")
        || matches!(
            lower.as_str(),
            "application/json"
                | "application/xml"
                | "application/x-yaml"
                | "application/yaml"
                | "application/toml"
                | "application/markdown"
                | "application/vnd.google-apps.document"
                | "application/vnd.google-apps.spreadsheet"
                | "application/vnd.google-apps.presentation"
        )
}

pub(crate) fn is_supported_content_mime(mime: Option<&str>) -> (bool, Option<String>) {
    let Some(mime_str) = mime.map(str::trim).filter(|val| !val.is_empty()) else {
        return (true, None);
    };
    if is_textual_mime(mime_str) {
        (true, None)
    } else {
        (
            false,
            Some(format!("format non textuel ou non parsable : {mime_str}")),
        )
    }
}

pub(crate) fn validate_text_payload_utf8(
    mime: Option<&str>,
    bytes: &[u8],
) -> Result<(), ConnectorError> {
    if mime.is_some_and(is_textual_mime) && std::str::from_utf8(bytes).is_err() {
        return Err(ConnectorError::UnsupportedFormat {
            reason: "contenu textuel UTF-8 invalide".to_owned(),
        });
    }
    Ok(())
}

pub(crate) fn resolve_download_consistency(
    meta: &DocumentMetadata,
    download_headers: &HeaderMap,
    expected_revision: Option<&str>,
    warnings: &mut Vec<String>,
) -> Result<CaptureConsistency, ConnectorError> {
    let Some(meta_rev) = meta.remote_revision_or_etag.as_deref() else {
        return Ok(CaptureConsistency::Unverified);
    };
    let observed_etag = download_headers
        .get(ETAG)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|val| !val.is_empty());
    let Some(download_etag) = observed_etag else {
        return Ok(CaptureConsistency::BestEffortMultiRequest);
    };
    if download_etag.trim_matches('"') == meta_rev.trim_matches('"') {
        Ok(CaptureConsistency::ImmutableVersionCoherent)
    } else if expected_revision.is_some() {
        Err(ConnectorError::RevisionConflict {
            expected: Some(meta_rev.to_owned()),
            observed: Some(download_etag.to_owned()),
        })
    } else {
        warnings.push("ETag de téléchargement divergent de la révision des métadonnées".to_owned());
        Ok(CaptureConsistency::Inconsistent)
    }
}

pub(crate) fn build_provenance(
    metadata: &DocumentMetadata,
    grant: &ConnectorGrant,
    content_sha256: Sha256Digest,
    byte_len: usize,
    retrieved_at_ms: TimestampMs,
    source_uri: String,
    capture_consistency: CaptureConsistency,
) -> DocumentProvenance {
    DocumentProvenance {
        provider: metadata.provider,
        account_id: metadata.account_id.clone(),
        remote_id: metadata.remote_id.clone(),
        container_id: metadata.container_id.clone(),
        remote_revision_or_etag: metadata.remote_revision_or_etag.clone(),
        content_sha256,
        byte_len: u64::try_from(byte_len).unwrap_or(u64::MAX),
        retrieved_at_ms,
        source_uri,
        auth_generation: grant.auth_generation(),
        binding_digest: grant.binding_digest(),
        capture_consistency,
        extraction_version: EXTRACTION_VERSION.to_owned(),
    }
}

pub(crate) fn build_write_result(
    provider: ConnectorProvider,
    grant: &ConnectorGrant,
    params: WriteResultParams,
) -> WriteDocumentResult {
    WriteDocumentResult {
        provider,
        account_id: grant.account_id().to_owned(),
        remote_id: params.remote_id,
        remote_revision_or_etag: params.remote_revision_or_etag,
        content_sha256: params.content_sha256,
        byte_len: u64::try_from(params.byte_len).unwrap_or(u64::MAX),
        written_at_ms: params.written_at_ms,
        source_uri: params.source_uri,
        idempotency_key: params.idempotency_key,
    }
}

pub(crate) fn build_payload(
    metadata: DocumentMetadata,
    provenance: DocumentProvenance,
    content: Vec<u8>,
    partial_capture_warnings: Vec<String>,
) -> DocumentPayload {
    DocumentPayload {
        metadata,
        provenance,
        content,
        partial_capture_warnings,
    }
}

/// Entrées optionnelles d'attribution OIDC fournies à `verify_account` pour `GoogleDrive` et
/// `OneDrive` (`SEC-004`, `R6`).
#[derive(Debug, Clone, Default)]
pub struct OidcIdentityProbeInput {
    /// Identité OIDC déjà vérifiée cryptographiquement lors du même échange ou rafraîchissement.
    pub verified_oidc_identity: Option<ValidatedOidcIdentity>,
    /// URL optionnelle du point d'accès `userinfo` pour vérifier l'identité active du jeton.
    pub userinfo_endpoint: Option<String>,
    /// Émetteur OIDC explicite attendu lorsque `userinfo` ne le retourne pas ou doit être borné.
    pub expected_issuer: Option<String>,
    /// Scopes récemment retournés par le serveur OAuth `/token` lors de l'échange ou du refresh.
    pub token_observed_scopes: Vec<String>,
}

/// Configuration HTTP d'une sonde d'attribution d'identité/scopes pour un serveur MCP (`SEC-004`).
#[derive(Debug, Clone)]
pub struct McpAccountProbeConfig {
    /// URL complète de l'endpoint HTTP retournant l'identité attribuée et les scopes MCP.
    pub probe_url: String,
    /// Politique de sécurité réseau (`StrictHttps` en production, `LoopbackHttpForTest` en test).
    pub security_policy: EndpointSecurityPolicy,
    /// Délais HTTP bornés.
    pub timeouts: HttpTimeouts,
}

#[derive(Deserialize)]
struct RawMcpProbeResponse {
    issuer: Option<String>,
    subject_type: Option<String>,
    subject_id: Option<String>,
    tenant_or_workspace_id: Option<String>,
    scopes: Option<Vec<String>>,
    scope: Option<String>,
}

/// Extrait les scopes d'un en-tête `x-oauth-scopes` s'il est explicitement présent.
pub(crate) fn extract_oauth_scopes_header(headers: &HeaderMap) -> Option<Vec<String>> {
    let raw = headers.get("x-oauth-scopes")?.to_str().ok()?;
    Some(parse_scope_list(raw))
}

/// Sélectionne de manière uniforme la liste de scopes observés (sans repli silencieux lorsqu'un
/// endpoint distant renvoie explicitement un champ `scopes: []` ou `scope: ""`).
pub(crate) fn resolve_explicit_or_fallback_scopes(
    primary_vec: Option<Vec<String>>,
    primary_str: Option<String>,
    header_scopes: Option<Vec<String>>,
    fallback: &[String],
) -> Vec<String> {
    if let Some(items) = primary_vec {
        return items
            .into_iter()
            .flat_map(|item| parse_scope_list(&item))
            .collect();
    }
    if let Some(raw) = primary_str {
        return parse_scope_list(&raw);
    }
    if let Some(header_list) = header_scopes {
        return header_list;
    }
    fallback
        .iter()
        .flat_map(|item| parse_scope_list(item))
        .collect()
}

/// Préfère les scopes explicitement déclarés par un point d'accès primaire (p. ex. `/userinfo`),
/// sinon ceux du point d'accès API (`/about` ou `/me`), sinon les scopes observés sur `/token`.
pub(crate) struct ScopedEvidenceInputs<'a> {
    pub(crate) primary_vec: Option<Vec<String>>,
    pub(crate) primary_str: Option<String>,
    pub(crate) primary_headers: Option<&'a HeaderMap>,
    pub(crate) api_vec: Option<Vec<String>>,
    pub(crate) api_str: Option<String>,
    pub(crate) api_headers: &'a HeaderMap,
    pub(crate) token_fallback: &'a [String],
}

pub(crate) fn combine_observed_scopes(inputs: ScopedEvidenceInputs<'_>) -> Vec<String> {
    let primary_header = inputs.primary_headers.and_then(extract_oauth_scopes_header);
    if inputs.primary_vec.is_some() || inputs.primary_str.is_some() || primary_header.is_some() {
        return resolve_explicit_or_fallback_scopes(
            inputs.primary_vec,
            inputs.primary_str,
            primary_header,
            &[],
        );
    }
    resolve_explicit_or_fallback_scopes(
        inputs.api_vec,
        inputs.api_str,
        extract_oauth_scopes_header(inputs.api_headers),
        inputs.token_fallback,
    )
}

/// Interroge la sonde HTTP configurée pour un connecteur MCP et vérifie que l'identité attribuée
/// ainsi que les scopes observés couvrent intégralement `required_scopes` (`SEC-004`).
///
/// # Errors
/// Retourne [`ConnectorError`] (`InvalidConfiguration`, `ScopeDenied`, `Unauthorized`,
/// `AccessRevoked`, `AccessUnverified`, `TransportUnavailable` ou `ContractViolation`).
///
/// # Sûreté à l'annulation
/// Lecture HTTP `GET` idempotente sans effet externe.
pub async fn verify_mcp_account_probe(
    config: &McpAccountProbeConfig,
    account_id: &str,
    access_token: &ConnectorSecret,
    required_scopes: &[String],
    now_ms: TimestampMs,
) -> Result<McpAccountObservation, ConnectorError> {
    if account_id.trim().is_empty() {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "account_id MCP ne peut pas être vide".to_owned(),
        });
    }
    if access_token.is_empty() {
        return Err(ConnectorError::Unauthorized {
            reason: "jeton d'accès MCP absent ou vide".to_owned(),
        });
    }
    let validated_url = config.security_policy.validate_url(&config.probe_url)?;
    let clean_fallback = url_without_query(&validated_url);
    let default_issuer = sanitize_source_uri(None, &clean_fallback, config.security_policy);
    let client = build_client(config.security_policy, config.timeouts)?;
    let req = apply_bearer_auth(client.get(validated_url), access_token)
        .build()
        .map_err(|_| ConnectorError::InvalidConfiguration {
            reason: "impossible de construire la requête de sonde MCP".to_owned(),
        })?;
    let (body, _, headers) = execute_validated_tagged(
        &client,
        req,
        RequestMode::Read {
            allow_cursor_400: false,
        },
        None,
        "mcp",
        "mcp_account_probe",
        None,
        MAX_METADATA_RESPONSE_BYTES,
        now_ms,
    )
    .await?;

    let raw: RawMcpProbeResponse =
        serde_json::from_slice(&body).map_err(|_| ConnectorError::ContractViolation {
            reason: "réponse JSON de sonde MCP invalide".to_owned(),
        })?;
    let subject_id = raw
        .subject_id
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ConnectorError::ContractViolation {
            reason: "subject_id absent de la réponse de sonde MCP".to_owned(),
        })?;
    let issuer = raw
        .issuer
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or(default_issuer);
    let subject_type = match raw.subject_type.as_deref() {
        Some("user") => PrincipalSubjectType::User,
        Some("integration") => PrincipalSubjectType::Integration,
        Some("service") | None => PrincipalSubjectType::Service,
        Some(other) => {
            return Err(ConnectorError::ContractViolation {
                reason: format!("subject_type MCP invalide : {other}"),
            });
        }
    };
    let observed_scopes = resolve_explicit_or_fallback_scopes(
        raw.scopes,
        raw.scope,
        extract_oauth_scopes_header(&headers),
        &[],
    );
    if observed_scopes.is_empty() {
        return Err(ConnectorError::ScopeDenied {
            reason: "aucun scope observé par la sonde MCP".to_owned(),
        });
    }
    let observed_set: BTreeSet<&str> = observed_scopes.iter().map(String::as_str).collect();
    let non_empty_req: Vec<&str> = required_scopes
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if non_empty_req.is_empty() {
        return Err(ConnectorError::ScopeDenied {
            reason: "au moins un scope requis pour vérifier le compte MCP".to_owned(),
        });
    }
    for req_scope in non_empty_req {
        if !observed_set.contains(req_scope) {
            return Err(ConnectorError::ScopeDenied {
                reason: format!("scope requis '{req_scope}' absent de la sonde MCP"),
            });
        }
    }

    Ok(McpAccountObservation {
        issuer,
        subject_type,
        subject_id,
        tenant_or_workspace_id: raw.tenant_or_workspace_id.filter(|s| !s.trim().is_empty()),
        observed_scopes,
        proof_summary: format!("mcp_probe:{account_id}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_one_shot_http(status: &'static str, body: serde_json::Value) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}/probe");
        let payload = serde_json::to_vec(&body).unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0_u8; 2048];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.write_all(&payload).await;
                let _ = sock.shutdown().await;
            }
        });
        url
    }

    #[tokio::test]
    async fn mcp_probe_attributes_identity_and_enforces_scopes_and_errors() {
        let ok_url = spawn_one_shot_http(
            "200 OK",
            json!({
                "issuer": "https://mcp.example.internal",
                "subject_type": "service",
                "subject_id": "svc-docs-1",
                "tenant_or_workspace_id": "ws-alpha",
                "scopes": ["read:metadata", "read:content"]
            }),
        )
        .await;
        let cfg = McpAccountProbeConfig {
            probe_url: ok_url,
            security_policy: EndpointSecurityPolicy::LoopbackHttpForTest,
            timeouts: HttpTimeouts::default(),
        };
        let obs = verify_mcp_account_probe(
            &cfg,
            "acc-mcp-1",
            &ConnectorSecret::new("tok-mcp-1"),
            &["read:metadata".to_owned(), "read:content".to_owned()],
            TimestampMs::new(1_760_000_000_000),
        )
        .await
        .unwrap();
        assert_eq!(obs.issuer, "https://mcp.example.internal");
        assert_eq!(obs.subject_id, "svc-docs-1");
        assert_eq!(obs.observed_scopes, vec!["read:metadata", "read:content"]);

        let insuff_url = spawn_one_shot_http(
            "200 OK",
            json!({
                "subject_type": "service",
                "subject_id": "svc-docs-1",
                "scopes": ["read:metadata"]
            }),
        )
        .await;
        let err = verify_mcp_account_probe(
            &McpAccountProbeConfig {
                probe_url: insuff_url,
                ..cfg.clone()
            },
            "acc-mcp-1",
            &ConnectorSecret::new("tok-mcp-1"),
            &["read:metadata".to_owned(), "read:content".to_owned()],
            TimestampMs::new(1_760_000_000_000),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ConnectorError::ScopeDenied { .. }));

        let unauth_url = spawn_one_shot_http("401 Unauthorized", json!({"error": "invalid"})).await;
        let err_401 = verify_mcp_account_probe(
            &McpAccountProbeConfig {
                probe_url: unauth_url,
                ..cfg.clone()
            },
            "acc-mcp-1",
            &ConnectorSecret::new("tok-mcp-1"),
            &["read:metadata".to_owned()],
            TimestampMs::new(1_760_000_000_000),
        )
        .await
        .unwrap_err();
        assert!(matches!(err_401, ConnectorError::Unauthorized { .. }));

        let revoked_url =
            spawn_one_shot_http("403 Forbidden", json!({"code": "access_revoked"})).await;
        let err_403 = verify_mcp_account_probe(
            &McpAccountProbeConfig {
                probe_url: revoked_url,
                ..cfg
            },
            "acc-mcp-1",
            &ConnectorSecret::new("tok-mcp-1"),
            &["read:metadata".to_owned()],
            TimestampMs::new(1_760_000_000_000),
        )
        .await
        .unwrap_err();
        assert!(matches!(err_403, ConnectorError::AccessRevoked { .. }));
    }
}
