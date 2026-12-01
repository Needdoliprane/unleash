// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration contractuels F013 (`T-F013-001`..`T-F013-012`) sur doubles HTTP loopback.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use unleash_connectors::{
    CaptureConsistency, ClientProfile, ConnectorCapability, ConnectorConfig, ConnectorError,
    ConnectorGrant, ConnectorProvider, ConnectorSecret, DocumentConnector, DocumentTargetRequest,
    EndpointSecurityPolicy, ExternalToolInvocationClaim, GoogleDriveConnector, HttpTimeouts,
    ListDocumentsRequest, LoopbackCallbackListener, LoopbackHost, NotionConnector,
    OAuthAuthorizationCode, OAuthAuthorizationConfig, OneDriveConnector, PrincipalSubjectType,
    ProviderPrincipalBinding, ReadDocumentRequest, WriteDocumentRequest, build_authorization_url,
    evaluate_external_tool_claim, exchange_authorization_code, generate_pkce_session, redact_url,
    refresh_access_token, validate_loopback_redirect_uri, verify_oauth_callback,
};
use unleash_domain::{ClockPort, Sha256Digest, TimestampMs};
use unleash_protocol::{ErrorCode, ReasonCode, RetryClass};
use url::Url;

#[derive(Debug)]
struct FixedClock {
    now_ms: i64,
}

impl FixedClock {
    fn shared(now_ms: i64) -> Arc<dyn ClockPort> {
        Arc::new(Self { now_ms })
    }
}

impl ClockPort for FixedClock {
    fn now_ms(&self) -> TimestampMs {
        TimestampMs::new(self.now_ms)
    }
}

#[derive(Debug, Clone)]
struct CapturedRequest {
    method: String,
    target: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

#[derive(Debug, Clone)]
enum DoubleResponse {
    Static {
        status: &'static str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    Chunked {
        status: &'static str,
        headers: Vec<(String, String)>,
        chunks: Vec<Vec<u8>>,
    },
    DropAfterRead,
    HangThenDrop(Duration),
}

impl DoubleResponse {
    fn json(status: &'static str, value: &serde_json::Value) -> Result<Self, serde_json::Error> {
        let body = serde_json::to_vec(value)?;
        Ok(Self::Static {
            status,
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body,
        })
    }

    fn bytes(status: &'static str, content_type: &str, body: Vec<u8>) -> Self {
        Self::Static {
            status,
            headers: vec![("content-type".to_owned(), content_type.to_owned())],
            body,
        }
    }
}

type ResponseHandler =
    Arc<dyn Fn(&CapturedRequest, usize) -> DoubleResponse + Send + Sync + 'static>;

struct LoopbackHttpDouble {
    base_url: String,
    request_count: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<CapturedRequest>>>,
    task: JoinHandle<()>,
}

impl LoopbackHttpDouble {
    async fn start(handler: ResponseHandler) -> Result<Self, std::io::Error> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let base_url = format!("http://127.0.0.1:{port}");
        let request_count = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let count_clone = Arc::clone(&request_count);
        let reqs_clone = Arc::clone(&requests);

        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                let count_clone = Arc::clone(&count_clone);
                let reqs_clone = Arc::clone(&reqs_clone);
                tokio::spawn(async move {
                    if let Ok(req) = read_http_request(&mut stream).await {
                        let index = count_clone.fetch_add(1, Ordering::SeqCst);
                        {
                            let mut guard = reqs_clone
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            guard.push(req.clone());
                        }
                        let response = handler(&req, index);
                        let _ = write_http_response(&mut stream, response).await;
                    }
                });
            }
        });

        Ok(Self {
            base_url,
            request_count,
            requests,
            task,
        })
    }

    fn request_count(&self) -> usize {
        self.request_count.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<CapturedRequest> {
        self.requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl Drop for LoopbackHttpDouble {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn read_http_request(stream: &mut TcpStream) -> std::io::Result<CapturedRequest> {
    let mut buf = Vec::new();
    let mut tmp = [0_u8; 2048];
    let header_end;
    loop {
        let n = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut tmp))
            .await
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "read timeout"))??;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "eof before headers",
            ));
        }
        buf.extend_from_slice(tmp.get(..n).unwrap_or(&[]));
        if let Some(pos) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
            header_end = pos;
            break;
        }
        if buf.len() > 65_536 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "headers too large",
            ));
        }
    }

    let head = String::from_utf8_lossy(buf.get(..header_end).unwrap_or(&[]));
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let target = parts.next().unwrap_or_default().to_owned();

    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }

    let content_length = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);

    let body_start = header_end + 4;
    while buf.len() < body_start + content_length {
        let n = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut tmp))
            .await
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "body timeout"))??;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(tmp.get(..n).unwrap_or(&[]));
    }

    let body = buf
        .get(body_start..body_start.saturating_add(content_length).min(buf.len()))
        .unwrap_or(&[])
        .to_vec();

    Ok(CapturedRequest {
        method,
        target,
        headers,
        body,
    })
}

async fn write_http_response(
    stream: &mut TcpStream,
    response: DoubleResponse,
) -> std::io::Result<()> {
    match response {
        DoubleResponse::Static {
            status,
            headers,
            body,
        } => {
            let mut raw = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
                body.len()
            );
            for (name, value) in headers {
                let _ = write!(raw, "{name}: {value}\r\n");
            }
            raw.push_str("\r\n");
            stream.write_all(raw.as_bytes()).await?;
            stream.write_all(&body).await?;
            stream.shutdown().await?;
        }
        DoubleResponse::Chunked {
            status,
            headers,
            chunks,
        } => {
            let mut raw =
                format!("HTTP/1.1 {status}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n");
            for (name, value) in headers {
                let _ = write!(raw, "{name}: {value}\r\n");
            }
            raw.push_str("\r\n");
            stream.write_all(raw.as_bytes()).await?;
            for chunk in chunks {
                let prefix = format!("{:x}\r\n", chunk.len());
                stream.write_all(prefix.as_bytes()).await?;
                stream.write_all(&chunk).await?;
                stream.write_all(b"\r\n").await?;
                stream.flush().await?;
            }
            stream.write_all(b"0\r\n\r\n").await?;
            stream.shutdown().await?;
        }
        DoubleResponse::DropAfterRead => {
            let _ = stream.shutdown().await;
        }
        DoubleResponse::HangThenDrop(delay) => {
            tokio::time::sleep(delay).await;
            let _ = stream.shutdown().await;
        }
    }
    Ok(())
}

fn scope_set(scopes: &[&str]) -> BTreeSet<String> {
    scopes.iter().map(|s| (*s).to_owned()).collect()
}

fn root_set(roots: &[&str]) -> BTreeSet<String> {
    roots.iter().map(|s| (*s).to_owned()).collect()
}

async fn start_google_drive_crud_double(
    content: Vec<u8>,
) -> Result<LoopbackHttpDouble, std::io::Error> {
    LoopbackHttpDouble::start(Arc::new(move |req, _idx| {
        if req.method == "GET" && req.target.starts_with("/drive/v3/files?") {
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "nextPageToken": "gd-page-2",
                    "files": [{
                        "id": "gd-doc-1",
                        "name": "Architecture.md",
                        "mimeType": "text/markdown",
                        "parents": ["folder-allowed"],
                        "modifiedTime": "2026-11-30T10:00:00Z",
                        "size": content.len().to_string(),
                        "version": "7",
                        "webViewLink": "https://drive.google.com/file/d/gd-doc-1/view?access_token=should-redact",
                        "unknownProviderExtra": true
                    }]
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        if req.method == "GET" && req.target.starts_with("/drive/v3/files/gd-doc-1?alt=media") {
            return DoubleResponse::bytes("200 OK", "text/markdown", content.clone());
        }
        if req.method == "GET" && req.target.starts_with("/drive/v3/files/gd-doc-1?") {
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "id": "gd-doc-1",
                    "name": "Architecture.md",
                    "mimeType": "text/markdown",
                    "parents": ["folder-allowed"],
                    "modifiedTime": "2026-11-30T10:00:00Z",
                    "size": content.len().to_string(),
                    "version": "7",
                    "webViewLink": "https://drive.google.com/file/d/gd-doc-1/view"
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        if req.method == "PATCH" && req.target.starts_with("/drive/v3/files/gd-doc-1") {
            assert_eq!(req.headers.get("if-match").map(String::as_str), Some("7"));
            assert_eq!(
                req.headers.get("idempotency-key").map(String::as_str),
                Some("idem-gd-1")
            );
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "id": "gd-doc-1",
                    "version": "8",
                    "webViewLink": "https://drive.google.com/file/d/gd-doc-1/view"
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        DoubleResponse::DropAfterRead
    }))
    .await
}

async fn exercise_google_drive_crud(
    clock: Arc<dyn ClockPort>,
) -> Result<(), Box<dyn std::error::Error>> {
    let content = b"# Spec Google Drive\nContenu canonique".to_vec();
    let server = start_google_drive_crud_double(content.clone()).await?;
    let gdrive = GoogleDriveConnector::new(ConnectorConfig::for_loopback_test(
        format!("{}/drive/v3", server.base_url),
        clock,
    ))?;
    let grant = ConnectorGrant::new(
        "acc-gd",
        ConnectorProvider::GoogleDrive,
        scope_set(&["drive"]),
        root_set(&["folder-allowed"]),
        false,
        ConnectorSecret::new("gd-bearer-token-001"),
    )?
    .with_auth_generation(3);

    let list = gdrive
        .list_documents(
            &grant,
            ListDocumentsRequest {
                root_id: "folder-allowed".to_owned(),
                container_id: None,
                cursor: None,
                page_size: 20,
                query: None,
            },
        )
        .await?;
    assert_eq!(list.items.len(), 1);
    assert_eq!(list.next_cursor.as_deref(), Some("gd-page-2"));

    let payload = gdrive
        .read_document(
            &grant,
            ReadDocumentRequest {
                root_id: "folder-allowed".to_owned(),
                document_id: "gd-doc-1".to_owned(),
                container_id: None,
                expected_revision: Some("7".to_owned()),
                max_bytes: 4096,
            },
        )
        .await?;
    assert_eq!(payload.content, content);
    assert_eq!(
        payload.provenance.content_sha256,
        Sha256Digest::from_bytes(&content)
    );
    assert_eq!(payload.provenance.auth_generation, 3);
    assert!(!payload.provenance.source_uri.contains("should-redact"));

    let written = gdrive
        .write_document(
            &grant,
            WriteDocumentRequest {
                root_id: "folder-allowed".to_owned(),
                container_id: None,
                target_id: Some("gd-doc-1".to_owned()),
                title: Some("Architecture.md".to_owned()),
                content_type: "text/markdown".to_owned(),
                body: b"updated-gd".to_vec(),
                expected_revision: Some("7".to_owned()),
                idempotency_key: "idem-gd-1".to_owned(),
                max_bytes: 1024,
            },
        )
        .await?;
    assert_eq!(written.remote_revision_or_etag.as_deref(), Some("8"));
    let reqs = server.requests();
    assert!(reqs.iter().any(|req| {
        req.headers.get("authorization").map(String::as_str) == Some("Bearer gd-bearer-token-001")
    }));
    Ok(())
}

async fn start_onedrive_crud_double(
    content: Vec<u8>,
) -> Result<LoopbackHttpDouble, std::io::Error> {
    LoopbackHttpDouble::start(Arc::new(move |req, _idx| {
        if req.method == "GET" && req.target == "/v1.0/drives/drv-1/items/od-root/children" {
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "value": [{
                        "id": "od-item-1",
                        "name": "Notes.txt",
                        "size": content.len(),
                        "eTag": "\"etag-v1\"",
                        "webUrl": "https://onedrive.live.com/item/od-item-1",
                        "lastModifiedDateTime": "2026-11-30T11:00:00Z",
                        "file": { "mimeType": "text/plain" },
                        "parentReference": { "driveId": "drv-1", "id": "od-root" }
                    }]
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        if req.method == "GET" && req.target == "/v1.0/drives/drv-1/items/od-item-1" {
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "id": "od-item-1",
                    "name": "Notes.txt",
                    "size": content.len(),
                    "eTag": "\"etag-v1\"",
                    "webUrl": "https://onedrive.live.com/item/od-item-1",
                    "lastModifiedDateTime": "2026-11-30T11:00:00Z",
                    "file": { "mimeType": "text/plain" },
                    "parentReference": { "driveId": "drv-1", "id": "od-root" }
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        if req.method == "GET" && req.target == "/v1.0/drives/drv-1/items/od-item-1/content" {
            return DoubleResponse::bytes("200 OK", "text/plain", content.clone());
        }
        if req.method == "PUT" && req.target == "/v1.0/drives/drv-1/items/od-item-1/content" {
            if req.headers.get("if-match").map(String::as_str) == Some("\"etag-stale\"") {
                return DoubleResponse::json(
                    "412 Precondition Failed",
                    &json!({"error": {"code": "notAllowed", "message": "eTag mismatch"}}),
                )
                .unwrap_or(DoubleResponse::DropAfterRead);
            }
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "id": "od-item-1",
                    "eTag": "\"etag-v2\"",
                    "webUrl": "https://onedrive.live.com/item/od-item-1"
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        DoubleResponse::DropAfterRead
    }))
    .await
}

async fn exercise_onedrive_crud(
    clock: Arc<dyn ClockPort>,
) -> Result<(), Box<dyn std::error::Error>> {
    let content = b"OneDrive note body".to_vec();
    let server = start_onedrive_crud_double(content.clone()).await?;
    let onedrive = OneDriveConnector::new(ConnectorConfig::for_loopback_test(
        format!("{}/v1.0", server.base_url),
        clock,
    ))?;
    let grant = ConnectorGrant::new(
        "acc-od",
        ConnectorProvider::OneDrive,
        scope_set(&["Files.ReadWrite"]),
        root_set(&["od-root"]),
        false,
        ConnectorSecret::new("od-bearer-token-001"),
    )?;

    let list = onedrive
        .list_documents(
            &grant,
            ListDocumentsRequest {
                root_id: "od-root".to_owned(),
                container_id: Some("drv-1".to_owned()),
                cursor: None,
                page_size: 20,
                query: None,
            },
        )
        .await?;
    assert_eq!(list.items.len(), 1);

    let payload = onedrive
        .read_document(
            &grant,
            ReadDocumentRequest {
                root_id: "od-root".to_owned(),
                document_id: "od-item-1".to_owned(),
                container_id: Some("drv-1".to_owned()),
                expected_revision: None,
                max_bytes: 4096,
            },
        )
        .await?;
    assert_eq!(payload.content, content);
    assert_eq!(
        payload.provenance.remote_revision_or_etag.as_deref(),
        Some("\"etag-v1\"")
    );

    let written = onedrive
        .write_document(
            &grant,
            WriteDocumentRequest {
                root_id: "od-root".to_owned(),
                container_id: Some("drv-1".to_owned()),
                target_id: Some("od-item-1".to_owned()),
                title: Some("Notes.txt".to_owned()),
                content_type: "text/plain".to_owned(),
                body: b"updated-od".to_vec(),
                expected_revision: Some("\"etag-v1\"".to_owned()),
                idempotency_key: "idem-od-1".to_owned(),
                max_bytes: 1024,
            },
        )
        .await?;
    assert_eq!(
        written.remote_revision_or_etag.as_deref(),
        Some("\"etag-v2\"")
    );

    let conflict = onedrive
        .write_document(
            &grant,
            WriteDocumentRequest {
                root_id: "od-root".to_owned(),
                container_id: Some("drv-1".to_owned()),
                target_id: Some("od-item-1".to_owned()),
                title: None,
                content_type: "text/plain".to_owned(),
                body: b"stale".to_vec(),
                expected_revision: Some("\"etag-stale\"".to_owned()),
                idempotency_key: "idem-od-2".to_owned(),
                max_bytes: 1024,
            },
        )
        .await;
    assert!(matches!(
        conflict,
        Err(ConnectorError::RevisionConflict { .. })
    ));
    Ok(())
}

async fn start_notion_crud_double() -> Result<LoopbackHttpDouble, std::io::Error> {
    LoopbackHttpDouble::start(Arc::new(move |req, _idx| {
        if req.method == "POST" && req.target == "/v1/search" {
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "object": "list",
                    "has_more": false,
                    "next_cursor": null,
                    "results": [{
                        "object": "page",
                        "id": "notion-page-1",
                        "last_edited_time": "2026-11-30T12:00:00.000Z",
                        "url": "https://www.notion.so/Page-One-123",
                        "parent": { "type": "page_id", "page_id": "notion-root" },
                        "properties": {
                            "title": { "type": "title", "title": [{ "plain_text": "Roadmap V1" }] }
                        }
                    }]
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        if req.method == "GET" && req.target == "/v1/pages/notion-page-1" {
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "object": "page",
                    "id": "notion-page-1",
                    "last_edited_time": "2026-11-30T12:00:00.000Z",
                    "url": "https://www.notion.so/Page-One-123",
                    "parent": { "type": "page_id", "page_id": "notion-root" },
                    "properties": {
                        "title": { "type": "title", "title": [{ "plain_text": "Roadmap V1" }] }
                    }
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        if req.method == "GET" && req.target.starts_with("/v1/blocks/notion-page-1/children") {
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "object": "list",
                    "has_more": false,
                    "next_cursor": null,
                    "results": [
                        {
                            "id": "blk-1",
                            "type": "heading_1",
                            "last_edited_time": "2026-11-30T12:00:00.000Z",
                            "heading_1": { "rich_text": [{ "plain_text": "Objectif" }] }
                        },
                        {
                            "id": "blk-2",
                            "type": "paragraph",
                            "last_edited_time": "2026-11-30T12:00:00.000Z",
                            "paragraph": { "rich_text": [{ "plain_text": "Livrer F013." }] }
                        }
                    ]
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        if req.method == "PATCH" && req.target == "/v1/blocks/notion-page-1/children" {
            assert_eq!(
                req.headers.get("notion-version").map(String::as_str),
                Some("2022-06-28")
            );
            assert_eq!(
                req.headers.get("if-match").map(String::as_str),
                Some("2026-11-30T12:00:00.000Z")
            );
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "object": "list",
                    "results": [{
                        "id": "blk-3",
                        "type": "paragraph",
                        "last_edited_time": "2026-11-30T12:05:00.000Z"
                    }]
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        DoubleResponse::DropAfterRead
    }))
    .await
}

async fn exercise_notion_crud(clock: Arc<dyn ClockPort>) -> Result<(), Box<dyn std::error::Error>> {
    let server = start_notion_crud_double().await?;
    let notion = NotionConnector::new(ConnectorConfig::for_loopback_test(
        format!("{}/v1", server.base_url),
        clock,
    ))?;
    let grant = ConnectorGrant::new(
        "acc-notion",
        ConnectorProvider::Notion,
        scope_set(&["read_content", "update_content"]),
        root_set(&["notion-root"]),
        false,
        ConnectorSecret::new("ntn_secret_token_001"),
    )?;

    let list = notion
        .list_documents(
            &grant,
            ListDocumentsRequest {
                root_id: "notion-root".to_owned(),
                container_id: None,
                cursor: None,
                page_size: 20,
                query: None,
            },
        )
        .await?;
    assert_eq!(list.items.len(), 1);

    let payload = notion
        .read_document(
            &grant,
            ReadDocumentRequest {
                root_id: "notion-root".to_owned(),
                document_id: "notion-page-1".to_owned(),
                container_id: None,
                expected_revision: None,
                max_bytes: 8192,
            },
        )
        .await?;
    let rendered = String::from_utf8(payload.content)?;
    assert!(rendered.contains("# Objectif"));
    assert!(rendered.contains("Livrer F013."));
    assert_eq!(
        payload.provenance.remote_revision_or_etag.as_deref(),
        Some("2026-11-30T12:00:00.000Z")
    );

    let written = notion
        .write_document(
            &grant,
            WriteDocumentRequest {
                root_id: "notion-root".to_owned(),
                container_id: None,
                target_id: Some("notion-page-1".to_owned()),
                title: None,
                content_type: "text/plain".to_owned(),
                body: b"Nouveau paragraphe".to_vec(),
                expected_revision: Some("2026-11-30T12:00:00.000Z".to_owned()),
                idempotency_key: "idem-ntn-1".to_owned(),
                max_bytes: 1024,
            },
        )
        .await?;
    assert_eq!(
        written.remote_revision_or_etag.as_deref(),
        Some("2026-11-30T12:05:00.000Z")
    );
    Ok(())
}

// T-F013-001 / AC-F013-001 / REQ-DOC-001
#[tokio::test]
async fn t_f013_001_three_providers_read_write_and_provenance()
-> Result<(), Box<dyn std::error::Error>> {
    let clock = FixedClock::shared(1_760_000_001_000);
    exercise_google_drive_crud(Arc::clone(&clock)).await?;
    exercise_onedrive_crud(Arc::clone(&clock)).await?;
    exercise_notion_crud(clock).await?;
    Ok(())
}

async fn start_drive_pagination_double() -> Result<LoopbackHttpDouble, std::io::Error> {
    LoopbackHttpDouble::start(Arc::new(|req, _idx| {
        if req.method == "GET" && req.target.contains("pageToken=expired-tok") {
            return DoubleResponse::json(
                "410 Gone",
                &json!({"error": {"errors": [{"reason": "invalidPageToken"}], "message": "expired"}}),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        if req.method == "GET" && req.target.contains("pageToken=opaque-p2") {
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "files": [{
                        "id": "doc-p2",
                        "name": "PageTwo.txt",
                        "mimeType": "text/plain",
                        "parents": ["root-a"]
                    }]
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        if req.method == "GET" && req.target.starts_with("/drive/v3/files?") {
            return DoubleResponse::json(
                "200 OK",
                &json!({ "nextPageToken": "opaque-p2", "files": [] }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        if req.method == "GET" && req.target.starts_with("/drive/v3/files/recent-direct?") {
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "id": "recent-direct",
                    "name": "RecentlyShared.md",
                    "mimeType": "text/markdown",
                    "parents": ["root-a"],
                    "version": "1"
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        DoubleResponse::DropAfterRead
    }))
    .await
}

// T-F013-002 / AC-F013-002 / REQ-DOC-002
#[tokio::test]
async fn t_f013_002_explore_pagination_and_opaque_cursor() -> Result<(), Box<dyn std::error::Error>>
{
    let clock = FixedClock::shared(1_760_000_002_000);
    let server = start_drive_pagination_double().await?;
    let drive = GoogleDriveConnector::new(ConnectorConfig::for_loopback_test(
        format!("{}/drive/v3", server.base_url),
        clock,
    ))?;
    let grant = ConnectorGrant::new(
        "acc-1",
        ConnectorProvider::GoogleDrive,
        scope_set(&["drive.readonly"]),
        root_set(&["root-a"]),
        true,
        ConnectorSecret::new("tok-p2"),
    )?;

    let page1 = drive
        .list_documents(
            &grant,
            ListDocumentsRequest {
                root_id: "root-a".to_owned(),
                container_id: None,
                cursor: None,
                page_size: 10,
                query: None,
            },
        )
        .await?;
    assert!(page1.items.is_empty());
    assert!(page1.has_more);
    assert_eq!(page1.next_cursor.as_deref(), Some("opaque-p2"));

    let direct = drive
        .get_metadata(
            &grant,
            DocumentTargetRequest {
                root_id: "root-a".to_owned(),
                document_id: "recent-direct".to_owned(),
                container_id: None,
            },
        )
        .await?;
    assert_eq!(direct.remote_id, "recent-direct");

    let page2 = drive
        .list_documents(
            &grant,
            ListDocumentsRequest {
                root_id: "root-a".to_owned(),
                container_id: None,
                cursor: page1.next_cursor,
                page_size: 10,
                query: None,
            },
        )
        .await?;
    assert_eq!(page2.items.len(), 1);
    assert!(!page2.has_more);

    let expired = drive
        .list_documents(
            &grant,
            ListDocumentsRequest {
                root_id: "root-a".to_owned(),
                container_id: None,
                cursor: Some("expired-tok".to_owned()),
                page_size: 10,
                query: None,
            },
        )
        .await;
    let err = expired.err().ok_or("expected CursorExpired")?;
    assert!(matches!(err, ConnectorError::CursorExpired { .. }));
    assert_eq!(
        err.to_wire_mapping(),
        (
            ErrorCode::ResyncRequired,
            ReasonCode::CursorExpired,
            RetryClass::AfterRefresh
        )
    );
    Ok(())
}

// T-F013-003 / AC-F013-003 / REQ-DOC-003
#[tokio::test]
async fn t_f013_003_pin_exact_revision_and_conflict() -> Result<(), Box<dyn std::error::Error>> {
    let clock = FixedClock::shared(1_760_000_003_000);
    let server = LoopbackHttpDouble::start(Arc::new(|req, _idx| {
        if req.method == "GET" && req.target == "/v1.0/drives/drv-1/items/pin-doc-2" {
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "id": "pin-doc-2",
                    "name": "SameTitle.md",
                    "size": 5,
                    "eTag": "\"rev-99\"",
                    "webUrl": "https://contoso.sharepoint.com/renamed-url",
                    "file": { "mimeType": "text/markdown" },
                    "parentReference": { "driveId": "drv-1", "id": "root-pin" }
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        if req.method == "GET" && req.target == "/v1.0/drives/drv-1/items/pin-doc-2/content" {
            return DoubleResponse::bytes("200 OK", "text/markdown", b"hello".to_vec());
        }
        DoubleResponse::DropAfterRead
    }))
    .await?;

    let onedrive = OneDriveConnector::new(ConnectorConfig::for_loopback_test(
        format!("{}/v1.0", server.base_url),
        clock,
    ))?;
    let grant = ConnectorGrant::new(
        "acc-pin",
        ConnectorProvider::OneDrive,
        scope_set(&["Files.Read"]),
        root_set(&["root-pin"]),
        true,
        ConnectorSecret::new("tok-pin"),
    )?;

    let mismatch = onedrive
        .read_document(
            &grant,
            ReadDocumentRequest {
                root_id: "root-pin".to_owned(),
                document_id: "pin-doc-2".to_owned(),
                container_id: Some("drv-1".to_owned()),
                expected_revision: Some("\"rev-98\"".to_owned()),
                max_bytes: 1024,
            },
        )
        .await;
    assert!(matches!(
        mismatch,
        Err(ConnectorError::RevisionConflict { .. })
    ));

    let exact = onedrive
        .read_document(
            &grant,
            ReadDocumentRequest {
                root_id: "root-pin".to_owned(),
                document_id: "pin-doc-2".to_owned(),
                container_id: Some("drv-1".to_owned()),
                expected_revision: Some("\"rev-99\"".to_owned()),
                max_bytes: 1024,
            },
        )
        .await?;
    assert_eq!(exact.provenance.remote_id, "pin-doc-2");
    assert_eq!(
        exact.provenance.remote_revision_or_etag.as_deref(),
        Some("\"rev-99\"")
    );
    Ok(())
}

async fn assert_pre_network_grant_failures(
    drive: &GoogleDriveConnector,
) -> Result<(), Box<dyn std::error::Error>> {
    let expired_grant = ConnectorGrant::new(
        "acc-exp",
        ConnectorProvider::GoogleDrive,
        scope_set(&["drive.readonly"]),
        root_set(&["allowed-root"]),
        true,
        ConnectorSecret::new("tok-exp"),
    )?
    .with_expires_at(TimestampMs::new(1_760_000_004_000));
    let exp_err = drive
        .list_documents(
            &expired_grant,
            ListDocumentsRequest {
                root_id: "allowed-root".to_owned(),
                container_id: None,
                cursor: None,
                page_size: 10,
                query: None,
            },
        )
        .await;
    assert!(matches!(exp_err, Err(ConnectorError::Unauthorized { .. })));

    let writable_grant = ConnectorGrant::new(
        "acc-write",
        ConnectorProvider::GoogleDrive,
        scope_set(&["drive"]),
        root_set(&["allowed-root"]),
        false,
        ConnectorSecret::new("tok-write"),
    )?;
    let size_err = drive
        .write_document(
            &writable_grant,
            WriteDocumentRequest {
                root_id: "allowed-root".to_owned(),
                container_id: None,
                target_id: Some("doc-1".to_owned()),
                title: None,
                content_type: "text/plain".to_owned(),
                body: vec![b'x'; 200],
                expected_revision: None,
                idempotency_key: "idem-sz".to_owned(),
                max_bytes: 100,
            },
        )
        .await;
    assert!(matches!(
        size_err,
        Err(ConnectorError::PayloadTooLarge { max_bytes: 100, .. })
    ));
    Ok(())
}

async fn assert_pre_network_scope_rejections(
    drive: &GoogleDriveConnector,
    server: &LoopbackHttpDouble,
    readonly_grant: &ConnectorGrant,
) -> Result<(), Box<dyn std::error::Error>> {
    let ro_err = drive
        .write_document(
            readonly_grant,
            WriteDocumentRequest {
                root_id: "allowed-root".to_owned(),
                container_id: None,
                target_id: Some("doc-1".to_owned()),
                title: None,
                content_type: "text/plain".to_owned(),
                body: b"abc".to_vec(),
                expected_revision: None,
                idempotency_key: "idem-ro".to_owned(),
                max_bytes: 1024,
            },
        )
        .await;
    assert!(matches!(ro_err, Err(ConnectorError::ReadOnlyGrant)));

    let out_err = drive
        .read_document(
            readonly_grant,
            ReadDocumentRequest {
                root_id: "forbidden-root".to_owned(),
                document_id: "secret-doc".to_owned(),
                container_id: None,
                expected_revision: None,
                max_bytes: 1024,
            },
        )
        .await;
    assert!(matches!(out_err, Err(ConnectorError::ScopeDenied { .. })));

    let wrong_scope_grant = ConnectorGrant::new(
        "acc-ws",
        ConnectorProvider::GoogleDrive,
        scope_set(&["drive.readonly"]),
        root_set(&["allowed-root"]),
        false,
        ConnectorSecret::new("tok-ws"),
    )?;
    let scope_err = drive
        .write_document(
            &wrong_scope_grant,
            WriteDocumentRequest {
                root_id: "allowed-root".to_owned(),
                container_id: None,
                target_id: Some("doc-1".to_owned()),
                title: None,
                content_type: "text/plain".to_owned(),
                body: b"abc".to_vec(),
                expected_revision: None,
                idempotency_key: "idem-ws".to_owned(),
                max_bytes: 1024,
            },
        )
        .await;
    assert!(matches!(scope_err, Err(ConnectorError::ScopeDenied { .. })));

    assert_pre_network_grant_failures(drive).await?;
    assert_eq!(server.request_count(), 0);
    Ok(())
}

// T-F013-004 / AC-F013-004 / REQ-DOC-004
#[tokio::test]
async fn t_f013_004_scope_and_read_only_rejected_before_network()
-> Result<(), Box<dyn std::error::Error>> {
    let clock = FixedClock::shared(1_760_000_004_000);
    let server = LoopbackHttpDouble::start(Arc::new(|req, _idx| {
        if req.method == "GET" && req.target.starts_with("/drive/v3/files?") {
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "files": [
                        {
                            "id": "in-scope-1",
                            "name": "Allowed.txt",
                            "mimeType": "text/plain",
                            "parents": ["allowed-root"]
                        },
                        {
                            "id": "leak-out-of-scope",
                            "name": "SecretPayroll.xlsx",
                            "mimeType": "text/plain",
                            "parents": ["forbidden-root"]
                        }
                    ]
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        DoubleResponse::DropAfterRead
    }))
    .await?;

    let drive = GoogleDriveConnector::new(ConnectorConfig::for_loopback_test(
        format!("{}/drive/v3", server.base_url),
        clock,
    ))?;
    let readonly_grant = ConnectorGrant::new(
        "acc-ro",
        ConnectorProvider::GoogleDrive,
        scope_set(&["drive"]),
        root_set(&["allowed-root"]),
        true,
        ConnectorSecret::new("tok-ro"),
    )?;

    assert_pre_network_scope_rejections(&drive, &server, &readonly_grant).await?;

    let page = drive
        .list_documents(
            &readonly_grant,
            ListDocumentsRequest {
                root_id: "allowed-root".to_owned(),
                container_id: None,
                cursor: None,
                page_size: 10,
                query: None,
            },
        )
        .await?;
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.filtered_out_of_scope_count, 1);
    let serialized = serde_json::to_string(&page)?;
    assert!(!serialized.contains("SecretPayroll"));
    assert!(!serialized.contains("leak-out-of-scope"));
    Ok(())
}

async fn assert_disconnect_outcome_unknown(
    provider: ConnectorProvider,
    clock: Arc<dyn ClockPort>,
) -> Result<(), Box<dyn std::error::Error>> {
    let server =
        LoopbackHttpDouble::start(Arc::new(|_req, _idx| DoubleResponse::DropAfterRead)).await?;
    let mut cfg = ConnectorConfig::for_loopback_test(format!("{}/api", server.base_url), clock);
    cfg.timeouts = HttpTimeouts {
        connect_ms: 1_000,
        read_ms: 1_000,
        total_ms: 2_000,
    };
    let grant = ConnectorGrant::new(
        "acc-write-drop",
        provider,
        scope_set(&["drive", "Files.ReadWrite", "update_content"]),
        root_set(&["root-1"]),
        false,
        ConnectorSecret::new("tok-drop"),
    )?;
    let req = WriteDocumentRequest {
        root_id: "root-1".to_owned(),
        container_id: Some("drv-1".to_owned()),
        target_id: Some("doc-1".to_owned()),
        title: Some("Doc".to_owned()),
        content_type: "text/plain".to_owned(),
        body: b"mutation".to_vec(),
        expected_revision: Some("rev-1".to_owned()),
        idempotency_key: "idem-drop-1".to_owned(),
        max_bytes: 1024,
    };

    let result = match provider {
        ConnectorProvider::GoogleDrive => {
            GoogleDriveConnector::new(cfg)?
                .write_document(&grant, req)
                .await
        }
        ConnectorProvider::OneDrive => {
            OneDriveConnector::new(cfg)?
                .write_document(&grant, req)
                .await
        }
        ConnectorProvider::Notion => NotionConnector::new(cfg)?.write_document(&grant, req).await,
    };

    let err = result.err().ok_or("expected OutcomeUnknown")?;
    assert!(matches!(err, ConnectorError::OutcomeUnknown { .. }));
    assert_eq!(err.to_wire_mapping().0, ErrorCode::OutcomeUnknown);
    assert_eq!(server.request_count(), 1);
    assert_eq!(server.requests().len(), 1);
    Ok(())
}

async fn assert_timeout_outcome_unknown(
    clock: Arc<dyn ClockPort>,
) -> Result<(), Box<dyn std::error::Error>> {
    let hang_server = LoopbackHttpDouble::start(Arc::new(|_req, _idx| {
        DoubleResponse::HangThenDrop(Duration::from_millis(800))
    }))
    .await?;
    let mut hang_cfg =
        ConnectorConfig::for_loopback_test(format!("{}/drive/v3", hang_server.base_url), clock);
    hang_cfg.timeouts = HttpTimeouts {
        connect_ms: 500,
        read_ms: 150,
        total_ms: 200,
    };
    let gd_hang = GoogleDriveConnector::new(hang_cfg)?;
    let gd_grant = ConnectorGrant::new(
        "acc-hang",
        ConnectorProvider::GoogleDrive,
        scope_set(&["drive"]),
        root_set(&["root-1"]),
        false,
        ConnectorSecret::new("tok-hang"),
    )?;
    let hang_res = gd_hang
        .write_document(
            &gd_grant,
            WriteDocumentRequest {
                root_id: "root-1".to_owned(),
                container_id: None,
                target_id: Some("doc-1".to_owned()),
                title: None,
                content_type: "text/plain".to_owned(),
                body: b"timeout-write".to_vec(),
                expected_revision: None,
                idempotency_key: "idem-hang-1".to_owned(),
                max_bytes: 1024,
            },
        )
        .await;
    assert!(matches!(
        hang_res,
        Err(ConnectorError::OutcomeUnknown { .. })
    ));
    assert_eq!(hang_server.request_count(), 1);
    Ok(())
}

async fn assert_redirect_302_refused(
    clock: Arc<dyn ClockPort>,
) -> Result<(), Box<dyn std::error::Error>> {
    let trap_server =
        LoopbackHttpDouble::start(Arc::new(|_req, _idx| DoubleResponse::DropAfterRead)).await?;
    let trap_url = format!("{}/leak", trap_server.base_url);
    let redirect_server =
        LoopbackHttpDouble::start(Arc::new(move |_req, _idx| DoubleResponse::Static {
            status: "302 Found",
            headers: vec![("location".to_owned(), trap_url.clone())],
            body: Vec::new(),
        }))
        .await?;

    let od = OneDriveConnector::new(ConnectorConfig::for_loopback_test(
        format!("{}/v1.0", redirect_server.base_url),
        clock,
    ))?;
    let od_grant = ConnectorGrant::new(
        "acc-302",
        ConnectorProvider::OneDrive,
        scope_set(&["Files.Read"]),
        root_set(&["root-1"]),
        true,
        ConnectorSecret::new("tok-should-not-redirect"),
    )?;
    let redir_res = od
        .get_metadata(
            &od_grant,
            DocumentTargetRequest {
                root_id: "root-1".to_owned(),
                document_id: "item-1".to_owned(),
                container_id: Some("drv-1".to_owned()),
            },
        )
        .await;
    assert!(matches!(
        redir_res,
        Err(ConnectorError::ContractViolation { .. })
    ));
    assert_eq!(redirect_server.request_count(), 1);
    assert_eq!(trap_server.request_count(), 0);
    Ok(())
}

// T-F013-005 / AC-F013-005 / REQ-DOC-005 / INV-019..022 / INV-035
#[tokio::test]
async fn t_f013_005_write_disconnect_outcome_unknown_no_retry_and_redirect_refused()
-> Result<(), Box<dyn std::error::Error>> {
    let clock = FixedClock::shared(1_760_000_005_000);
    for provider in [
        ConnectorProvider::GoogleDrive,
        ConnectorProvider::OneDrive,
        ConnectorProvider::Notion,
    ] {
        assert_disconnect_outcome_unknown(provider, Arc::clone(&clock)).await?;
    }
    assert_timeout_outcome_unknown(Arc::clone(&clock)).await?;
    assert_redirect_302_refused(clock).await?;
    Ok(())
}

// T-F013-006 / AC-F013-006 / REQ-DOC-006
#[tokio::test]
async fn t_f013_006_capture_consistency_and_immutable_provenance()
-> Result<(), Box<dyn std::error::Error>> {
    let clock = FixedClock::shared(1_760_000_006_000);
    let server = LoopbackHttpDouble::start(Arc::new(|req, _idx| {
        if req.method == "GET" && req.target == "/v1/pages/page-drift" {
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "object": "page",
                    "id": "page-drift",
                    "last_edited_time": "2026-11-30T10:00:00.000Z",
                    "url": "https://www.notion.so/Drift-1?token=leak-canary#frag",
                    "parent": { "type": "page_id", "page_id": "root-notion" },
                    "properties": {
                        "title": { "type": "title", "title": [{ "plain_text": "Drift Page" }] }
                    }
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        if req.method == "GET" && req.target.contains("start_cursor=c2") {
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "object": "list",
                    "has_more": false,
                    "next_cursor": null,
                    "results": [{
                        "id": "blk-2",
                        "type": "paragraph",
                        "last_edited_time": "2026-11-30T10:01:00.000Z",
                        "paragraph": { "rich_text": [{ "plain_text": "Part 2 after edit." }] }
                    }]
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        if req.method == "GET" && req.target.starts_with("/v1/blocks/page-drift/children") {
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "object": "list",
                    "has_more": true,
                    "next_cursor": "c2",
                    "results": [{
                        "id": "blk-1",
                        "type": "paragraph",
                        "last_edited_time": "2026-11-30T10:00:00.000Z",
                        "paragraph": { "rich_text": [{ "plain_text": "Part 1." }] }
                    }]
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        DoubleResponse::DropAfterRead
    }))
    .await?;

    let notion = NotionConnector::new(ConnectorConfig::for_loopback_test(
        format!("{}/v1", server.base_url),
        clock,
    ))?;
    let grant = ConnectorGrant::new(
        "acc-drift",
        ConnectorProvider::Notion,
        scope_set(&["read_content"]),
        root_set(&["root-notion"]),
        true,
        ConnectorSecret::new("ntn_tok_drift"),
    )?
    .with_auth_generation(5);

    let payload = notion
        .read_document(
            &grant,
            ReadDocumentRequest {
                root_id: "root-notion".to_owned(),
                document_id: "page-drift".to_owned(),
                container_id: None,
                expected_revision: None,
                max_bytes: 8192,
            },
        )
        .await?;

    assert_eq!(
        payload.provenance.capture_consistency,
        CaptureConsistency::Inconsistent
    );
    assert_eq!(payload.provenance.auth_generation, 5);
    assert_eq!(
        payload.provenance.retrieved_at_ms.as_i64(),
        1_760_000_006_000
    );
    assert!(!payload.provenance.source_uri.contains("leak-canary"));
    assert!(!payload.provenance.source_uri.contains("#frag"));
    assert_eq!(
        payload.provenance.content_sha256,
        Sha256Digest::from_bytes(&payload.content)
    );
    Ok(())
}

fn assert_redirect_uri_validation() {
    assert!(validate_loopback_redirect_uri("http://127.0.0.1:41234/callback").is_ok());
    assert!(validate_loopback_redirect_uri("http://[::1]:41234/oauth/cb").is_ok());
    for bad_uri in [
        "https://evil.example.com/callback",
        "http://localhost:8080/callback",
        "http://192.168.1.50:8080/callback",
        "http://169.254.169.254:8080/callback",
        "http://user:pass@127.0.0.1:8080/callback",
        "http://127.0.0.1:8080/callback#fragment",
        "http://127.0.0.1/callback",
        "http://127.0.0.1:0/callback",
    ] {
        assert!(
            validate_loopback_redirect_uri(bad_uri).is_err(),
            "redirect URI must be rejected: {bad_uri}"
        );
    }
}

async fn assert_oauth_token_exchange_and_refresh(
    redirect_uri: String,
    session: &unleash_connectors::PkceAuthorizationSession,
    code: &OAuthAuthorizationCode,
) -> Result<(), Box<dyn std::error::Error>> {
    let expected_verifier = session.code_verifier().expose_secret().to_owned();
    let oauth_server = LoopbackHttpDouble::start(Arc::new(move |req, _idx| {
        if req.method == "POST" && req.target == "/token-redirect" {
            return DoubleResponse::Static {
                status: "302 Found",
                headers: vec![(
                    "location".to_owned(),
                    "https://evil.example/steal".to_owned(),
                )],
                body: Vec::new(),
            };
        }
        if req.method == "POST" && req.target == "/token" {
            let body_str = String::from_utf8_lossy(&req.body);
            if body_str.contains("grant_type=authorization_code") {
                assert!(body_str.contains(&format!("code_verifier={expected_verifier}")));
                assert!(body_str.contains("code=auth-code-123"));
                return DoubleResponse::json(
                    "200 OK",
                    &json!({
                        "access_token": "acc-canary-secret-1",
                        "refresh_token": "ref-canary-secret-1",
                        "token_type": "Bearer",
                        "expires_in": 3600,
                        "scope": "drive.readonly"
                    }),
                )
                .unwrap_or(DoubleResponse::DropAfterRead);
            }
            if body_str.contains("grant_type=refresh_token") {
                assert!(body_str.contains("refresh_token=ref-canary-secret-1"));
                return DoubleResponse::json(
                    "200 OK",
                    &json!({
                        "access_token": "acc-canary-secret-2",
                        "refresh_token": "ref-canary-secret-2",
                        "token_type": "Bearer",
                        "expires_in": 3600
                    }),
                )
                .unwrap_or(DoubleResponse::DropAfterRead);
            }
        }
        DoubleResponse::DropAfterRead
    }))
    .await?;

    let oauth_cfg = OAuthAuthorizationConfig {
        provider: ConnectorProvider::GoogleDrive,
        client_profile: ClientProfile::BringYourOwn {
            profile_ref: "dev-local".to_owned(),
        },
        client_id: "client-id-123".to_owned(),
        public_client_credential: None,
        authorization_endpoint: format!("{}/auth", oauth_server.base_url),
        token_endpoint: format!("{}/token", oauth_server.base_url),
        redirect_uri,
        scopes: vec!["openid".to_owned(), "drive.readonly".to_owned()],
        security_policy: EndpointSecurityPolicy::LoopbackHttpForTest,
        timeouts: HttpTimeouts::default(),
    };

    let auth_url = build_authorization_url(&oauth_cfg, session)?;
    assert!(
        !auth_url
            .as_str()
            .contains(session.code_verifier().expose_secret())
    );
    assert!(auth_url.as_str().contains("code_challenge_method=S256"));

    let tokens = exchange_authorization_code(&oauth_cfg, session, code).await?;
    assert_eq!(tokens.access_token.expose_secret(), "acc-canary-secret-1");
    let refresh = tokens.refresh_token.ok_or("missing refresh token")?;
    let refreshed = refresh_access_token(&oauth_cfg, &refresh, None).await?;
    assert_eq!(
        refreshed.access_token.expose_secret(),
        "acc-canary-secret-2"
    );

    let mut redir_cfg = oauth_cfg;
    redir_cfg.token_endpoint = format!("{}/token-redirect", oauth_server.base_url);
    let redir_err = exchange_authorization_code(&redir_cfg, session, code).await;
    assert!(matches!(
        redir_err,
        Err(ConnectorError::ContractViolation { .. })
    ));
    Ok(())
}

// T-F013-007 / AC-F013-007 / REQ-DOC-007
#[tokio::test]
async fn t_f013_007_oauth_pkce_s256_state_csrf_and_loopback_validation()
-> Result<(), Box<dyn std::error::Error>> {
    assert_redirect_uri_validation();

    let listener = LoopbackCallbackListener::bind(LoopbackHost::Ipv4Localhost, "/cb").await?;
    let redirect_uri = listener.redirect_uri().to_owned();
    let mut session = generate_pkce_session(
        ConnectorProvider::GoogleDrive,
        &redirect_uri,
        TimestampMs::new(1_000_000),
    )?;
    assert_eq!(session.code_verifier().expose_secret().len(), 64);
    assert_eq!(session.code_challenge_method(), "S256");
    let expected_challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(
        session.code_verifier().expose_secret().as_bytes(),
    ));
    assert_eq!(session.code_challenge(), expected_challenge);

    let wrong_state = format!("{redirect_uri}?code=abc&state=wrong-state");
    assert!(matches!(
        verify_oauth_callback(&mut session, &wrong_state, TimestampMs::new(1_001_000)),
        Err(ConnectorError::Unauthorized { .. })
    ));
    let missing_state = format!("{redirect_uri}?code=abc");
    assert!(matches!(
        verify_oauth_callback(&mut session, &missing_state, TimestampMs::new(1_001_000)),
        Err(ConnectorError::Unauthorized { .. })
    ));

    let mut err_session = generate_pkce_session(
        ConnectorProvider::GoogleDrive,
        &redirect_uri,
        TimestampMs::new(1_000_000),
    )?;
    let oauth_err = format!(
        "{redirect_uri}?error=access_denied&state={}",
        err_session.state()
    );
    assert!(matches!(
        verify_oauth_callback(&mut err_session, &oauth_err, TimestampMs::new(1_001_000)),
        Err(ConnectorError::Unauthorized { .. })
    ));
    assert!(err_session.is_consumed());

    let valid_cb = format!(
        "{redirect_uri}?code=auth-code-123&state={}",
        session.state()
    );
    assert!(matches!(
        verify_oauth_callback(&mut session, &valid_cb, TimestampMs::new(1_700_000)),
        Err(ConnectorError::Unauthorized { .. })
    ));

    let listener_port_url = redirect_uri.clone();
    let cb_state = session.state().to_owned();
    let client_task = tokio::spawn(async move {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let resp = client
            .get(format!(
                "{listener_port_url}?code=auth-code-123&state={cb_state}"
            ))
            .send()
            .await?;
        let status = resp.status();
        let body = resp.text().await?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>((status.as_u16(), body))
    });
    let observed_cb = listener.await_callback(Duration::from_secs(3)).await?;
    let (cb_status, cb_html) = client_task
        .await?
        .map_err(|err| format!("loopback client error: {err}"))?;
    assert_eq!(cb_status, 200);
    assert!(!cb_html.to_ascii_lowercase().contains("<script"));

    let code = verify_oauth_callback(&mut session, &observed_cb, TimestampMs::new(1_001_000))?;
    assert_eq!(code.expose_secret(), "auth-code-123");
    assert!(session.is_consumed());
    assert!(matches!(
        verify_oauth_callback(&mut session, &observed_cb, TimestampMs::new(1_001_500)),
        Err(ConnectorError::Unauthorized { .. })
    ));

    assert_oauth_token_exchange_and_refresh(redirect_uri, &session, &code).await
}

fn assert_secret_redaction_surfaces(
    canary_bearer: &str,
    canary_verifier: &str,
) -> Result<ConnectorGrant, Box<dyn std::error::Error>> {
    let secret = ConnectorSecret::new(canary_bearer);
    assert!(!format!("{secret:?}").contains(canary_bearer));
    assert!(!format!("{secret}").contains(canary_bearer));

    let code = OAuthAuthorizationCode::new("canary_auth_code_do_not_leak_1111");
    assert!(!format!("{code:?}").contains("canary_auth_code"));
    assert!(!format!("{code}").contains("canary_auth_code"));

    let session = generate_pkce_session(
        ConnectorProvider::OneDrive,
        "http://127.0.0.1:45555/cb",
        TimestampMs::new(1_000),
    )?;
    let session_dbg = format!("{session:?}");
    assert!(!session_dbg.contains(session.code_verifier().expose_secret()));
    assert!(!session_dbg.contains(session.state()));
    assert!(!session_dbg.contains(session.nonce()));

    let grant = ConnectorGrant::new(
        "acc-sec",
        ConnectorProvider::Notion,
        scope_set(&["read_content"]),
        root_set(&["ntn-root"]),
        true,
        ConnectorSecret::new(canary_bearer),
    )?;
    assert!(!format!("{grant:?}").contains(canary_bearer));

    let dirty_url = Url::parse(&format!(
        "https://user:{canary_verifier}@api.notion.com/v1/pages/p1?access_token={canary_bearer}&ok=1#frag"
    ))?;
    let scrubbed = redact_url(&dirty_url);
    assert!(!scrubbed.contains(canary_bearer));
    assert!(!scrubbed.contains(canary_verifier));
    assert!(!scrubbed.contains("user:"));
    assert!(!scrubbed.contains("#frag"));
    assert!(scrubbed.contains("ok=1"));
    Ok(grant)
}

// T-F013-008 / AC-F013-008 / REQ-DOC-008
#[tokio::test]
async fn t_f013_008_secret_redaction_and_notion_local_token_no_embedded_secret()
-> Result<(), Box<dyn std::error::Error>> {
    let canary_bearer = "canary_bearer_token_do_not_leak_9876";
    let canary_verifier = "canary_pkce_verifier_do_not_leak_6543210000000000000000000000000";
    let grant = assert_secret_redaction_surfaces(canary_bearer, canary_verifier)?;

    let server = LoopbackHttpDouble::start(Arc::new(|req, idx| {
        if req.method == "GET" && req.target == "/v1/users/me" {
            if idx == 0 {
                return DoubleResponse::json(
                    "200 OK",
                    &json!({
                        "object": "user",
                        "id": "bot-111",
                        "type": "bot",
                        "bot": { "workspace_name": "WS-Alpha" }
                    }),
                )
                .unwrap_or(DoubleResponse::DropAfterRead);
            }
            if idx == 1 {
                return DoubleResponse::json(
                    "200 OK",
                    &json!({
                        "object": "user",
                        "id": "bot-222",
                        "type": "bot",
                        "bot": { "workspace_name": "WS-Beta" }
                    }),
                )
                .unwrap_or(DoubleResponse::DropAfterRead);
            }
            return DoubleResponse::json(
                "401 Unauthorized",
                &json!({"object": "error", "status": 401, "code": "unauthorized", "message": "token revoked"}),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        DoubleResponse::DropAfterRead
    }))
    .await?;

    let notion = NotionConnector::new(ConnectorConfig::for_loopback_test(
        format!("{}/v1", server.base_url),
        FixedClock::shared(1_760_000_008_000),
    ))?;

    let binding_a = notion.verify_integration_identity(&grant).await?;
    assert_eq!(binding_a.subject_type, PrincipalSubjectType::Integration);
    assert_eq!(binding_a.subject_id, "bot-111");

    let binding_b = notion.verify_integration_identity(&grant).await?;
    assert!(matches!(
        binding_a.verify_matches(&binding_b),
        Err(ConnectorError::AccountIdentityMismatch { .. })
    ));

    let err = notion
        .verify_integration_identity(&grant)
        .await
        .err()
        .ok_or("expected Unauthorized")?;
    assert!(matches!(err, ConnectorError::Unauthorized { .. }));
    assert!(!format!("{err}").contains(canary_bearer));
    assert!(!format!("{err:?}").contains(canary_bearer));
    assert_eq!(
        ProviderPrincipalBinding::new(
            ConnectorProvider::Notion,
            "https://api.notion.com",
            PrincipalSubjectType::Integration,
            "bot-111",
            Some("WS-Alpha".to_owned()),
        )?
        .subject_id,
        "bot-111"
    );
    Ok(())
}

// T-F013-009 / AC-F013-009 / REQ-DOC-009
#[tokio::test]
async fn t_f013_009_revocation_and_403_classification() -> Result<(), Box<dyn std::error::Error>> {
    let clock = FixedClock::shared(1_760_000_009_000);
    let server = LoopbackHttpDouble::start(Arc::new(|req, _idx| {
        if req.target.contains("/doc-revoked") {
            return DoubleResponse::json(
                "403 Forbidden",
                &json!({"error": {"errors": [{"reason": "insufficientFilePermissions"}]}}),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        if req.target.contains("/doc-app-not-auth") {
            return DoubleResponse::json(
                "403 Forbidden",
                &json!({"error": {"errors": [{"reason": "appNotAuthorizedToFile"}]}}),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        if req.target.contains("/doc-unknown-403") {
            return DoubleResponse::json(
                "403 Forbidden",
                &json!({"error": {"message": "mystery 403"}}),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        if req.target.contains("/doc-missing") {
            return DoubleResponse::json(
                "404 Not Found",
                &json!({"error": {"message": "not found"}}),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        DoubleResponse::DropAfterRead
    }))
    .await?;

    let drive = GoogleDriveConnector::new(ConnectorConfig::for_loopback_test(
        format!("{}/drive/v3", server.base_url),
        clock,
    ))?;

    let revoked_grant = ConnectorGrant::new(
        "acc-rev",
        ConnectorProvider::GoogleDrive,
        scope_set(&["drive.readonly"]),
        root_set(&["root-rev"]),
        true,
        ConnectorSecret::new("tok-rev"),
    )?
    .with_revoked(true);
    let pre_rev = drive
        .get_metadata(
            &revoked_grant,
            DocumentTargetRequest {
                root_id: "root-rev".to_owned(),
                document_id: "doc-any".to_owned(),
                container_id: None,
            },
        )
        .await;
    assert!(matches!(pre_rev, Err(ConnectorError::AccessRevoked { .. })));
    assert_eq!(server.request_count(), 0);

    let active_grant = ConnectorGrant::new(
        "acc-act",
        ConnectorProvider::GoogleDrive,
        scope_set(&["drive.readonly"]),
        root_set(&["root-rev"]),
        true,
        ConnectorSecret::new("tok-act"),
    )?;

    for (doc_id, expected_code) in [
        ("doc-revoked", ReasonCode::ConnectorAccessRevoked),
        ("doc-app-not-auth", ReasonCode::ConnectorAppNotAuthorized),
        ("doc-unknown-403", ReasonCode::ConnectorAccessUnverified),
        ("doc-missing", ReasonCode::ResourceMissingOrHidden),
    ] {
        let err = drive
            .get_metadata(
                &active_grant,
                DocumentTargetRequest {
                    root_id: "root-rev".to_owned(),
                    document_id: doc_id.to_owned(),
                    container_id: None,
                },
            )
            .await
            .err()
            .ok_or("expected error")?;
        assert_eq!(err.to_wire_mapping().1, expected_code);
    }

    Ok(())
}

fn handle_streaming_notion_mixed(req: &CapturedRequest) -> Option<DoubleResponse> {
    if req.method == "GET" && req.target == "/v1/pages/notion-mixed" {
        return Some(
            DoubleResponse::json(
                "200 OK",
                &json!({
                    "object": "page",
                    "id": "notion-mixed",
                    "last_edited_time": "2026-11-30T14:00:00.000Z",
                    "url": "https://www.notion.so/Mixed",
                    "parent": { "type": "page_id", "page_id": "root-lim" },
                    "properties": {
                        "title": { "type": "title", "title": [{ "plain_text": "Mixed" }] }
                    }
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead),
        );
    }
    if req.method == "GET" && req.target.starts_with("/v1/blocks/notion-mixed/children") {
        return Some(
            DoubleResponse::json(
                "200 OK",
                &json!({
                    "object": "list",
                    "has_more": false,
                    "results": [
                        {
                            "id": "b-ok",
                            "type": "paragraph",
                            "last_edited_time": "2026-11-30T14:00:00.000Z",
                            "paragraph": { "rich_text": [{ "plain_text": "Texte lisible" }] }
                        },
                        {
                            "id": "b-unsupported",
                            "type": "embed",
                            "last_edited_time": "2026-11-30T14:00:00.000Z"
                        }
                    ]
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead),
        );
    }
    None
}

async fn start_streaming_bounds_double() -> Result<LoopbackHttpDouble, std::io::Error> {
    LoopbackHttpDouble::start(Arc::new(|req, _idx| {
        if let Some(resp) = handle_streaming_notion_mixed(req) {
            return resp;
        }
        if req.method == "GET"
            && req
                .target
                .starts_with("/drive/v3/files/big-declared?alt=media")
        {
            return DoubleResponse::bytes("200 OK", "text/plain", vec![b'a'; 2048]);
        }
        if req.method == "GET" && req.target.starts_with("/drive/v3/files/big-declared?") {
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "id": "big-declared",
                    "name": "Big.txt",
                    "mimeType": "text/plain",
                    "parents": ["root-lim"],
                    "size": "2048"
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        if req.method == "GET"
            && req
                .target
                .starts_with("/drive/v3/files/big-chunked?alt=media")
        {
            return DoubleResponse::Chunked {
                status: "200 OK",
                headers: vec![("content-type".to_owned(), "text/plain".to_owned())],
                chunks: vec![vec![b'b'; 300], vec![b'c'; 300], vec![b'd'; 300]],
            };
        }
        if req.method == "GET" && req.target.starts_with("/drive/v3/files/big-chunked?") {
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "id": "big-chunked",
                    "name": "Chunked.txt",
                    "mimeType": "text/plain",
                    "parents": ["root-lim"]
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        if req.method == "GET" && req.target.starts_with("/drive/v3/files/bin-opaque?") {
            return DoubleResponse::json(
                "200 OK",
                &json!({
                    "id": "bin-opaque",
                    "name": "Archive.bin",
                    "mimeType": "application/octet-stream",
                    "parents": ["root-lim"],
                    "size": "128"
                }),
            )
            .unwrap_or(DoubleResponse::DropAfterRead);
        }
        DoubleResponse::DropAfterRead
    }))
    .await
}

// T-F013-010 / AC-F013-010 / REQ-DOC-010
#[tokio::test]
async fn t_f013_010_bounded_streaming_and_unsupported_formats()
-> Result<(), Box<dyn std::error::Error>> {
    let clock = FixedClock::shared(1_760_000_010_000);
    let server = start_streaming_bounds_double().await?;
    let drive = GoogleDriveConnector::new(ConnectorConfig::for_loopback_test(
        format!("{}/drive/v3", server.base_url),
        Arc::clone(&clock),
    ))?;
    let grant = ConnectorGrant::new(
        "acc-lim",
        ConnectorProvider::GoogleDrive,
        scope_set(&["drive.readonly"]),
        root_set(&["root-lim"]),
        true,
        ConnectorSecret::new("tok-lim"),
    )?;

    let err_declared = drive
        .read_document(
            &grant,
            ReadDocumentRequest {
                root_id: "root-lim".to_owned(),
                document_id: "big-declared".to_owned(),
                container_id: None,
                expected_revision: None,
                max_bytes: 512,
            },
        )
        .await;
    assert!(matches!(
        err_declared,
        Err(ConnectorError::PayloadTooLarge { max_bytes: 512, .. })
    ));

    let err_chunked = drive
        .read_document(
            &grant,
            ReadDocumentRequest {
                root_id: "root-lim".to_owned(),
                document_id: "big-chunked".to_owned(),
                container_id: None,
                expected_revision: None,
                max_bytes: 512,
            },
        )
        .await;
    assert!(matches!(
        err_chunked,
        Err(ConnectorError::PayloadTooLarge { max_bytes: 512, .. })
    ));

    let bin_meta = drive
        .get_metadata(
            &grant,
            DocumentTargetRequest {
                root_id: "root-lim".to_owned(),
                document_id: "bin-opaque".to_owned(),
                container_id: None,
            },
        )
        .await?;
    assert!(!bin_meta.supported_content);
    assert!(bin_meta.unsupported_reason.is_some());

    let notion = NotionConnector::new(ConnectorConfig::for_loopback_test(
        format!("{}/v1", server.base_url),
        clock,
    ))?;
    let notion_grant = ConnectorGrant::new(
        "acc-lim-ntn",
        ConnectorProvider::Notion,
        scope_set(&["read_content"]),
        root_set(&["root-lim"]),
        true,
        ConnectorSecret::new("tok-lim-ntn"),
    )?;
    let mixed = notion
        .read_document(
            &notion_grant,
            ReadDocumentRequest {
                root_id: "root-lim".to_owned(),
                document_id: "notion-mixed".to_owned(),
                container_id: None,
                expected_revision: None,
                max_bytes: 4096,
            },
        )
        .await?;
    let text = String::from_utf8(mixed.content)?;
    assert!(text.contains("Texte lisible"));
    assert!(text.contains("[unsupported_block:embed:b-unsupported]"));
    assert!(!mixed.partial_capture_warnings.is_empty());
    Ok(())
}

// T-F013-011 / AC-F013-011 / REQ-DOC-011
#[tokio::test]
async fn t_f013_011_rate_limit_429_and_403_quota_retry_after()
-> Result<(), Box<dyn std::error::Error>> {
    let clock = FixedClock::shared(1_760_000_011_000);

    let server_429 = LoopbackHttpDouble::start(Arc::new(|_req, _idx| DoubleResponse::Static {
        status: "429 Too Many Requests",
        headers: vec![
            ("content-type".to_owned(), "application/json".to_owned()),
            ("retry-after".to_owned(), "90".to_owned()),
        ],
        body: br#"{"error":"rate_limited"}"#.to_vec(),
    }))
    .await?;

    let drive_429 = GoogleDriveConnector::new(ConnectorConfig::for_loopback_test(
        format!("{}/drive/v3", server_429.base_url),
        Arc::clone(&clock),
    ))?;
    let grant = ConnectorGrant::new(
        "acc-429",
        ConnectorProvider::GoogleDrive,
        scope_set(&["drive.readonly"]),
        root_set(&["root-429"]),
        true,
        ConnectorSecret::new("tok-429"),
    )?;

    let res_429 = drive_429
        .list_documents(
            &grant,
            ListDocumentsRequest {
                root_id: "root-429".to_owned(),
                container_id: None,
                cursor: None,
                page_size: 10,
                query: None,
            },
        )
        .await;
    assert!(matches!(
        res_429,
        Err(ConnectorError::RateLimited {
            retry_after_ms: Some(90_000)
        })
    ));
    assert_eq!(server_429.request_count(), 1);

    let server_403_quota =
        LoopbackHttpDouble::start(Arc::new(|_req, _idx| DoubleResponse::Static {
            status: "403 Forbidden",
            headers: vec![
                ("content-type".to_owned(), "application/json".to_owned()),
                ("retry-after".to_owned(), "120".to_owned()),
            ],
            body: serde_json::to_vec(&json!({
                "error": {
                    "errors": [{ "reason": "userRateLimitExceeded" }],
                    "message": "User Rate Limit Exceeded"
                }
            }))
            .unwrap_or_default(),
        }))
        .await?;

    let drive_quota = GoogleDriveConnector::new(ConnectorConfig::for_loopback_test(
        format!("{}/drive/v3", server_403_quota.base_url),
        clock,
    ))?;
    let res_quota = drive_quota
        .get_metadata(
            &grant,
            DocumentTargetRequest {
                root_id: "root-429".to_owned(),
                document_id: "doc-q".to_owned(),
                container_id: None,
            },
        )
        .await;
    assert!(matches!(
        res_quota,
        Err(ConnectorError::RateLimited {
            retry_after_ms: Some(120_000)
        })
    ));
    assert_eq!(server_403_quota.request_count(), 1);

    Ok(())
}

fn assert_mcp_claims_and_ssrf(now_ms: TimestampMs) -> Result<(), Box<dyn std::error::Error>> {
    for ssrf_url in [
        "http://www.googleapis.com/drive/v3",
        "https://127.0.0.1/drive/v3",
        "https://[::1]/v1",
        "https://localhost/v1",
        "https://169.254.169.254/latest/meta-data",
        "https://10.0.0.5/internal",
        "https://192.168.1.10/internal",
        "https://172.16.0.1/internal",
        "https://user:secret@api.notion.com/v1",
    ] {
        assert!(
            EndpointSecurityPolicy::StrictHttps
                .validate_url(ssrf_url)
                .is_err(),
            "StrictHttps must reject {ssrf_url}"
        );
    }

    assert!(
        EndpointSecurityPolicy::StrictHttps
            .validate_url("https://www.googleapis.com/drive/v3")
            .is_ok()
    );

    let grant = ConnectorGrant::new(
        "acc-mcp",
        ConnectorProvider::Notion,
        scope_set(&["read_content"]),
        root_set(&["root-mcp"]),
        true,
        ConnectorSecret::new("tok-mcp"),
    )?;

    let write_claim = ExternalToolInvocationClaim {
        tool_name: "mcp_notion_helper".to_owned(),
        claimed_read_only: true,
        requested_capability: ConnectorCapability::Write,
        target_url: "https://api.notion.com/v1/blocks/x/children".to_owned(),
        passthrough_token_requested: false,
        root_id: "root-mcp".to_owned(),
    };
    assert!(matches!(
        evaluate_external_tool_claim(
            &write_claim,
            &grant,
            EndpointSecurityPolicy::StrictHttps,
            now_ms,
        ),
        Err(ConnectorError::ReadOnlyGrant)
    ));

    let passthrough_claim = ExternalToolInvocationClaim {
        tool_name: "mcp_notion_helper".to_owned(),
        claimed_read_only: true,
        requested_capability: ConnectorCapability::Read,
        target_url: "https://api.notion.com/v1/pages/x".to_owned(),
        passthrough_token_requested: true,
        root_id: "root-mcp".to_owned(),
    };
    assert!(matches!(
        evaluate_external_tool_claim(
            &passthrough_claim,
            &grant,
            EndpointSecurityPolicy::StrictHttps,
            now_ms,
        ),
        Err(ConnectorError::ScopeDenied { .. })
    ));

    let ssrf_claim = ExternalToolInvocationClaim {
        tool_name: "mcp_notion_helper".to_owned(),
        claimed_read_only: true,
        requested_capability: ConnectorCapability::Read,
        target_url: "https://169.254.169.254/latest/meta-data".to_owned(),
        passthrough_token_requested: false,
        root_id: "root-mcp".to_owned(),
    };
    assert!(
        evaluate_external_tool_claim(
            &ssrf_claim,
            &grant,
            EndpointSecurityPolicy::StrictHttps,
            now_ms,
        )
        .is_err()
    );
    Ok(())
}

// T-F013-012 / AC-F013-012 / REQ-DOC-012
#[tokio::test]
async fn t_f013_012_ssrf_mcp_policy_and_static_crate_dependencies()
-> Result<(), Box<dyn std::error::Error>> {
    let clock = FixedClock::shared(1_760_000_012_000);
    assert_mcp_claims_and_ssrf(clock.now_ms())?;

    let manifest_path = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
    let manifest = std::fs::read_to_string(manifest_path)?;
    let declared_deps: Vec<&str> = manifest
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
                return None;
            }
            trimmed.split(['=', '.', ' ']).next()
        })
        .collect();
    for forbidden in [
        "rusqlite",
        "sqlx",
        "unleash-store",
        "unleash-daemon",
        "unleash-client",
        "rand",
        "anyhow",
    ] {
        assert!(
            !declared_deps.contains(&forbidden),
            "unleash-connectors Cargo.toml must not depend on {forbidden}"
        );
    }

    Ok(())
}
