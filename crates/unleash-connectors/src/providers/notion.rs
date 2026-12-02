// SPDX-License-Identifier: Apache-2.0
//! Adaptateur `Notion` REST API v1 (`REQ-DOC-001`..`011`).

use std::collections::BTreeSet;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::Deserialize;
use serde_json::{Value, json};
use unleash_domain::{Sha256Digest, TimestampMs};
use url::Url;

use crate::oauth::{check_required_scopes, parse_scope_list};
use crate::policy::check_grant_liveness;
use crate::providers::{
    BoxFuture, ConnectorConfig, DocumentConnector, ValidatedConnectorBase, WriteDispatch,
    WriteResultParams, build_payload, build_provenance, build_write_result, ensure_item_in_root,
    extract_oauth_scopes_header, filter_items_in_root, is_item_in_root,
    resolve_explicit_or_fallback_scopes, url_without_query, verify_expected_revision,
};
use crate::types::{
    CaptureConsistency, ConnectorCapability, ConnectorError, ConnectorGrant, ConnectorProvider,
    DocumentChangesPage, DocumentListPage, DocumentMetadata, DocumentPayload,
    DocumentTargetRequest, ListChangesRequest, ListDocumentsRequest, PrincipalSubjectType,
    ProviderAccountObservation, ProviderPrincipalBinding, ReadDocumentRequest,
    WriteDocumentRequest, WriteDocumentResult,
};

const MAX_BLOCK_PAGES: usize = 64;

/// Adaptateur du connecteur documentaire `Notion` REST v1.
#[derive(Debug, Clone)]
pub struct NotionConnector {
    base: ValidatedConnectorBase,
    notion_version: String,
}

impl NotionConnector {
    /// Construit un adaptateur `Notion` validé selon la politique réseau configurée.
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] ou [`ConnectorError::ScopeDenied`]
    /// si la configuration ou l'en-tête `Notion-Version` sont invalides.
    pub fn new(config: ConnectorConfig) -> Result<Self, ConnectorError> {
        if config.notion_version.trim().is_empty()
            || HeaderValue::from_str(&config.notion_version).is_err()
        {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "en-tête Notion-Version invalide".to_owned(),
            });
        }
        let notion_version = config.notion_version.clone();
        let base = ValidatedConnectorBase::new(ConnectorProvider::Notion, config)?;
        Ok(Self {
            base,
            notion_version,
        })
    }

    fn version_headers(&self) -> Result<[(HeaderName, HeaderValue); 1], ConnectorError> {
        let name = HeaderName::from_static("notion-version");
        let val = HeaderValue::from_str(&self.notion_version).map_err(|_| {
            ConnectorError::InvalidConfiguration {
                reason: "en-tête Notion-Version invalide".to_owned(),
            }
        })?;
        Ok([(name, val)])
    }

    /// Vérifie l'identité du bot d'intégration via `GET /users/me` et construit la liaison
    /// [`ProviderPrincipalBinding`] (`AC-F013-008`, `R6`).
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] si le mandat est invalide/expiré/révoqué ou en cas de refus HTTP.
    ///
    /// # Sûreté à l'annulation
    /// Lecture idempotente sans effet externe ; l'annulation abandonne simplement la requête HTTP.
    pub async fn verify_integration_identity(
        &self,
        grant: &ConnectorGrant,
    ) -> Result<ProviderPrincipalBinding, ConnectorError> {
        let (binding, _) = self.probe_users_me(grant).await?;
        Ok(binding)
    }

    /// Vérifie activement l'identité du bot Notion (`GET /users/me`) et les scopes effectifs
    /// par rapport à `required_scopes` pour `TestConnectorAccount` (`SEC-004`, `AC-F013-008`, `R6`).
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] (`Unauthorized`, `AccessRevoked`, `AccessUnverified`,
    /// `ScopeDenied`, `TransportUnavailable` ou `ContractViolation`).
    ///
    /// # Sûreté à l'annulation
    /// Lecture HTTP `GET` idempotente sans effet externe.
    pub async fn verify_account(
        &self,
        grant: &ConnectorGrant,
        required_scopes: &[String],
    ) -> Result<ProviderAccountObservation, ConnectorError> {
        let (binding, raw_scopes) = self.probe_users_me(grant).await?;
        let observed_scopes =
            check_required_scopes(ConnectorProvider::Notion, required_scopes, &raw_scopes)?;
        let digest = binding.binding_digest.as_prefixed_str();
        Ok(ProviderAccountObservation {
            binding,
            observed_scopes,
            proof_summary: format!("notion:users/me:{digest}"),
        })
    }

    async fn probe_users_me(
        &self,
        grant: &ConnectorGrant,
    ) -> Result<(ProviderPrincipalBinding, Vec<String>), ConnectorError> {
        check_grant_liveness(grant, ConnectorProvider::Notion, self.base.clock.now_ms())?;
        let headers = self.version_headers()?;
        let url = self.base.endpoint_url(false, "users/me")?;
        let (user, resp_headers): (RawNotionUser, HeaderMap) = self
            .base
            .get_json_with_headers(grant, url, &headers, "users/me", false)
            .await?;
        if let Some(kind) = user.user_type.as_deref()
            && kind != "bot"
        {
            return Err(ConnectorError::ContractViolation {
                reason: format!("principal Notion attendu 'bot', observé '{kind}'"),
            });
        }
        let bot_scopes_vec = user.bot.as_ref().and_then(|b| b.scopes.clone());
        let bot_scope_str = user.bot.as_ref().and_then(|b| b.scope.clone());
        let workspace = user
            .bot
            .and_then(|bot| bot.workspace_name.or(bot.workspace_id));
        let clean_base = url_without_query(&self.base.base_url);
        let issuer = self.base.redact_uri(None, &clean_base);
        let binding = ProviderPrincipalBinding::new(
            ConnectorProvider::Notion,
            issuer,
            PrincipalSubjectType::Integration,
            user.id,
            workspace,
        )?;

        let fallback = [String::from("read_content")];
        let header_scopes = extract_oauth_scopes_header(&resp_headers);
        let observed_scopes =
            if user.scopes.is_some() || user.scope.is_some() || header_scopes.is_some() {
                resolve_explicit_or_fallback_scopes(user.scopes, user.scope, header_scopes, &[])
            } else if bot_scopes_vec.is_some() || bot_scope_str.is_some() {
                resolve_explicit_or_fallback_scopes(bot_scopes_vec, bot_scope_str, None, &[])
            } else {
                fallback
                    .iter()
                    .flat_map(|s| parse_scope_list(s))
                    .collect()
            };
        Ok((binding, observed_scopes))
    }

    fn normalize_page(
        &self,
        grant: &ConnectorGrant,
        raw: RawNotionPage,
        fallback_url: &Url,
    ) -> DocumentMetadata {
        let title =
            extract_page_title(raw.properties.as_ref()).unwrap_or_else(|| "Untitled".to_owned());
        let (container_id, parent_ids) = extract_parent_refs(raw.parent.as_ref());
        let clean_fallback = url_without_query(fallback_url);
        let source_uri = Some(self.base.redact_uri(raw.url.as_deref(), &clean_fallback));
        let mut capabilities = vec![ConnectorCapability::Read];
        if !grant.is_read_only() {
            capabilities.push(ConnectorCapability::Write);
        }

        DocumentMetadata {
            provider: ConnectorProvider::Notion,
            account_id: grant.account_id().to_owned(),
            remote_id: raw.id,
            container_id,
            parent_ids,
            title,
            mime_type: Some("text/markdown".to_owned()),
            remote_revision_or_etag: raw.last_edited_time.clone(),
            byte_len: None,
            modified_at: raw.last_edited_time,
            source_uri,
            capabilities,
            supported_content: true,
            unsupported_reason: None,
        }
    }

    async fn fetch_page_metadata(
        &self,
        grant: &ConnectorGrant,
        request: &DocumentTargetRequest,
    ) -> Result<(DocumentMetadata, Url), ConnectorError> {
        let headers = self.version_headers()?;
        let url = self
            .base
            .endpoint_url(false, &format!("pages/{}", request.document_id))?;
        let raw: RawNotionPage = self
            .base
            .get_json(grant, url.clone(), &headers, &request.document_id, false)
            .await?;
        let meta = self.normalize_page(grant, raw, &url);
        ensure_item_in_root(
            grant,
            &request.root_id,
            request.container_id.as_deref(),
            &meta,
        )?;
        Ok((meta, url))
    }

    async fn render_page_blocks(
        &self,
        grant: &ConnectorGrant,
        request: &ReadDocumentRequest,
        headers: &[(HeaderName, HeaderValue)],
        initial_revision: Option<&str>,
    ) -> Result<(Vec<u8>, Vec<String>, CaptureConsistency), ConnectorError> {
        let mut rendered = String::new();
        let mut warnings = Vec::new();
        let mut observed_edits = BTreeSet::new();
        if let Some(page_edit) = initial_revision {
            observed_edits.insert(page_edit.to_owned());
        }

        let mut cursor: Option<String> = None;
        let mut pages_fetched = 0_usize;

        loop {
            pages_fetched = pages_fetched.saturating_add(1);
            if pages_fetched > MAX_BLOCK_PAGES {
                warnings.push("pagination Notion bornée atteinte avant la fin".to_owned());
                break;
            }

            let mut url = self
                .base
                .endpoint_url(false, &format!("blocks/{}/children", request.document_id))?;
            {
                let mut pairs = url.query_pairs_mut();
                pairs.append_pair("page_size", "100");
                if let Some(cur) = &cursor {
                    pairs.append_pair("start_cursor", cur);
                }
            }

            let page: RawNotionBlockList = self
                .base
                .get_json(grant, url, headers, &request.document_id, false)
                .await?;

            for block in page.results {
                if let Some(edited) = &block.last_edited_time {
                    observed_edits.insert(edited.clone());
                }
                append_block_bounded(&block, &mut rendered, &mut warnings, request.max_bytes)?;
            }

            if !page.has_more {
                break;
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }

        let consistency = if observed_edits.len() > 1 {
            warnings.push("révision modifiée pendant la pagination des blocs Notion".to_owned());
            CaptureConsistency::Inconsistent
        } else {
            CaptureConsistency::Unverified
        };

        Ok((rendered.into_bytes(), warnings, consistency))
    }
}

fn append_block_bounded(
    block: &RawNotionBlock,
    rendered: &mut String,
    warnings: &mut Vec<String>,
    max_bytes: usize,
) -> Result<(), ConnectorError> {
    let line = render_notion_block(block, warnings);
    let sep_len = usize::from(!rendered.is_empty() && !line.is_empty());
    let next_len = rendered
        .len()
        .saturating_add(sep_len)
        .saturating_add(line.len());
    if next_len > max_bytes {
        return Err(ConnectorError::PayloadTooLarge {
            max_bytes,
            actual_bytes: Some(next_len),
        });
    }
    if sep_len == 1 {
        rendered.push('\n');
    }
    rendered.push_str(&line);
    Ok(())
}

impl DocumentConnector for NotionConnector {
    fn provider(&self) -> ConnectorProvider {
        ConnectorProvider::Notion
    }

    fn list_documents<'a>(
        &'a self,
        grant: &'a ConnectorGrant,
        request: ListDocumentsRequest,
    ) -> BoxFuture<'a, Result<DocumentListPage, ConnectorError>> {
        Box::pin(async move {
            let observed_at_ms = self.base.validate_list(grant, &request)?;
            let headers = self.version_headers()?;
            let url = self.base.endpoint_url(false, "search")?;
            let mut body = json!({
                "page_size": request.page_size.min(100),
                "filter": { "value": "page", "property": "object" }
            });
            if let Some(map) = body.as_object_mut() {
                if let Some(query) = request
                    .query
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    map.insert("query".to_owned(), json!(query));
                }
                if let Some(cursor) = &request.cursor {
                    map.insert("start_cursor".to_owned(), json!(cursor));
                }
            }

            let raw: RawNotionSearchList = self
                .base
                .post_json(
                    grant,
                    url.clone(),
                    &body,
                    &headers,
                    &request.root_id,
                    request.cursor.is_some(),
                )
                .await?;
            let normalized: Vec<DocumentMetadata> = raw
                .results
                .into_iter()
                .map(|page| self.normalize_page(grant, page, &url))
                .collect();
            let (items, filtered_out_of_scope_count) =
                filter_items_in_root(grant, &request.root_id, normalized);

            Ok(DocumentListPage {
                items,
                next_cursor: raw.next_cursor,
                has_more: raw.has_more,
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
            let headers = self.version_headers()?;
            let url = self.base.endpoint_url(false, "search")?;
            let mut body = json!({
                "page_size": request.page_size.min(100),
                "filter": { "value": "page", "property": "object" },
                "sort": { "direction": "descending", "timestamp": "last_edited_time" }
            });
            if let Some(cursor) = &request.cursor
                && let Some(map) = body.as_object_mut()
            {
                map.insert("start_cursor".to_owned(), json!(cursor));
            }

            let raw: RawNotionSearchList = self
                .base
                .post_json(
                    grant,
                    url.clone(),
                    &body,
                    &headers,
                    &request.root_id,
                    request.cursor.is_some(),
                )
                .await?;

            let mut changes = Vec::new();
            let mut tombstones = Vec::new();
            let mut filtered = 0_usize;

            for page in raw.results {
                let is_deleted = page.archived || page.in_trash;
                let meta = self.normalize_page(grant, page, &url);
                if !is_item_in_root(grant, &request.root_id, &meta.remote_id, &meta.parent_ids) {
                    filtered = filtered.saturating_add(1);
                } else if is_deleted {
                    tombstones.push(meta.remote_id);
                } else {
                    changes.push(meta);
                }
            }

            Ok(DocumentChangesPage {
                changes,
                tombstones,
                next_cursor: raw.next_cursor,
                has_more: raw.has_more,
                observed_at_ms,
                filtered_out_of_scope_count: filtered,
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
            let (meta, _) = self.fetch_page_metadata(grant, &request).await?;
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
            let headers = self.version_headers()?;
            let target_req = DocumentTargetRequest {
                root_id: request.root_id.clone(),
                document_id: request.document_id.clone(),
                container_id: request.container_id.clone(),
            };
            let (mut meta, meta_url) = self.fetch_page_metadata(grant, &target_req).await?;
            verify_expected_revision(
                request.expected_revision.as_deref(),
                meta.remote_revision_or_etag.as_deref(),
            )?;

            let initial_rev = meta.remote_revision_or_etag.clone();
            let (bytes, warnings, consistency) = self
                .render_page_blocks(grant, &request, &headers, initial_rev.as_deref())
                .await?;

            let sha256 = Sha256Digest::from_bytes(&bytes);
            meta.byte_len = Some(u64::try_from(bytes.len()).unwrap_or(u64::MAX));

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
                let _ = self.fetch_page_metadata(grant, &target_req).await?;
            }

            let headers = self.version_headers()?;
            let operation = if request.target_id.is_some() {
                "write_update"
            } else {
                "write_create"
            };
            let (method, url, json_payload) = if let Some(target_id) = &request.target_id {
                let url = self
                    .base
                    .endpoint_url(false, &format!("blocks/{target_id}/children"))?;
                let body = build_notion_append_body(&request)?;
                (reqwest::Method::PATCH, url, body)
            } else {
                let url = self.base.endpoint_url(false, "pages")?;
                let body = build_notion_create_page_body(&request)?;
                (reqwest::Method::POST, url, body)
            };

            let serialized = serde_json::to_vec(&json_payload).map_err(|_| {
                ConnectorError::InvalidConfiguration {
                    reason: "échec de sérialisation Notion".to_owned(),
                }
            })?;
            let content_sha256 = Sha256Digest::from_bytes(&request.body);
            let byte_len = request.body.len();
            let WriteDocumentRequest {
                root_id,
                target_id,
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
                        body_bytes: serialized,
                        content_type: "application/json",
                        operation,
                        resource_hint,
                        idempotency_key: &idempotency_key,
                        expected_revision: expected_revision.as_deref(),
                        extra_headers: &headers,
                    },
                )
                .await?;

            let parsed: RawNotionWriteResponse =
                serde_json::from_slice(&resp_bytes).map_err(|_| {
                    ConnectorError::OutcomeUnknown {
                        operation: operation.to_owned(),
                        reason: "réponse JSON écriture Notion illisible après dispatch".to_owned(),
                    }
                })?;
            let first_result = parsed.results.first();
            let remote_id = parsed
                .id
                .filter(|id| !id.trim().is_empty())
                .or(target_id)
                .or_else(|| {
                    first_result
                        .and_then(|res| res.id.clone())
                        .filter(|id| !id.trim().is_empty())
                })
                .ok_or_else(|| ConnectorError::OutcomeUnknown {
                    operation: operation.to_owned(),
                    reason: "identifiant absent de la réponse d'écriture Notion après dispatch"
                        .to_owned(),
                })?;
            let rev = parsed
                .last_edited_time
                .or_else(|| first_result.and_then(|res| res.last_edited_time.clone()));
            let clean_fallback = url_without_query(&url);
            let source_uri = self.base.redact_uri(parsed.url.as_deref(), &clean_fallback);

            Ok(build_write_result(
                ConnectorProvider::Notion,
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

fn build_notion_append_body(request: &WriteDocumentRequest) -> Result<Value, ConnectorError> {
    if request
        .content_type
        .eq_ignore_ascii_case("application/json")
    {
        let value: Value = serde_json::from_slice(&request.body).map_err(|_| {
            ConnectorError::InvalidConfiguration {
                reason: "corps JSON Notion invalide".to_owned(),
            }
        })?;
        return Ok(value);
    }
    let text =
        std::str::from_utf8(&request.body).map_err(|_| ConnectorError::UnsupportedFormat {
            reason: "Notion exige du texte UTF-8 valide pour les blocs".to_owned(),
        })?;
    Ok(json!({
        "children": [{
            "object": "block",
            "type": "paragraph",
            "paragraph": {
                "rich_text": [{
                    "type": "text",
                    "text": { "content": text }
                }]
            }
        }]
    }))
}

fn build_notion_create_page_body(request: &WriteDocumentRequest) -> Result<Value, ConnectorError> {
    let text =
        std::str::from_utf8(&request.body).map_err(|_| ConnectorError::UnsupportedFormat {
            reason: "Notion exige du texte UTF-8 valide pour créer une page".to_owned(),
        })?;
    let title = request.title.as_deref().unwrap_or("Untitled");
    Ok(json!({
        "parent": { "page_id": request.root_id },
        "properties": {
            "title": {
                "title": [{ "text": { "content": title } }]
            }
        },
        "children": [{
            "object": "block",
            "type": "paragraph",
            "paragraph": {
                "rich_text": [{ "type": "text", "text": { "content": text } }]
            }
        }]
    }))
}

fn extract_page_title(properties: Option<&Value>) -> Option<String> {
    let props = properties?.as_object()?;
    for key in ["title", "Name", "name"] {
        if let Some(arr) = props
            .get(key)
            .and_then(|v| v.get("title"))
            .and_then(Value::as_array)
        {
            let joined: String = arr
                .iter()
                .filter_map(|item| item.get("plain_text").and_then(Value::as_str))
                .collect();
            if !joined.is_empty() {
                return Some(joined);
            }
        }
    }
    None
}

fn extract_parent_refs(parent: Option<&RawNotionParent>) -> (Option<String>, Vec<String>) {
    let Some(p) = parent else {
        return (None, Vec::new());
    };
    let mut parents = Vec::new();
    let mut container = None;
    if let Some(page_id) = &p.page_id {
        parents.push(page_id.clone());
    }
    if let Some(db_id) = &p.database_id {
        parents.push(db_id.clone());
        container = Some(db_id.clone());
    }
    if let Some(block_id) = &p.block_id {
        parents.push(block_id.clone());
    }
    if p.workspace.unwrap_or(false) && parents.is_empty() {
        parents.push("workspace".to_owned());
    }
    (container, parents)
}

fn extract_rich_text(block_obj: &Value) -> String {
    block_obj
        .get("rich_text")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("plain_text").and_then(Value::as_str))
                .collect::<String>()
        })
        .unwrap_or_default()
}

fn render_notion_block(block: &RawNotionBlock, warnings: &mut Vec<String>) -> String {
    let kind = block.block_type.as_str();
    match kind {
        "heading_1" => format!("# {}", extract_rich_text(&block.payload)),
        "heading_2" => format!("## {}", extract_rich_text(&block.payload)),
        "heading_3" => format!("### {}", extract_rich_text(&block.payload)),
        "paragraph" | "callout" | "quote" => extract_rich_text(&block.payload),
        "bulleted_list_item" => format!("- {}", extract_rich_text(&block.payload)),
        "numbered_list_item" => format!("1. {}", extract_rich_text(&block.payload)),
        "to_do" => format!("[ ] {}", extract_rich_text(&block.payload)),
        "code" => format!("```\n{}\n```", extract_rich_text(&block.payload)),
        "divider" => "---".to_owned(),
        other => {
            warnings.push(format!(
                "bloc Notion non pris en charge '{other}' ({})",
                block.id
            ));
            format!("[unsupported_block:{other}:{}]", block.id)
        }
    }
}

#[derive(Deserialize)]
struct RawNotionUser {
    id: String,
    #[serde(rename = "type")]
    user_type: Option<String>,
    bot: Option<RawNotionBot>,
    scopes: Option<Vec<String>>,
    scope: Option<String>,
}

#[derive(Deserialize)]
struct RawNotionBot {
    workspace_name: Option<String>,
    workspace_id: Option<String>,
    scopes: Option<Vec<String>>,
    scope: Option<String>,
}

#[derive(Deserialize)]
struct RawNotionSearchList {
    #[serde(default)]
    results: Vec<RawNotionPage>,
    next_cursor: Option<String>,
    #[serde(default)]
    has_more: bool,
}

#[derive(Deserialize)]
struct RawNotionPage {
    id: String,
    last_edited_time: Option<String>,
    url: Option<String>,
    parent: Option<RawNotionParent>,
    properties: Option<Value>,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    in_trash: bool,
}

#[derive(Deserialize)]
struct RawNotionParent {
    page_id: Option<String>,
    database_id: Option<String>,
    block_id: Option<String>,
    #[serde(default)]
    workspace: Option<bool>,
}

#[derive(Deserialize)]
struct RawNotionBlockList {
    #[serde(default)]
    results: Vec<RawNotionBlock>,
    next_cursor: Option<String>,
    #[serde(default)]
    has_more: bool,
}

struct RawNotionBlock {
    id: String,
    block_type: String,
    last_edited_time: Option<String>,
    payload: Value,
}

impl<'de> Deserialize<'de> for RawNotionBlock {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut obj = serde_json::Map::deserialize(deserializer)?;
        let id = obj
            .remove("id")
            .and_then(|v| v.as_str().map(str::to_owned))
            .ok_or_else(|| serde::de::Error::missing_field("id"))?;
        let block_type = obj
            .remove("type")
            .and_then(|v| v.as_str().map(str::to_owned))
            .ok_or_else(|| serde::de::Error::missing_field("type"))?;
        let last_edited_time = obj
            .remove("last_edited_time")
            .and_then(|v| v.as_str().map(str::to_owned));
        let payload = obj.remove(&block_type).unwrap_or(Value::Null);
        Ok(Self {
            id,
            block_type,
            last_edited_time,
            payload,
        })
    }
}

#[derive(Deserialize)]
struct RawNotionWriteResponse {
    id: Option<String>,
    last_edited_time: Option<String>,
    url: Option<String>,
    #[serde(default)]
    results: Vec<RawNotionWriteBlockResult>,
}

#[derive(Deserialize)]
struct RawNotionWriteBlockResult {
    id: Option<String>,
    last_edited_time: Option<String>,
}
