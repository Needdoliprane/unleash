// SPDX-License-Identifier: Apache-2.0
//! Adaptateur `Google Drive` API v3 (`REQ-DOC-001`..`011`).

use serde::Deserialize;
use unleash_domain::TimestampMs;

use crate::providers::{
    BoxFuture, ConnectorConfig, DocumentConnector, ValidatedConnectorBase, WriteDispatch,
    build_payload, build_provenance, build_write_result, ensure_item_in_scope,
    filter_items_in_scope, is_supported_content_mime, verify_expected_revision,
};
use crate::types::{
    CaptureConsistency, ConnectorCapability, ConnectorError, ConnectorGrant, ConnectorProvider,
    DocumentListPage, DocumentMetadata, DocumentPayload, DocumentTargetRequest,
    ListDocumentsRequest, ReadDocumentRequest, WriteDocumentRequest, WriteDocumentResult,
};

const DRIVE_LIST_FIELDS: &str = "nextPageToken,files(id,name,mimeType,parents,modifiedTime,size,version,headRevisionId,webViewLink,driveId)";
const DRIVE_FILE_FIELDS: &str = "id,name,mimeType,parents,modifiedTime,size,version,headRevisionId,webViewLink,driveId,capabilities";

/// Adaptateur du connecteur documentaire `Google Drive` v3.
#[derive(Debug, Clone)]
pub struct GoogleDriveConnector {
    base: ValidatedConnectorBase,
}

impl GoogleDriveConnector {
    /// Construit un adaptateur `Google Drive` validé selon la politique réseau configurée.
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] ou [`ConnectorError::ScopeDenied`]
    /// si les URLs sont invalides selon la politique réseau.
    pub fn new(config: ConnectorConfig) -> Result<Self, ConnectorError> {
        let base = ValidatedConnectorBase::new(ConnectorProvider::GoogleDrive, config)?;
        Ok(Self { base })
    }

    fn normalize_file(
        &self,
        grant: &ConnectorGrant,
        raw: RawDriveFile,
        fallback_url: &url::Url,
    ) -> DocumentMetadata {
        let (supported_content, unsupported_reason) =
            is_supported_content_mime(raw.mime_type.as_deref());
        let revision = raw.version.or(raw.head_revision_id);
        let byte_len = raw
            .size
            .as_deref()
            .and_then(|value| value.parse::<u64>().ok());
        let source_uri = Some(
            self.base
                .redact_uri(raw.web_view_link.as_deref(), fallback_url),
        );
        let mut capabilities = vec![ConnectorCapability::Read];
        if !grant.is_read_only()
            && raw
                .capabilities
                .as_ref()
                .and_then(|caps| caps.can_edit)
                .unwrap_or(true)
        {
            capabilities.push(ConnectorCapability::Write);
        }

        DocumentMetadata {
            provider: ConnectorProvider::GoogleDrive,
            account_id: grant.account_id().to_owned(),
            remote_id: raw.id,
            container_id: raw.drive_id,
            parent_ids: raw.parents.unwrap_or_default(),
            title: raw.name.unwrap_or_else(|| "untitled".to_owned()),
            mime_type: raw.mime_type,
            remote_revision_or_etag: revision,
            byte_len,
            modified_at: raw.modified_time,
            source_uri,
            capabilities,
            supported_content,
            unsupported_reason,
        }
    }

    async fn fetch_metadata(
        &self,
        grant: &ConnectorGrant,
        request: &DocumentTargetRequest,
    ) -> Result<(DocumentMetadata, url::Url), ConnectorError> {
        let mut url = self
            .base
            .endpoint_url(false, &format!("files/{}", request.document_id))?;
        url.query_pairs_mut()
            .append_pair("fields", DRIVE_FILE_FIELDS)
            .append_pair("supportsAllDrives", "true");
        let raw: RawDriveFile = self
            .base
            .get_json(grant, url.clone(), &[], &request.document_id)
            .await?;
        let meta = self.normalize_file(grant, raw, &url);
        ensure_item_in_scope(grant, &meta)?;
        Ok((meta, url))
    }
}

impl DocumentConnector for GoogleDriveConnector {
    fn provider(&self) -> ConnectorProvider {
        ConnectorProvider::GoogleDrive
    }

    fn list_documents<'a>(
        &'a self,
        grant: &'a ConnectorGrant,
        request: ListDocumentsRequest,
    ) -> BoxFuture<'a, Result<DocumentListPage, ConnectorError>> {
        Box::pin(async move {
            let observed_at_ms = self.base.validate_list(grant, &request)?;
            let mut url = self.base.endpoint_url(false, "files")?;
            let q = match request
                .query
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(term) => format!(
                    "'{}' in parents and trashed = false and name contains '{}'",
                    request.root_id.replace('\'', "\\'"),
                    term.replace('\'', "\\'")
                ),
                None => format!(
                    "'{}' in parents and trashed = false",
                    request.root_id.replace('\'', "\\'")
                ),
            };
            {
                let mut pairs = url.query_pairs_mut();
                pairs
                    .append_pair("q", &q)
                    .append_pair("pageSize", &request.page_size.to_string())
                    .append_pair("fields", DRIVE_LIST_FIELDS)
                    .append_pair("supportsAllDrives", "true")
                    .append_pair("includeItemsFromAllDrives", "true");
                if let Some(cursor) = &request.cursor {
                    pairs.append_pair("pageToken", cursor);
                }
            }

            let raw: RawDriveList = self
                .base
                .get_json(grant, url.clone(), &[], &request.root_id)
                .await?;
            let normalized: Vec<DocumentMetadata> = raw
                .files
                .into_iter()
                .map(|file| self.normalize_file(grant, file, &url))
                .collect();
            let (items, filtered_out_of_scope_count) = filter_items_in_scope(grant, normalized);
            let has_more = raw.next_page_token.is_some();

            Ok(DocumentListPage {
                items,
                next_cursor: raw.next_page_token,
                has_more,
                observed_at_ms,
                filtered_out_of_scope_count,
            })
        })
    }

    fn get_metadata<'a>(
        &'a self,
        grant: &'a ConnectorGrant,
        request: DocumentTargetRequest,
    ) -> BoxFuture<'a, Result<DocumentMetadata, ConnectorError>> {
        Box::pin(async move {
            let _ = self.base.validate_target(grant, &request)?;
            let (meta, _) = self.fetch_metadata(grant, &request).await?;
            Ok(meta)
        })
    }

    fn read_document<'a>(
        &'a self,
        grant: &'a ConnectorGrant,
        request: ReadDocumentRequest,
    ) -> BoxFuture<'a, Result<DocumentPayload, ConnectorError>> {
        Box::pin(async move {
            let retrieved_at_ms: TimestampMs = self.base.validate_read(grant, &request)?;
            let target_req = DocumentTargetRequest {
                root_id: request.root_id.clone(),
                document_id: request.document_id.clone(),
                container_id: request.container_id.clone(),
            };
            let (meta, meta_url) = self.fetch_metadata(grant, &target_req).await?;
            verify_expected_revision(
                request.expected_revision.as_deref(),
                meta.remote_revision_or_etag.as_deref(),
            )?;

            let download_url = match meta.mime_type.as_deref() {
                Some("application/vnd.google-apps.document") => {
                    let mut u = self
                        .base
                        .endpoint_url(false, &format!("files/{}/export", request.document_id))?;
                    u.query_pairs_mut().append_pair("mimeType", "text/plain");
                    u
                }
                Some("application/vnd.google-apps.spreadsheet") => {
                    let mut u = self
                        .base
                        .endpoint_url(false, &format!("files/{}/export", request.document_id))?;
                    u.query_pairs_mut().append_pair("mimeType", "text/csv");
                    u
                }
                _ => {
                    let mut u = self
                        .base
                        .endpoint_url(false, &format!("files/{}", request.document_id))?;
                    u.query_pairs_mut()
                        .append_pair("alt", "media")
                        .append_pair("supportsAllDrives", "true");
                    u
                }
            };

            let (bytes, sha256, _) = self
                .base
                .download_bounded(
                    grant,
                    download_url,
                    &[],
                    &request.document_id,
                    request.max_bytes,
                )
                .await?;

            let source_uri = meta
                .source_uri
                .clone()
                .unwrap_or_else(|| self.base.redact_uri(None, &meta_url));
            let consistency = if meta.remote_revision_or_etag.is_some() {
                CaptureConsistency::ImmutableVersionCoherent
            } else {
                CaptureConsistency::Unverified
            };
            let provenance = build_provenance(
                &meta,
                sha256,
                bytes.len(),
                retrieved_at_ms,
                source_uri,
                grant.auth_generation(),
                consistency,
            );
            let mut warnings = Vec::new();
            if !meta.supported_content {
                warnings.push(
                    meta.unsupported_reason
                        .clone()
                        .unwrap_or_else(|| "contenu binaire non parsable".to_owned()),
                );
            }
            Ok(build_payload(meta, provenance, bytes, warnings))
        })
    }

    fn write_document<'a>(
        &'a self,
        grant: &'a ConnectorGrant,
        request: WriteDocumentRequest,
    ) -> BoxFuture<'a, Result<WriteDocumentResult, ConnectorError>> {
        Box::pin(async move {
            let written_at_ms = self.base.validate_write(grant, &request)?;
            let (method, mut url) = match &request.target_id {
                Some(file_id) => (
                    reqwest::Method::PATCH,
                    self.base.endpoint_url(true, &format!("files/{file_id}"))?,
                ),
                None => (
                    reqwest::Method::POST,
                    self.base.endpoint_url(true, "files")?,
                ),
            };
            url.query_pairs_mut()
                .append_pair("uploadType", "media")
                .append_pair("supportsAllDrives", "true");

            let (resp_bytes, _) = self
                .base
                .dispatch_write(
                    grant,
                    &request,
                    WriteDispatch {
                        method,
                        url: url.clone(),
                        body_bytes: request.body.clone(),
                        content_type: &request.content_type,
                        extra_headers: &[],
                    },
                )
                .await?;

            let parsed: RawDriveWriteResponse =
                serde_json::from_slice(&resp_bytes).map_err(|_| {
                    ConnectorError::ContractViolation {
                        reason: "réponse JSON écriture Google Drive invalide".to_owned(),
                    }
                })?;
            let remote_id = parsed
                .id
                .or_else(|| request.target_id.clone())
                .ok_or_else(|| ConnectorError::ContractViolation {
                    reason: "identifiant absent de la réponse d'écriture Google Drive".to_owned(),
                })?;
            let rev = parsed.version.or(parsed.head_revision_id);
            let source_uri = self.base.redact_uri(parsed.web_view_link.as_deref(), &url);

            Ok(build_write_result(
                ConnectorProvider::GoogleDrive,
                grant,
                remote_id,
                rev,
                &request,
                written_at_ms,
                source_uri,
            ))
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDriveList {
    next_page_token: Option<String>,
    #[serde(default)]
    files: Vec<RawDriveFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDriveCapabilities {
    can_edit: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDriveFile {
    id: String,
    name: Option<String>,
    mime_type: Option<String>,
    parents: Option<Vec<String>>,
    modified_time: Option<String>,
    size: Option<String>,
    version: Option<String>,
    head_revision_id: Option<String>,
    web_view_link: Option<String>,
    drive_id: Option<String>,
    capabilities: Option<RawDriveCapabilities>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDriveWriteResponse {
    id: Option<String>,
    version: Option<String>,
    head_revision_id: Option<String>,
    web_view_link: Option<String>,
}
