// SPDX-License-Identifier: Apache-2.0
//! Trait commun [`DocumentConnector`], helpers partagés et adaptateurs des trois services F013.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::header::{CONTENT_TYPE, ETAG, HeaderMap, HeaderName, HeaderValue};
use unleash_domain::{ClockPort, Sha256Digest, TimestampMs};
use url::Url;

use crate::http::{
    MAX_METADATA_RESPONSE_BYTES, RequestMode, apply_bearer_auth, build_client, execute_validated,
    sanitize_source_uri,
};
use crate::policy::{
    ABSOLUTE_MAX_DOCUMENT_BYTES, EndpointSecurityPolicy, HttpTimeouts, authorize_grant_operation,
    validate_remote_id, validate_write_request,
};
use crate::types::{
    CaptureConsistency, ConnectorCapability, ConnectorError, ConnectorGrant, ConnectorProvider,
    DocumentChangesPage, DocumentListPage, DocumentMetadata, DocumentPayload, DocumentProvenance,
    DocumentTargetRequest, ListChangesRequest, ListDocumentsRequest, ReadDocumentRequest,
    WriteDocumentRequest, WriteDocumentResult,
};

pub mod google_drive;
pub mod notion;
pub mod onedrive;

pub use google_drive::GoogleDriveConnector;
pub use notion::NotionConnector;
pub use onedrive::OneDriveConnector;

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
        let mut builder = apply_bearer_auth(self.client.get(url), grant.access_token());
        for (name, value) in extra_headers {
            builder = builder.header(name, value);
        }
        let req = builder
            .build()
            .map_err(|_| ConnectorError::InvalidConfiguration {
                reason: "impossible de construire la requête HTTP GET".to_owned(),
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
