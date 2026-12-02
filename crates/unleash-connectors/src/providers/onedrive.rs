// SPDX-License-Identifier: Apache-2.0
//! Adaptateur Microsoft `OneDrive` via Microsoft Graph v1.0 (`REQ-DOC-001`..`011`).

use reqwest::header::HeaderMap;
use serde::Deserialize;
use unleash_domain::{Sha256Digest, TimestampMs};
use url::Url;

use crate::oauth::check_required_scopes;
use crate::policy::{check_grant_liveness, validate_remote_id};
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

    /// Vérifie activement le compte Microsoft `OneDrive` via Microsoft Graph (`/me`) et la source
    /// d'identité `OIDC` (`userinfo` et/ou `id_token` validé avec `tid`+`oid`) ainsi que la
    /// couverture complète de `required_scopes` (`SEC-004`, `R6`).
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] (`Unauthorized`, `AccessRevoked`, `AccessUnverified`,
    /// `ScopeDenied`, `AccountIdentityMismatch`, `TransportUnavailable`, `ContractViolation`).
    ///
    /// # Sûreté à l'annulation
    /// Lectures HTTP `GET` idempotentes sans effet externe.
    #[expect(
        clippy::too_many_lines,
        reason = "Vérification séquentielle Graph /me + OIDC userinfo/id_token + contrôle scopes"
    )]
    pub async fn verify_account(
        &self,
        grant: &ConnectorGrant,
        required_scopes: &[String],
        oidc_probe: &OidcIdentityProbeInput,
    ) -> Result<ProviderAccountObservation, ConnectorError> {
        check_grant_liveness(grant, ConnectorProvider::OneDrive, self.base.clock.now_ms())?;

        let mut me_url = self.base.endpoint_url(false, "me")?;
        me_url
            .query_pairs_mut()
            .append_pair("$select", "id,userPrincipalName");
        let (me, me_headers): (RawGraphMe, HeaderMap) = self
            .base
            .get_json_with_headers(grant, me_url, &[], "me", false)
            .await?;
        let me_id = me.id.trim().to_owned();
        if me_id.is_empty() {
            return Err(ConnectorError::ContractViolation {
                reason: "champ Microsoft Graph '/me.id' absent ou vide".to_owned(),
            });
        }
        let me_object_id = me.oid.filter(|s| !s.trim().is_empty());
        let me_tenant_id = me.tid.or(me.tenant_id).filter(|s| !s.trim().is_empty());

        let (binding, ui_scopes_vec, ui_scope_str, ui_headers): (
            ProviderPrincipalBinding,
            Option<Vec<String>>,
            Option<String>,
            Option<HeaderMap>,
        ) = if let Some(userinfo_url_raw) = oidc_probe.userinfo_endpoint.as_deref() {
            let userinfo_url = self.base.security_policy.validate_url(userinfo_url_raw)?;
            let (ui, ui_headers): (RawMicrosoftUserInfo, HeaderMap) = self
                .base
                .get_json_with_headers(grant, userinfo_url, &[], "userinfo", false)
                .await?;
            let oid = ui
                .oid
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or(me_object_id.as_deref())
                .or_else(|| ui.sub.as_deref().map(str::trim).filter(|s| !s.is_empty()))
                .ok_or_else(|| ConnectorError::ContractViolation {
                    reason: "identifiant Microsoft OIDC ('oid'/'sub') absent de userinfo"
                        .to_owned(),
                })?
                .to_owned();
            if oid != me_id && me_object_id.as_deref().is_none_or(|m| m != oid) {
                return Err(ConnectorError::AccountIdentityMismatch {
                    expected: me_id,
                    observed: oid,
                });
            }
            let tid = ui
                .tid
                .or(ui.tenant_id)
                .or_else(|| me_tenant_id.clone())
                .or_else(|| {
                    oidc_probe
                        .verified_oidc_identity
                        .as_ref()
                        .and_then(|id| id.tenant_id.clone())
                })
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ConnectorError::AccessUnverified {
                    reason: "identifiant de tenant Microsoft ('tid') absent pour lier OneDrive"
                        .to_owned(),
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
                .unwrap_or_else(|| format!("https://login.microsoftonline.com/{tid}/v2.0"));
            let ui_binding = ProviderPrincipalBinding::new(
                ConnectorProvider::OneDrive,
                issuer,
                PrincipalSubjectType::User,
                oid,
                Some(tid),
            )?;
            if let Some(ref verified) = oidc_probe.verified_oidc_identity {
                verified.binding.verify_matches(&ui_binding)?;
            }
            (ui_binding, ui.scopes, ui.scope, Some(ui_headers))
        } else if let Some(ref verified) = oidc_probe.verified_oidc_identity {
            let expected_subject = me_object_id.as_deref().unwrap_or(&me_id);
            if expected_subject != verified.subject {
                return Err(ConnectorError::AccountIdentityMismatch {
                    expected: verified.subject.clone(),
                    observed: expected_subject.to_owned(),
                });
            }
            (verified.binding.clone(), None, None, None)
        } else if let Some(tid) = me_tenant_id {
            let subject_id = me_object_id.unwrap_or(me_id);
            let issuer = me
                .iss
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .or_else(|| oidc_probe.expected_issuer.clone())
                .unwrap_or_else(|| format!("https://login.microsoftonline.com/{tid}/v2.0"));
            let me_binding = ProviderPrincipalBinding::new(
                ConnectorProvider::OneDrive,
                issuer,
                PrincipalSubjectType::User,
                subject_id,
                Some(tid),
            )?;
            (me_binding, None, None, None)
        } else {
            return Err(ConnectorError::AccessUnverified {
                reason: "aucune source d'identité OIDC vérifiable (userinfo, id_token ou tid) pour OneDrive".to_owned(),
            });
        };

        let raw_scopes = combine_observed_scopes(ScopedEvidenceInputs {
            primary_vec: ui_scopes_vec,
            primary_str: ui_scope_str,
            primary_headers: ui_headers.as_ref(),
            api_vec: me.scopes,
            api_str: me.scope,
            api_headers: &me_headers,
            token_fallback: &oidc_probe.token_observed_scopes,
        });
        let observed_scopes =
            check_required_scopes(ConnectorProvider::OneDrive, required_scopes, &raw_scopes)?;
        let digest = binding.binding_digest.as_prefixed_str();
        Ok(ProviderAccountObservation {
            binding,
            observed_scopes,
            proof_summary: format!("onedrive:me+oidc:{digest}"),
        })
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
        let clean_fallback = url_without_query(fallback_url);
        let source_uri = Some(
            self.base
                .redact_uri(raw.web_url.as_deref(), &clean_fallback),
        );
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
        let base_path = self.base.base_url.path().trim_end_matches('/');
        let path_matches =
            parsed.path() == base_path || parsed.path().starts_with(&format!("{base_path}/"));
        if parsed.scheme() != self.base.base_url.scheme()
            || parsed.host_str() != self.base.base_url.host_str()
            || parsed.port() != self.base.base_url.port()
            || !path_matches
        {
            return Err(ConnectorError::ScopeDenied {
                reason: "nextLink OneDrive hors origine ou préfixe API configuré".to_owned(),
            });
        }
        Ok(parsed)
    }

    fn build_list_url(&self, request: &ListDocumentsRequest) -> Result<Url, ConnectorError> {
        if let Some(cursor) = &request.cursor
            && (cursor.starts_with("http://") || cursor.starts_with("https://"))
        {
            return self.validate_cursor_url(cursor);
        }
        let prefix = Self::drive_prefix(request.container_id.as_deref());
        let mut url = if let Some(term) = request
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut u = self
                .base
                .endpoint_url(false, &format!("{prefix}/items/{}", request.root_id))?;
            let segment = format!("search(q='{}')", term.replace('\'', "''"));
            u.path_segments_mut()
                .map_err(|()| ConnectorError::InvalidConfiguration {
                    reason: "URL de recherche OneDrive invalide".to_owned(),
                })?
                .push(&segment);
            u
        } else {
            self.base.endpoint_url(
                false,
                &format!("{prefix}/items/{}/children", request.root_id),
            )?
        };
        if let Some(cursor) = &request.cursor {
            url.query_pairs_mut().append_pair("$skiptoken", cursor);
        }
        Ok(url)
    }

    fn build_delta_url(&self, request: &ListChangesRequest) -> Result<Url, ConnectorError> {
        if let Some(cursor) = &request.cursor
            && (cursor.starts_with("http://") || cursor.starts_with("https://"))
        {
            return self.validate_cursor_url(cursor);
        }
        let prefix = Self::drive_prefix(request.container_id.as_deref());
        let mut url = self
            .base
            .endpoint_url(false, &format!("{prefix}/items/{}/delta", request.root_id))?;
        if let Some(cursor) = &request.cursor {
            url.query_pairs_mut().append_pair("token", cursor);
        }
        Ok(url)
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
            .get_json(grant, url.clone(), &[], &request.document_id, false)
            .await?;
        let meta = self.normalize_item(grant, raw, &url);
        ensure_item_in_root(
            grant,
            &request.root_id,
            request.container_id.as_deref(),
            &meta,
        )?;
        Ok((meta, url))
    }

    fn partition_delta_items(
        &self,
        grant: &ConnectorGrant,
        root_id: &str,
        raw_items: Vec<RawGraphItem>,
        fallback_url: &Url,
    ) -> (Vec<DocumentMetadata>, Vec<String>, usize) {
        let mut changes = Vec::new();
        let mut tombstones = Vec::new();
        let mut filtered = 0_usize;

        for raw in raw_items {
            let is_removed = raw.deleted.is_some();
            if is_removed {
                let parent_ids: Vec<String> = raw
                    .parent_reference
                    .as_ref()
                    .and_then(|p| p.id.clone())
                    .into_iter()
                    .collect();
                if parent_ids.is_empty() || is_item_in_root(grant, root_id, &raw.id, &parent_ids) {
                    tombstones.push(raw.id);
                } else {
                    filtered = filtered.saturating_add(1);
                }
                continue;
            }
            let meta = self.normalize_item(grant, raw, fallback_url);
            if is_item_in_root(grant, root_id, &meta.remote_id, &meta.parent_ids) {
                changes.push(meta);
            } else {
                filtered = filtered.saturating_add(1);
            }
        }

        (changes, tombstones, filtered)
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
            let url = self.build_list_url(&request)?;

            let raw: RawGraphList = self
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
                .value
                .into_iter()
                .map(|item| self.normalize_item(grant, item, &url))
                .collect();
            let (items, filtered_out_of_scope_count) =
                filter_items_in_root(grant, &request.root_id, normalized);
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

    fn list_changes<'a>(
        &'a self,
        grant: &'a ConnectorGrant,
        request: ListChangesRequest,
    ) -> BoxFuture<'a, Result<DocumentChangesPage, ConnectorError>> {
        Box::pin(async move {
            let observed_at_ms = self.base.validate_changes(grant, &request)?;
            let url = self.build_delta_url(&request)?;

            let raw: RawGraphDeltaList = self
                .base
                .get_json(
                    grant,
                    url.clone(),
                    &[],
                    &request.root_id,
                    request.cursor.is_some(),
                )
                .await?;
            let (changes, tombstones, filtered_out_of_scope_count) =
                self.partition_delta_items(grant, &request.root_id, raw.value, &url);
            let has_more = raw.next_link.is_some();
            let next_cursor = raw.next_link.or(raw.delta_link);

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

            let prefix = Self::drive_prefix(request.container_id.as_deref());
            let content_url = self.base.endpoint_url(
                false,
                &format!("{prefix}/items/{}/content", request.document_id),
            )?;

            let (bytes, sha256, download_headers) = self
                .base
                .download_bounded(
                    grant,
                    content_url,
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
                        method: reqwest::Method::PUT,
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

            let parsed: RawGraphWriteResponse =
                serde_json::from_slice(&resp_bytes).map_err(|_| {
                    ConnectorError::OutcomeUnknown {
                        operation: operation.to_owned(),
                        reason: "réponse JSON écriture OneDrive illisible après dispatch"
                            .to_owned(),
                    }
                })?;
            let remote_id = parsed
                .id
                .filter(|id| !id.trim().is_empty())
                .or(target_id)
                .ok_or_else(|| ConnectorError::OutcomeUnknown {
                    operation: operation.to_owned(),
                    reason: "identifiant absent de la réponse d'écriture OneDrive après dispatch"
                        .to_owned(),
                })?;
            let clean_fallback = url_without_query(&url);
            let source_uri = self
                .base
                .redact_uri(parsed.web_url.as_deref(), &clean_fallback);

            Ok(build_write_result(
                ConnectorProvider::OneDrive,
                grant,
                WriteResultParams {
                    remote_id,
                    remote_revision_or_etag: parsed.e_tag,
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

#[derive(Deserialize)]
struct RawGraphList {
    #[serde(default)]
    value: Vec<RawGraphItem>,
    #[serde(rename = "@odata.nextLink")]
    next_link: Option<String>,
}

#[derive(Deserialize)]
struct RawGraphDeltaList {
    #[serde(default)]
    value: Vec<RawGraphItem>,
    #[serde(rename = "@odata.nextLink")]
    next_link: Option<String>,
    #[serde(rename = "@odata.deltaLink")]
    delta_link: Option<String>,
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
    #[serde(rename = "@removed")]
    deleted: Option<serde_json::Value>,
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGraphMe {
    id: String,
    oid: Option<String>,
    tid: Option<String>,
    tenant_id: Option<String>,
    iss: Option<String>,
    scopes: Option<Vec<String>>,
    scope: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawMicrosoftUserInfo {
    sub: Option<String>,
    oid: Option<String>,
    tid: Option<String>,
    tenant_id: Option<String>,
    iss: Option<String>,
    scopes: Option<Vec<String>>,
    scope: Option<String>,
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::oauth::ValidatedOidcIdentity;
    use crate::providers::SystemConnectorClock;
    use crate::types::ConnectorSecret;

    #[tokio::test]
    async fn verify_account_uses_verified_oidc_issuer_when_userinfo_omits_iss() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0_u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(buf.get(..n).unwrap_or(&[]));
                let target = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let body = if target.starts_with("/graph/v1.0/me") {
                    json!({
                        "id": "oid-gov-1",
                        "oid": "oid-gov-1",
                        "tid": "tid-gov-1",
                        "scope": "Files.Read"
                    })
                } else {
                    json!({
                        "sub": "sub-gov-1",
                        "oid": "oid-gov-1",
                        "tid": "tid-gov-1",
                        "scope": "Files.Read"
                    })
                };
                let payload = serde_json::to_vec(&body).unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.write_all(&payload).await;
                let _ = sock.shutdown().await;
            }
        });

        let cfg = ConnectorConfig {
            base_url: format!("{base}/graph/v1.0"),
            upload_base_url: None,
            security_policy: crate::EndpointSecurityPolicy::LoopbackHttpForTest,
            timeouts: crate::HttpTimeouts::default(),
            clock: Arc::new(SystemConnectorClock),
            notion_version: "2022-06-28".to_owned(),
        };
        let connector = OneDriveConnector::new(cfg).unwrap();
        let required = vec!["Files.Read".to_owned()];
        let grant = ConnectorGrant::new(
            "acc-od-gov",
            ConnectorProvider::OneDrive,
            required.iter().cloned().collect(),
            BTreeSet::new(),
            true,
            ConnectorSecret::new("tok-od-gov"),
        )
        .unwrap();
        let gov_issuer = "https://login.microsoftonline.us/tid-gov-1/v2.0".to_owned();
        let oidc_binding = ProviderPrincipalBinding::new(
            ConnectorProvider::OneDrive,
            gov_issuer.clone(),
            PrincipalSubjectType::User,
            "oid-gov-1",
            Some("tid-gov-1".to_owned()),
        )
        .unwrap();
        let probe = OidcIdentityProbeInput {
            userinfo_endpoint: Some(format!("{base}/oidc/userinfo")),
            expected_issuer: None,
            verified_oidc_identity: Some(ValidatedOidcIdentity {
                binding: oidc_binding,
                subject: "oid-gov-1".to_owned(),
                tenant_id: Some("tid-gov-1".to_owned()),
                issuer: gov_issuer.clone(),
                expires_at_secs: 2_000_000_000,
            }),
            token_observed_scopes: required.clone(),
        };

        let obs = connector
            .verify_account(&grant, &required, &probe)
            .await
            .unwrap();
        assert_eq!(obs.binding.issuer, gov_issuer);
        assert_eq!(obs.binding.subject_id, "oid-gov-1");
        assert_eq!(
            obs.binding.tenant_or_workspace_id.as_deref(),
            Some("tid-gov-1")
        );
        let _ = server.await;
    }
}
