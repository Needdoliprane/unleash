// SPDX-License-Identifier: Apache-2.0
//! Adaptateur Microsoft `OneDrive` via Microsoft Graph v1.0 (`REQ-DOC-001`..`011`).

use serde::Deserialize;
use unleash_domain::TimestampMs;
use url::Url;

use crate::policy::validate_remote_id;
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

/// Adaptateur du connecteur documentaire `OneDrive` (Microsoft Graph v1.0).
#[derive(Debug, Clone)]
pub struct OneDriveConnector {
    base: ValidatedConnectorBase,
}

impl OneDriveConnector {
    /// Construit un adaptateur `OneDrive` validé selon la politique réseau configurée.
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] ou [`ConnectorError::ScopeDenied`]
    /// si les URLs sont invalides selon la politique réseau.
    pub fn new(config: ConnectorConfig) -> Result<Self, ConnectorError> {
        let base = ValidatedConnectorBase::new(ConnectorProvider::OneDrive, config)?;
        Ok(Self { base })
    }

    fn drive_prefix(container_id: Option<&str>) -> String {
        match container_id {
            Some(drive_id) => format!("drives/{drive_id}"),
            None => "me/drive".to_owned(),
        }
    }

    fn normalize_item(
        &self,
        grant: &ConnectorGrant,
        raw: RawGraphItem,
        fallback_url: &Url,
    ) -> DocumentMetadata {
        let mime_type = raw.file.as_ref().and_then(|file| file.mime_type.clone());
        let (supported_content, unsupported_reason) =
            is_supported_content_mime(mime_type.as_deref());
        let (container_id, parent_ids) = match raw.parent_reference {
            Some(parent) => (
                parent.drive_id,
                parent.id.into_iter().collect::<Vec<String>>(),
            ),
            None => (None, Vec::new()),
        };
        let source_uri = Some(self.base.redact_uri(raw.web_url.as_deref(), fallback_url));
        let mut capabilities = vec![ConnectorCapability::Read];
        if !grant.is_read_only() {
            capabilities.push(ConnectorCapability::Write);
        }

        DocumentMetadata {
            provider: ConnectorProvider::OneDrive,
            account_id: grant.account_id().to_owned(),
            remote_id: raw.id,
            container_id,
            parent_ids,
            title: raw.name.unwrap_or_else(|| "untitled".to_owned()),
            mime_type,
            remote_revision_or_etag: raw.e_tag,
            byte_len: raw.size,
            modified_at: raw.last_modified_date_time,
            source_uri,
            capabilities,
            supported_content,
            unsupported_reason,
        }
    }

    fn validate_cursor_url(&self, cursor: &str) -> Result<Url, ConnectorError> {
        let parsed = self.base.security_policy.validate_url(cursor)?;
        if parsed.scheme() != self.base.base_url.scheme()
            || parsed.host_str() != self.base.base_url.host_str()
            || parsed.port() != self.base.base_url.port()
        {
            return Err(ConnectorError::ScopeDenied {
                reason: "nextLink OneDrive hors origine configurée".to_owned(),
            });
        }
        Ok(parsed)
    }

    async fn fetch_metadata(
        &self,
        grant: &ConnectorGrant,
        request: &DocumentTargetRequest,
    ) -> Result<(DocumentMetadata, Url), ConnectorError> {
        let prefix = Self::drive_prefix(request.container_id.as_deref());
        let url = self
            .base
            .endpoint_url(false, &format!("{prefix}/items/{}", request.document_id))?;
        let raw: RawGraphItem = self
            .base
            .get_json(grant, url.clone(), &[], &request.document_id)
            .await?;
        let meta = self.normalize_item(grant, raw, &url);
        ensure_item_in_scope(grant, &meta)?;
        Ok((meta, url))
    }
}

impl DocumentConnector for OneDriveConnector {
    fn provider(&self) -> ConnectorProvider {
        ConnectorProvider::OneDrive
    }

    fn list_documents<'a>(
        &'a self,
        grant: &'a ConnectorGrant,
        request: ListDocumentsRequest,
    ) -> BoxFuture<'a, Result<DocumentListPage, ConnectorError>> {
        Box::pin(async move {
            let observed_at_ms = self.base.validate_list(grant, &request)?;
            let url = if let Some(cursor) = &request.cursor {
                if cursor.starts_with("http://") || cursor.starts_with("https://") {
                    self.validate_cursor_url(cursor)?
                } else {
                    let prefix = Self::drive_prefix(request.container_id.as_deref());
                    let mut u = self.base.endpoint_url(
                        false,
                        &format!("{prefix}/items/{}/children", request.root_id),
                    )?;
                    u.query_pairs_mut().append_pair("$skiptoken", cursor);
                    u
                }
            } else {
                let prefix = Self::drive_prefix(request.container_id.as_deref());
                self.base.endpoint_url(
                    false,
                    &format!("{prefix}/items/{}/children", request.root_id),
                )?
            };

            let raw: RawGraphList = self
                .base
                .get_json(grant, url.clone(), &[], &request.root_id)
                .await?;
            let normalized: Vec<DocumentMetadata> = raw
                .value
                .into_iter()
                .map(|item| self.normalize_item(grant, item, &url))
                .collect();
            let (items, filtered_out_of_scope_count) = filter_items_in_scope(grant, normalized);
            let has_more = raw.next_link.is_some();

            Ok(DocumentListPage {
                items,
                next_cursor: raw.next_link,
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

            let prefix = Self::drive_prefix(request.container_id.as_deref());
            let content_url = self.base.endpoint_url(
                false,
                &format!("{prefix}/items/{}/content", request.document_id),
            )?;

            let (bytes, sha256, _) = self
                .base
                .download_bounded(
                    grant,
                    content_url,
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
            let prefix = Self::drive_prefix(request.container_id.as_deref());
            let rel_path = if let Some(item_id) = &request.target_id {
                format!("{prefix}/items/{item_id}/content")
            } else {
                let filename = request
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .ok_or_else(|| ConnectorError::InvalidConfiguration {
                        reason: "titre/nom de fichier requis pour création OneDrive".to_owned(),
                    })?;
                validate_remote_id(filename)?;
                format!("{prefix}/items/{}:/{filename}:/content", request.root_id)
            };
            let url = self.base.endpoint_url(false, &rel_path)?;

            let (resp_bytes, _) = self
                .base
                .dispatch_write(
                    grant,
                    &request,
                    WriteDispatch {
                        method: reqwest::Method::PUT,
                        url: url.clone(),
                        body_bytes: request.body.clone(),
                        content_type: &request.content_type,
                        extra_headers: &[],
                    },
                )
                .await?;

            let parsed: RawGraphWriteResponse =
                serde_json::from_slice(&resp_bytes).map_err(|_| {
                    ConnectorError::ContractViolation {
                        reason: "réponse JSON écriture OneDrive invalide".to_owned(),
                    }
                })?;
            let remote_id = parsed
                .id
                .or_else(|| request.target_id.clone())
                .ok_or_else(|| ConnectorError::ContractViolation {
                    reason: "identifiant absent de la réponse d'écriture OneDrive".to_owned(),
                })?;
            let source_uri = self.base.redact_uri(parsed.web_url.as_deref(), &url);

            Ok(build_write_result(
                ConnectorProvider::OneDrive,
                grant,
                remote_id,
                parsed.e_tag,
                &request,
                written_at_ms,
                source_uri,
            ))
        })
    }
}

#[derive(Deserialize)]
struct RawGraphList {
    #[serde(default)]
    value: Vec<RawGraphItem>,
    #[serde(rename = "@odata.nextLink")]
    next_link: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGraphItem {
    id: String,
    name: Option<String>,
    size: Option<u64>,
    e_tag: Option<String>,
    web_url: Option<String>,
    last_modified_date_time: Option<String>,
    file: Option<RawGraphFileFacet>,
    parent_reference: Option<RawGraphParentRef>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGraphFileFacet {
    mime_type: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGraphParentRef {
    drive_id: Option<String>,
    id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGraphWriteResponse {
    id: Option<String>,
    e_tag: Option<String>,
    web_url: Option<String>,
}
