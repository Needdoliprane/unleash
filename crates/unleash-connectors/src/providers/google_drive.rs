// SPDX-License-Identifier: Apache-2.0
//! Adaptateur `Google Drive` API v3 (`REQ-DOC-001`..`011`).

use reqwest::header::HeaderMap;
use serde::Deserialize;
use unleash_domain::{Sha256Digest, TimestampMs};

use crate::oauth::check_required_scopes;
use crate::policy::check_grant_liveness;
use crate::providers::{
    BoxFuture, ConnectorConfig, DocumentConnector, OidcIdentityProbeInput, ScopedEvidenceInputs,
    ValidatedConnectorBase, WriteDispatch, WriteResultParams, build_payload, build_provenance,
    build_write_result, combine_observed_scopes, ensure_item_in_root, filter_items_in_root,
    is_item_in_root, is_supported_content_mime, resolve_download_consistency, url_without_query,
    validate_text_payload_utf8, verify_expected_revision,
};
use crate::types::{
    ConnectorCapability, ConnectorError, ConnectorGrant, ConnectorProvider, DocumentChangesPage,
    DocumentListPage, DocumentMetadata, DocumentPayload, DocumentTargetRequest, ListChangesRequest,
    ListDocumentsRequest, PrincipalSubjectType, ProviderAccountObservation,
    ProviderPrincipalBinding, ReadDocumentRequest, WriteDocumentRequest, WriteDocumentResult,
};

const DRIVE_LIST_FIELDS: &str = "nextPageToken,files(id,name,mimeType,parents,modifiedTime,size,version,headRevisionId,webViewLink,driveId)";
const DRIVE_FILE_FIELDS: &str = "id,name,mimeType,parents,modifiedTime,size,version,headRevisionId,webViewLink,driveId,capabilities";
const DRIVE_CHANGES_FIELDS: &str = "nextPageToken,newStartPageToken,changes(fileId,removed,file(id,name,mimeType,parents,modifiedTime,size,version,headRevisionId,webViewLink,driveId,trashed))";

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

    /// Vérifie activement le compte Google Drive auprès de `/about` et d'une source d'identité
    /// `OIDC` attribuée (`userinfo` et/ou `id_token` vérifié) ainsi que la couverture complète des
    /// `required_scopes` (`SEC-004`, `R6`).
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] (`Unauthorized`, `AccessRevoked`, `AccessUnverified`,
    /// `ScopeDenied`, `AccountIdentityMismatch`, `TransportUnavailable`, `ContractViolation`).
    ///
    /// # Sûreté à l'annulation
    /// Lectures HTTP `GET` idempotentes sans effet externe.
    pub async fn verify_account(
        &self,
        grant: &ConnectorGrant,
        required_scopes: &[String],
        oidc_probe: &OidcIdentityProbeInput,
    ) -> Result<ProviderAccountObservation, ConnectorError> {
        check_grant_liveness(
            grant,
            ConnectorProvider::GoogleDrive,
            self.base.clock.now_ms(),
        )?;

        let mut about_url = self.base.endpoint_url(false, "about")?;
        about_url
            .query_pairs_mut()
            .append_pair("fields", "user(permissionId,emailAddress,displayName)");
        let (about, about_headers): (RawDriveAbout, HeaderMap) = self
            .base
            .get_json_with_headers(grant, about_url, &[], "about", false)
            .await?;

        let (binding, ui_scopes_vec, ui_scope_str, ui_headers): (
            ProviderPrincipalBinding,
            Option<Vec<String>>,
            Option<String>,
            Option<HeaderMap>,
        ) = if let Some(userinfo_url_raw) = oidc_probe.userinfo_endpoint.as_deref() {
            let userinfo_url = self.base.security_policy.validate_url(userinfo_url_raw)?;
            let (ui, ui_headers): (RawDriveUserInfo, HeaderMap) = self
                .base
                .get_json_with_headers(grant, userinfo_url, &[], "userinfo", false)
                .await?;
            let sub = ui
                .sub
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ConnectorError::ContractViolation {
                    reason: "claim Google userinfo 'sub' absent ou vide".to_owned(),
                })?;
            let issuer = ui
                .iss
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .or_else(|| oidc_probe.expected_issuer.clone())
                .or_else(|| {
                    oidc_probe
                        .verified_oidc_identity
                        .as_ref()
                        .map(|id| id.issuer.clone())
                })
                .unwrap_or_else(|| "https://accounts.google.com".to_owned());
            let ui_binding = ProviderPrincipalBinding::new(
                ConnectorProvider::GoogleDrive,
                issuer,
                PrincipalSubjectType::User,
                sub,
                None,
            )?;
            if let Some(ref verified) = oidc_probe.verified_oidc_identity {
                verified.binding.verify_matches(&ui_binding)?;
            }
            (ui_binding, ui.scopes, ui.scope, Some(ui_headers))
        } else if let Some(ref verified) = oidc_probe.verified_oidc_identity {
            (verified.binding.clone(), None, None, None)
        } else {
            return Err(ConnectorError::AccessUnverified {
                reason: "aucune source d'identité OIDC vérifiable (userinfo ou id_token) pour Google Drive".to_owned(),
            });
        };

        let _ = &about.user;
        let raw_scopes = combine_observed_scopes(ScopedEvidenceInputs {
            primary_vec: ui_scopes_vec,
            primary_str: ui_scope_str,
            primary_headers: ui_headers.as_ref(),
            api_vec: about.scopes,
            api_str: about.scope,
            api_headers: &about_headers,
            token_fallback: &oidc_probe.token_observed_scopes,
        });
        let observed_scopes =
            check_required_scopes(ConnectorProvider::GoogleDrive, required_scopes, &raw_scopes)?;
        let digest = binding.binding_digest.as_prefixed_str();
        Ok(ProviderAccountObservation {
            binding,
            observed_scopes,
            proof_summary: format!("google_drive:about+oidc:{digest}"),
        })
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
        let clean_fallback = url_without_query(fallback_url);
        let source_uri = Some(
            self.base
                .redact_uri(raw.web_view_link.as_deref(), &clean_fallback),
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
            .get_json(grant, url.clone(), &[], &request.document_id, false)
            .await?;
        let meta = self.normalize_file(grant, raw, &url);
        ensure_item_in_root(
            grant,
            &request.root_id,
            request.container_id.as_deref(),
            &meta,
        )?;
        Ok((meta, url))
    }

    fn build_download_url(
        &self,
        document_id: &str,
        mime_type: Option<&str>,
    ) -> Result<url::Url, ConnectorError> {
        match mime_type {
            Some(
                "application/vnd.google-apps.document" | "application/vnd.google-apps.presentation",
            ) => {
                let mut u = self
                    .base
                    .endpoint_url(false, &format!("files/{document_id}/export"))?;
                u.query_pairs_mut().append_pair("mimeType", "text/plain");
                Ok(u)
            }
            Some("application/vnd.google-apps.spreadsheet") => {
                let mut u = self
                    .base
                    .endpoint_url(false, &format!("files/{document_id}/export"))?;
                u.query_pairs_mut().append_pair("mimeType", "text/csv");
                Ok(u)
            }
            _ => {
                let mut u = self
                    .base
                    .endpoint_url(false, &format!("files/{document_id}"))?;
                u.query_pairs_mut()
                    .append_pair("alt", "media")
                    .append_pair("supportsAllDrives", "true");
                Ok(u)
            }
        }
    }

    fn normalize_changes_batch(
        &self,
        grant: &ConnectorGrant,
        root_id: &str,
        raw_changes: Vec<RawDriveChange>,
        fallback_url: &url::Url,
    ) -> (Vec<DocumentMetadata>, Vec<String>, usize) {
        let mut changes = Vec::new();
        let mut tombstones = Vec::new();
        let mut filtered = 0_usize;

        for change in raw_changes {
            if change.removed.unwrap_or(false) {
                if let Some(file) = change.file {
                    let meta = self.normalize_file(grant, file, fallback_url);
                    if is_item_in_root(grant, root_id, &meta.remote_id, &meta.parent_ids) {
                        tombstones.push(meta.remote_id);
                    } else {
                        filtered = filtered.saturating_add(1);
                    }
                } else if let Some(file_id) = change.file_id.filter(|s| !s.trim().is_empty()) {
                    tombstones.push(file_id);
                }
                continue;
            }
            if let Some(file) = change.file {
                let trashed = file.trashed.unwrap_or(false);
                let meta = self.normalize_file(grant, file, fallback_url);
                if !is_item_in_root(grant, root_id, &meta.remote_id, &meta.parent_ids) {
                    filtered = filtered.saturating_add(1);
                } else if trashed {
                    tombstones.push(meta.remote_id);
                } else {
                    changes.push(meta);
                }
            } else if let Some(file_id) = change.file_id.filter(|s| !s.trim().is_empty()) {
                tombstones.push(file_id);
            }
        }

        (changes, tombstones, filtered)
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
            let escaped_root = escape_drive_query_literal(&request.root_id);
            let q = match request
                .query
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(term) => format!(
                    "'{escaped_root}' in parents and trashed = false and name contains '{}'",
                    escape_drive_query_literal(term)
                ),
                None => format!("'{escaped_root}' in parents and trashed = false"),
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
                .get_json(
                    grant,
                    url.clone(),
                    &[],
                    &request.root_id,
                    request.cursor.is_some(),
                )
                .await?;
            let normalized: Vec<DocumentMetadata> = raw
                .files
                .into_iter()
                .map(|file| self.normalize_file(grant, file, &url))
                .collect();
            let (items, filtered_out_of_scope_count) =
                filter_items_in_root(grant, &request.root_id, normalized);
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

    fn list_changes<'a>(
        &'a self,
        grant: &'a ConnectorGrant,
        request: ListChangesRequest,
    ) -> BoxFuture<'a, Result<DocumentChangesPage, ConnectorError>> {
        Box::pin(async move {
            let observed_at_ms = self.base.validate_changes(grant, &request)?;
            let Some(page_token) = &request.cursor else {
                let mut url = self.base.endpoint_url(false, "changes/startPageToken")?;
                url.query_pairs_mut()
                    .append_pair("supportsAllDrives", "true");
                let start: RawDriveStartPageToken = self
                    .base
                    .get_json(grant, url, &[], &request.root_id, false)
                    .await?;
                if start.start_page_token.trim().is_empty() {
                    return Err(ConnectorError::ContractViolation {
                        reason: "startPageToken Google Drive vide".to_owned(),
                    });
                }
                return Ok(DocumentChangesPage {
                    changes: Vec::new(),
                    tombstones: Vec::new(),
                    next_cursor: Some(start.start_page_token),
                    has_more: false,
                    observed_at_ms,
                    filtered_out_of_scope_count: 0,
                });
            };

            let mut url = self.base.endpoint_url(false, "changes")?;
            url.query_pairs_mut()
                .append_pair("pageToken", page_token)
                .append_pair("pageSize", &request.page_size.to_string())
                .append_pair("fields", DRIVE_CHANGES_FIELDS)
                .append_pair("supportsAllDrives", "true")
                .append_pair("includeItemsFromAllDrives", "true");

            let raw: RawDriveChangesList = self
                .base
                .get_json(grant, url.clone(), &[], &request.root_id, true)
                .await?;
            let (changes, tombstones, filtered_out_of_scope_count) =
                self.normalize_changes_batch(grant, &request.root_id, raw.changes, &url);
            let has_more = raw.next_page_token.is_some();
            let next_cursor = raw.next_page_token.or(raw.new_start_page_token);

            Ok(DocumentChangesPage {
                changes,
                tombstones,
                next_cursor,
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
            if !meta.supported_content {
                return Err(ConnectorError::UnsupportedFormat {
                    reason: meta
                        .unsupported_reason
                        .clone()
                        .unwrap_or_else(|| "contenu binaire non pris en charge".to_owned()),
                });
            }
            verify_expected_revision(
                request.expected_revision.as_deref(),
                meta.remote_revision_or_etag.as_deref(),
            )?;

            let download_url =
                self.build_download_url(&request.document_id, meta.mime_type.as_deref())?;
            let (bytes, sha256, download_headers) = self
                .base
                .download_bounded(
                    grant,
                    download_url,
                    &[],
                    &request.document_id,
                    request.max_bytes,
                )
                .await?;
            validate_text_payload_utf8(meta.mime_type.as_deref(), &bytes)?;

            let mut warnings = Vec::new();
            let consistency = resolve_download_consistency(
                &meta,
                &download_headers,
                request.expected_revision.as_deref(),
                &mut warnings,
            )?;

            let clean_meta_fallback = url_without_query(&meta_url);
            let source_uri = meta
                .source_uri
                .clone()
                .unwrap_or_else(|| self.base.redact_uri(None, &clean_meta_fallback));
            let provenance = build_provenance(
                &meta,
                grant,
                sha256,
                bytes.len(),
                retrieved_at_ms,
                source_uri,
                consistency,
            );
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
            if let Some(target_id) = &request.target_id {
                let target_req = DocumentTargetRequest {
                    root_id: request.root_id.clone(),
                    document_id: target_id.clone(),
                    container_id: request.container_id.clone(),
                };
                let _ = self.fetch_metadata(grant, &target_req).await?;
            }

            let operation = if request.target_id.is_some() {
                "write_update"
            } else {
                "write_create"
            };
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

            let content_sha256 = Sha256Digest::from_bytes(&request.body);
            let byte_len = request.body.len();
            let WriteDocumentRequest {
                root_id,
                target_id,
                content_type,
                body,
                expected_revision,
                idempotency_key,
                ..
            } = request;

            let resource_hint = target_id.as_deref().unwrap_or(root_id.as_str());
            let (resp_bytes, _) = self
                .base
                .dispatch_write(
                    grant,
                    WriteDispatch {
                        method,
                        url: url.clone(),
                        body_bytes: body,
                        content_type: &content_type,
                        operation,
                        resource_hint,
                        idempotency_key: &idempotency_key,
                        expected_revision: expected_revision.as_deref(),
                        extra_headers: &[],
                    },
                )
                .await?;

            let parsed: RawDriveWriteResponse =
                serde_json::from_slice(&resp_bytes).map_err(|_| {
                    ConnectorError::OutcomeUnknown {
                        operation: operation.to_owned(),
                        reason: "réponse JSON écriture Google Drive illisible après dispatch"
                            .to_owned(),
                    }
                })?;
            let remote_id = parsed
                .id
                .filter(|id| !id.trim().is_empty())
                .or(target_id)
                .ok_or_else(|| ConnectorError::OutcomeUnknown {
                    operation: operation.to_owned(),
                    reason:
                        "identifiant absent de la réponse d'écriture Google Drive après dispatch"
                            .to_owned(),
                })?;
            let rev = parsed.version.or(parsed.head_revision_id);
            let clean_fallback = url_without_query(&url);
            let source_uri = self
                .base
                .redact_uri(parsed.web_view_link.as_deref(), &clean_fallback);

            Ok(build_write_result(
                ConnectorProvider::GoogleDrive,
                grant,
                WriteResultParams {
                    remote_id,
                    remote_revision_or_etag: rev,
                    content_sha256,
                    byte_len,
                    written_at_ms,
                    source_uri,
                    idempotency_key,
                },
            ))
        })
    }
}

fn escape_drive_query_literal(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('\'', "\\'")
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
struct RawDriveStartPageToken {
    start_page_token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDriveChangesList {
    next_page_token: Option<String>,
    new_start_page_token: Option<String>,
    #[serde(default)]
    changes: Vec<RawDriveChange>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDriveChange {
    file_id: Option<String>,
    removed: Option<bool>,
    file: Option<RawDriveFile>,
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
    trashed: Option<bool>,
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

#[derive(Deserialize)]
struct RawDriveAbout {
    user: Option<serde_json::Value>,
    scopes: Option<Vec<String>>,
    scope: Option<String>,
}

#[derive(Deserialize)]
struct RawDriveUserInfo {
    sub: Option<String>,
    iss: Option<String>,
    scopes: Option<Vec<String>>,
    scope: Option<String>,
}
