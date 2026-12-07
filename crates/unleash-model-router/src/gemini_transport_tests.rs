// SPDX-License-Identifier: Apache-2.0
//! Ephemeral `tokio-rustls` HTTPS integration tests for native Google Gemini transport (`ADR-28` Axe B, `INV-052`).

use std::collections::BTreeSet;
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use secrecy::SecretString;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use tokio_rustls::{TlsAcceptor, rustls::ServerConfig, server::TlsStream};
use unleash_action_broker::{
    ActionBroker, ActionIntent, ActionProvenance, ActionSubject, AuthorityLayer,
    AuthorizationOutcome, BoxFuture, BrokerConfig, BrokerJournalEntry, BrokerJournalError,
    BrokerJournalPort, EffectsClass, IsolationMode, IsolationRequirements,
    LocalAuthorityFallbackPolicy, NormalizedResourceRef, ScopeKind, SecretStore,
    compute_effective_authority,
};
use unleash_domain::{
    ActionId, ActionState, ActorId, AuthorityGeneration, DaemonEpoch, DataLocality, Fence,
    LineageFence, ModelPolicy, ReconcileStrategy, Revision, SecretRef, Sha256Digest, TimestampMs,
};
use unleash_testkit::{
    BrokerExecutionSpy, DeterministicIdGenerator, ManualClock, ManualClockTimer,
    SecretResolutionSpy, TestIsolationProbe,
};

use crate::gemini::{
    GeminiFunctionDeclaration, GeminiGenerateRequestBody, GeminiOutcome, GeminiThoughtSignature,
    GeminiTool, GeminiUsage, ThinkingConfig, ThinkingLevel,
};
use crate::gemini_transport::{
    GEMINI_STREAM_VERB, GeminiAuthMode, GeminiCredential, GeminiRequest, GeminiTransport,
    GeminiTransportConfig, GeminiTransportError, build_gemini_generate_url,
    build_gemini_inventory_url, execute_gemini, output_value, validate_gemini_url,
};
use crate::provider_answer::ProviderRefusal;
use crate::transport::{BrokerDispatch, ProfileRef, RetryAfter};
use crate::transport_tests::TlsFixture;

type TestResult = Result<(), Box<dyn Error>>;

const CANARY_API_KEY: &str = "AIzaSy-CANARY-UNLEASH-GEMINI-SECRET-987654321";
const CANARY_VERTEX_TOKEN: &str = "ya29.CANARY-VERTEX-OAUTH-BEARER-SECRET-123456";

#[derive(Clone)]
enum MockReply {
    Sse {
        body: String,
        extra_headers: String,
    },
    Json {
        status: &'static str,
        body: String,
        extra_headers: String,
    },
    CutSse {
        partial_body: String,
    },
    Redirect {
        location: String,
    },
}

struct EphemeralHttpsServer {
    port: u16,
    done: watch::Sender<bool>,
    captures: Arc<Mutex<Vec<Vec<u8>>>>,
    task: JoinHandle<Result<(), std::io::Error>>,
}

impl EphemeralHttpsServer {
    async fn start(tls: Arc<ServerConfig>, reply: MockReply) -> Result<Self, Box<dyn Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let (done, mut stop) = watch::channel(false);
        let captures = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&captures);
        let task = tokio::spawn(async move {
            let mut clients = JoinSet::new();
            loop {
                tokio::select! {
                    result = listener.accept() => {
                        let (stream, _) = result?;
                        let tls = Arc::clone(&tls);
                        let reply = reply.clone();
                        let captures = Arc::clone(&observed);
                        let stop = stop.clone();
                        clients.spawn(async move {
                            handle_connection(stream, tls, reply, captures, stop).await
                        });
                    }
                    _ = stop.changed() => break,
                }
            }
            drop(listener);
            while let Some(res) = clients.join_next().await {
                res.map_err(std::io::Error::other)??;
            }
            Ok(())
        });
        Ok(Self {
            port,
            done,
            captures,
            task,
        })
    }

    fn request_count(&self) -> usize {
        self.captures.lock().map_or(usize::MAX, |reqs| reqs.len())
    }

    async fn finish(self) -> Result<Vec<Vec<u8>>, Box<dyn Error>> {
        self.done.send_replace(true);
        tokio::time::timeout(Duration::from_secs(5), self.task).await???;
        Ok(self
            .captures
            .lock()
            .map_err(|_| "capture lock poisoned")?
            .clone())
    }
}

async fn read_http_request(
    stream: &mut TlsStream<TcpStream>,
    pending: &mut Vec<u8>,
) -> Result<Option<Vec<u8>>, std::io::Error> {
    loop {
        if let Some(end) = pending.windows(4).position(|w| w == b"\r\n\r\n") {
            let header =
                String::from_utf8_lossy(pending.get(..end).ok_or(std::io::ErrorKind::InvalidData)?);
            let length = header
                .lines()
                .find_map(|line| {
                    line.split_once(':')
                        .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            let complete = end
                .checked_add(4)
                .and_then(|n| n.checked_add(length))
                .ok_or(std::io::ErrorKind::InvalidData)?;
            if complete > 262_144 {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            if pending.len() >= complete {
                return Ok(Some(pending.drain(..complete).collect()));
            }
        }
        let mut buf = [0_u8; 4096];
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            return Ok(None);
        }
        pending.extend_from_slice(buf.get(..n).ok_or(std::io::ErrorKind::InvalidData)?);
    }
}

async fn handle_connection(
    tcp: TcpStream,
    tls: Arc<ServerConfig>,
    reply: MockReply,
    captures: Arc<Mutex<Vec<Vec<u8>>>>,
    mut done: watch::Receiver<bool>,
) -> Result<(), std::io::Error> {
    let Ok(Ok(mut stream)) =
        tokio::time::timeout(Duration::from_secs(3), TlsAcceptor::from(tls).accept(tcp)).await
    else {
        return Ok(());
    };
    let mut pending = Vec::new();
    let req = tokio::select! {
        r = read_http_request(&mut stream, &mut pending) => r,
        _ = done.changed() => return Ok(()),
    };
    let Some(bytes) = req? else {
        return Ok(());
    };
    captures
        .lock()
        .map_err(|_| std::io::Error::other("capture lock"))?
        .push(bytes);

    match &reply {
        MockReply::Sse {
            body,
            extra_headers,
        } => {
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).await?;
            stream.flush().await?;
        }
        MockReply::Json {
            status,
            body,
            extra_headers,
        } => {
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).await?;
            stream.flush().await?;
        }
        MockReply::CutSse { partial_body } => {
            let declared = partial_body.len() + 200;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {declared}\r\nConnection: close\r\n\r\n{partial_body}"
            );
            stream.write_all(resp.as_bytes()).await?;
            stream.flush().await?;
            stream.shutdown().await?;
        }
        MockReply::Redirect { location } => {
            let resp = format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(resp.as_bytes()).await?;
            stream.flush().await?;
        }
    }
    Ok(())
}

fn split_request(raw: &[u8]) -> Result<(String, String, String), Box<dyn Error>> {
    let text = std::str::from_utf8(raw)?;
    let (headers_block, body) = text.split_once("\r\n\r\n").ok_or("missing header split")?;
    let request_line = headers_block.lines().next().ok_or("missing request line")?;
    Ok((
        request_line.to_owned(),
        headers_block.to_lowercase(),
        body.to_owned(),
    ))
}

fn sample_sse_response() -> String {
    format!(
        "data: {}\n\ndata: {}\n\n",
        json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        { "thought": true, "text": "Checking.", "thoughtSignature": "sig_live_001" },
                        { "text": "Hello from " }
                    ]
                }
            }],
            "usageMetadata": { "promptTokenCount": 14, "thoughtsTokenCount": 6 },
            "modelVersion": "gemini-neon",
            "responseId": "resp_stream_1"
        }),
        json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{ "text": "Gemini Neon!" }]
                },
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 14,
                "candidatesTokenCount": 4,
                "cachedContentTokenCount": 3,
                "thoughtsTokenCount": 6,
                "totalTokenCount": 24
            },
            "modelVersion": "gemini-neon",
            "responseId": "resp_stream_1"
        })
    )
}

#[tokio::test]
async fn streaming_generate_uses_x_goog_api_key_header_and_zero_key_in_uri() -> TestResult {
    let tls = TlsFixture::new()?;
    let server = EphemeralHttpsServer::start(
        tls.server.clone(),
        MockReply::Sse {
            body: sample_sse_response(),
            extra_headers: "x-goog-request-id: req-gemini-42\r\n".to_owned(),
        },
    )
    .await?;

    let transport = GeminiTransport::new(
        GeminiTransportConfig::new(
            format!("https://localhost:{}", server.port),
            GeminiAuthMode::GoogleApiKey,
        )
        .with_custom_ca_certs(vec![tls.ca.clone()]),
    )?;
    let cred = GeminiCredential::new(CANARY_API_KEY)?;
    let req = GeminiGenerateRequestBody::from_user_text("Say hello").with_thinking_config(
        ThinkingConfig {
            thinking_budget: Some(1024),
            thinking_level: Some(ThinkingLevel::Medium),
            include_thoughts: Some(true),
        },
    );

    let resp = transport
        .stream_generate("gemini-neon", &req, &cred)
        .await?;
    assert_eq!(resp.response_id.as_deref(), Some("resp_stream_1"));
    assert_eq!(resp.provider_request_id.as_deref(), Some("req-gemini-42"));
    assert_eq!(resp.divergence, None);
    assert_eq!(
        resp.outcome,
        GeminiOutcome::Complete {
            text: "Hello from Gemini Neon!".to_owned(),
            tool_calls: Vec::new(),
            thought_signatures: vec![GeminiThoughtSignature {
                tool_call_index: None,
                signature: "sig_live_001".to_owned(),
            }],
            usage: GeminiUsage {
                prompt_tokens: Some(14),
                candidates_tokens: Some(4),
                cached_content_tokens: Some(3),
                thoughts_tokens: Some(6),
                total_tokens: Some(24),
            },
            model_version: Some("gemini-neon".to_owned()),
        }
    );

    let captured = server.finish().await?;
    assert_eq!(captured.len(), 1);
    let (req_line, headers, body_str) =
        split_request(captured.first().ok_or("missing captured request")?)?;
    assert_eq!(
        req_line,
        "POST /v1beta/models/gemini-neon:streamGenerateContent?alt=sse HTTP/1.1"
    );
    assert!(!req_line.to_lowercase().contains("key="));
    assert!(headers.contains(&format!(
        "x-goog-api-key: {}",
        CANARY_API_KEY.to_lowercase()
    )));
    assert!(!headers.contains("authorization:"));
    assert!(!body_str.contains(CANARY_API_KEY));
    let parsed_body: Value = serde_json::from_str(&body_str)?;
    assert_eq!(
        parsed_body.pointer("/generationConfig/thinkingConfig/thinkingLevel"),
        Some(&json!("MEDIUM"))
    );
    Ok(())
}

#[tokio::test]
async fn vertex_ai_bearer_mode_routes_regional_prefix_with_authorization_header() -> TestResult {
    let tls = TlsFixture::new()?;
    let server = EphemeralHttpsServer::start(
        tls.server.clone(),
        MockReply::Sse {
            body: sample_sse_response().replace("gemini-neon", "gemini-carbon"),
            extra_headers: String::new(),
        },
    )
    .await?;

    let vertex_base = format!(
        "https://localhost:{}/v1/projects/acme-proj/locations/europe-west4/publishers/google",
        server.port
    );
    let transport = GeminiTransport::new(
        GeminiTransportConfig::new(vertex_base, GeminiAuthMode::VertexBearer)
            .with_custom_ca_certs(vec![tls.ca.clone()]),
    )?;
    let cred = GeminiCredential::new(CANARY_VERTEX_TOKEN)?;
    let req = GeminiGenerateRequestBody::from_user_text("Ping Vertex");

    let resp = transport
        .stream_generate("gemini-carbon", &req, &cred)
        .await?;
    assert!(matches!(resp.outcome, GeminiOutcome::Complete { .. }));

    let captured = server.finish().await?;
    assert_eq!(captured.len(), 1);
    let (req_line, headers, _) = split_request(captured.first().ok_or("missing vertex request")?)?;
    assert_eq!(
        req_line,
        "POST /v1/projects/acme-proj/locations/europe-west4/publishers/google/models/gemini-carbon:streamGenerateContent?alt=sse HTTP/1.1"
    );
    assert!(!req_line.to_lowercase().contains("key="));
    assert!(headers.contains(&format!(
        "authorization: bearer {}",
        CANARY_VERTEX_TOKEN.to_lowercase()
    )));
    assert!(!headers.contains("x-goog-api-key:"));
    Ok(())
}

#[tokio::test]
async fn non_streaming_generate_content_decodes_tools_and_thought_signature() -> TestResult {
    let tls = TlsFixture::new()?;
    let reply_json = json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [{
                    "functionCall": {
                        "name": "lookup_order",
                        "args": { "order_id": "ORD-77" }
                    },
                    "thoughtSignature": "sig_ns_tool_77"
                }]
            },
            "finishReason": "STOP"
        }],
        "usageMetadata": {
            "promptTokenCount": 25,
            "candidatesTokenCount": 11,
            "thoughtsTokenCount": 9,
            "totalTokenCount": 45
        },
        "modelVersion": "gemini-2.5-flash",
        "responseId": "resp_ns_77"
    });
    let server = EphemeralHttpsServer::start(
        tls.server.clone(),
        MockReply::Json {
            status: "200 OK",
            body: reply_json.to_string(),
            extra_headers: String::new(),
        },
    )
    .await?;

    let transport = GeminiTransport::new(
        GeminiTransportConfig::new(
            format!("https://localhost:{}", server.port),
            GeminiAuthMode::GoogleApiKey,
        )
        .with_custom_ca_certs(vec![tls.ca.clone()]),
    )?;
    let cred = GeminiCredential::new(CANARY_API_KEY)?;
    let req = GeminiGenerateRequestBody::from_user_text("Lookup order ORD-77").with_tools(vec![
        GeminiTool {
            function_declarations: vec![GeminiFunctionDeclaration {
                name: "lookup_order".to_owned(),
                description: Some("Lookup an order by ID".to_owned()),
                parameters: Some(json!({
                    "type": "object",
                    "properties": { "order_id": { "type": "string" } },
                    "required": ["order_id"],
                    "additionalProperties": false
                })),
            }],
        },
    ]);

    let resp = transport.generate("gemini-2.5-flash", &req, &cred).await?;
    let GeminiOutcome::Complete {
        tool_calls,
        thought_signatures,
        usage,
        model_version,
        ..
    } = resp.outcome
    else {
        return Err("expected Complete non-streaming outcome".into());
    };
    assert_eq!(model_version.as_deref(), Some("gemini-2.5-flash"));
    assert_eq!(usage.thoughts_tokens, Some(9));
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(
        tool_calls.first().map(|t| t.name.as_str()),
        Some("lookup_order")
    );
    assert_eq!(
        thought_signatures,
        vec![GeminiThoughtSignature {
            tool_call_index: Some(0),
            signature: "sig_ns_tool_77".to_owned(),
        }]
    );

    let captured = server.finish().await?;
    let (req_line, headers, _) = split_request(captured.first().ok_or("missing ns request")?)?;
    assert_eq!(
        req_line,
        "POST /v1beta/models/gemini-2.5-flash:generateContent HTTP/1.1"
    );
    assert!(!req_line.contains('?'));
    assert!(headers.contains("x-goog-api-key:"));
    Ok(())
}

#[tokio::test]
async fn passive_inventory_get_v1beta_models_decodes_gemini_models_inventory() -> TestResult {
    let tls = TlsFixture::new()?;
    let inventory_json = json!({
        "models": [
            {
                "name": "models/gemini-neon",
                "displayName": "Gemini Neon",
                "version": "001",
                "inputTokenLimit": 1_048_576,
                "outputTokenLimit": 65_536,
                "supportedGenerationMethods": ["generateContent", "streamGenerateContent"],
                "temperature": 1.0
            },
            {
                "name": "models/gemini-2.5-flash-lite",
                "displayName": "Gemini 2.5 Flash-Lite",
                "inputTokenLimit": 1_048_576,
                "outputTokenLimit": 8192,
                "supportedGenerationMethods": ["generateContent"]
            }
        ],
        "nextPageToken": "page_2_opaque"
    });
    let server = EphemeralHttpsServer::start(
        tls.server.clone(),
        MockReply::Json {
            status: "200 OK",
            body: inventory_json.to_string(),
            extra_headers: String::new(),
        },
    )
    .await?;

    let transport = GeminiTransport::new(
        GeminiTransportConfig::new(
            format!("https://localhost:{}", server.port),
            GeminiAuthMode::GoogleApiKey,
        )
        .with_custom_ca_certs(vec![tls.ca.clone()]),
    )?;
    let cred = GeminiCredential::new(CANARY_API_KEY)?;

    let inventory = transport.list_models(&cred).await?;
    assert_eq!(inventory.models.len(), 2);
    let first = inventory.models.first().ok_or("missing first model")?;
    assert_eq!(first.name, "models/gemini-neon");
    assert_eq!(first.short_id(), "gemini-neon");
    assert_eq!(first.input_token_limit, Some(1_048_576));
    assert_eq!(inventory.next_page_token.as_deref(), Some("page_2_opaque"));

    let captured = server.finish().await?;
    assert_eq!(captured.len(), 1);
    let (req_line, headers, _) = split_request(captured.first().ok_or("missing GET")?)?;
    assert_eq!(req_line, "GET /v1beta/models HTTP/1.1");
    assert!(!req_line.contains('?'));
    assert!(headers.contains(&format!(
        "x-goog-api-key: {}",
        CANARY_API_KEY.to_lowercase()
    )));
    Ok(())
}

#[tokio::test]
async fn http_4xx_refusals_map_cleanly_without_retries() -> TestResult {
    let refusal_cases = [
        (
            "401 Unauthorized",
            401_u16,
            ProviderRefusal::AuthenticationRefused,
        ),
        ("403 Forbidden", 403_u16, ProviderRefusal::AccessRefused),
        ("400 Bad Request", 400_u16, ProviderRefusal::RequestRejected),
        ("404 Not Found", 404_u16, ProviderRefusal::ModelUnavailable),
        (
            "422 Unprocessable Entity",
            422_u16,
            ProviderRefusal::RequestRejected,
        ),
    ];
    for (status_line, code, expected_refusal) in refusal_cases {
        let tls = TlsFixture::new()?;
        let server = EphemeralHttpsServer::start(
            tls.server.clone(),
            MockReply::Json {
                status: status_line,
                body: json!({"error": {"message": "rejected"}}).to_string(),
                extra_headers: String::new(),
            },
        )
        .await?;
        let transport = GeminiTransport::new(
            GeminiTransportConfig::new(
                format!("https://localhost:{}", server.port),
                GeminiAuthMode::GoogleApiKey,
            )
            .with_custom_ca_certs(vec![tls.ca.clone()]),
        )?;
        let cred = GeminiCredential::new(CANARY_API_KEY)?;
        let req = GeminiGenerateRequestBody::from_user_text("hi");
        let err = transport
            .stream_generate("gemini-2.5-pro", &req, &cred)
            .await
            .err()
            .ok_or("expected refusal error")?;
        assert_eq!(
            err,
            GeminiTransportError::ProviderRefused {
                status: code,
                refusal: expected_refusal,
            }
        );
        assert_eq!(server.finish().await?.len(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn http_429_rate_limit_parses_retry_after_without_retry() -> TestResult {
    for (retry_header, expected) in [
        ("7", RetryAfter::Seconds(7)),
        ("305", RetryAfter::BeyondLimit),
        ("invalid-date", RetryAfter::Unavailable),
    ] {
        let tls = TlsFixture::new()?;
        let server = EphemeralHttpsServer::start(
            tls.server.clone(),
            MockReply::Json {
                status: "429 Too Many Requests",
                body: String::new(),
                extra_headers: format!("Retry-After: {retry_header}\r\n"),
            },
        )
        .await?;
        let transport = GeminiTransport::new(
            GeminiTransportConfig::new(
                format!("https://localhost:{}", server.port),
                GeminiAuthMode::GoogleApiKey,
            )
            .with_custom_ca_certs(vec![tls.ca.clone()]),
        )?;
        let cred = GeminiCredential::new(CANARY_API_KEY)?;
        let req = GeminiGenerateRequestBody::from_user_text("hi");
        let err = transport
            .stream_generate("gemini-2.5-pro", &req, &cred)
            .await
            .err()
            .ok_or("expected 429 error")?;
        assert_eq!(
            err,
            GeminiTransportError::RateLimited {
                retry_after: expected,
            }
        );
        assert_eq!(server.finish().await?.len(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn http_500_cut_stream_and_redirect_map_to_outcome_unknown() -> TestResult {
    let cred = GeminiCredential::new(CANARY_API_KEY)?;
    let req = GeminiGenerateRequestBody::from_user_text("hi");

    // 500 Internal Server Error -> OutcomeUnknown, zero retries.
    let tls = TlsFixture::new()?;
    let server_500 = EphemeralHttpsServer::start(
        tls.server.clone(),
        MockReply::Json {
            status: "500 Internal Server Error",
            body: String::new(),
            extra_headers: String::new(),
        },
    )
    .await?;
    let transport = GeminiTransport::new(
        GeminiTransportConfig::new(
            format!("https://localhost:{}", server_500.port),
            GeminiAuthMode::GoogleApiKey,
        )
        .with_custom_ca_certs(vec![tls.ca.clone()]),
    )?;
    let err_500 = transport
        .stream_generate("gemini-2.5-pro", &req, &cred)
        .await
        .err()
        .ok_or("expected 500 error")?;
    assert!(matches!(
        err_500,
        GeminiTransportError::OutcomeUnknown { .. }
    ));
    assert_eq!(server_500.finish().await?.len(), 1);

    // Mid-stream disconnect -> OutcomeUnknown, never Complete.
    let tls_cut = TlsFixture::new()?;
    let server_cut = EphemeralHttpsServer::start(
        tls_cut.server.clone(),
        MockReply::CutSse {
            partial_body: format!(
                "data: {}\n\n",
                json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": "cut" }] } }] })
            ),
        },
    )
    .await?;
    let transport_cut = GeminiTransport::new(
        GeminiTransportConfig::new(
            format!("https://localhost:{}", server_cut.port),
            GeminiAuthMode::GoogleApiKey,
        )
        .with_custom_ca_certs(vec![tls_cut.ca.clone()]),
    )?;
    let err_cut = transport_cut
        .stream_generate("gemini-2.5-pro", &req, &cred)
        .await
        .err()
        .ok_or("expected cut error")?;
    assert!(matches!(
        err_cut,
        GeminiTransportError::OutcomeUnknown { .. }
    ));
    assert_eq!(server_cut.finish().await?.len(), 1);

    // 307 Redirect is never followed (API key never forwarded to another host).
    let tls_redir = TlsFixture::new()?;
    let dest = EphemeralHttpsServer::start(
        tls_redir.server.clone(),
        MockReply::Sse {
            body: sample_sse_response(),
            extra_headers: String::new(),
        },
    )
    .await?;
    let src = EphemeralHttpsServer::start(
        tls_redir.server.clone(),
        MockReply::Redirect {
            location: format!(
                "https://localhost:{}/v1beta/models/gemini-neon:streamGenerateContent?alt=sse",
                dest.port
            ),
        },
    )
    .await?;
    let transport_redir = GeminiTransport::new(
        GeminiTransportConfig::new(
            format!("https://localhost:{}", src.port),
            GeminiAuthMode::GoogleApiKey,
        )
        .with_custom_ca_certs(vec![tls_redir.ca.clone()]),
    )?;
    let err_redir = transport_redir
        .stream_generate("gemini-neon", &req, &cred)
        .await
        .err()
        .ok_or("expected redirect rejection")?;
    assert!(matches!(
        err_redir,
        GeminiTransportError::OutcomeUnknown { .. }
    ));
    assert_eq!(src.finish().await?.len(), 1);
    assert!(dest.finish().await?.is_empty());
    Ok(())
}

#[test]
fn url_builders_enforce_inv_052_and_format_clean_paths() -> TestResult {
    assert_eq!(
        validate_gemini_url(
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-neon:streamGenerateContent?alt=sse&foo=bar",
            true
        ),
        Err(GeminiTransportError::ForbiddenQueryParameter)
    );
    assert_eq!(
        validate_gemini_url(
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-neon:generateContent?alt=sse",
            false
        ),
        Err(GeminiTransportError::ForbiddenQueryParameter)
    );
    assert!(
        build_gemini_generate_url(
            &format!("https://generativelanguage.googleapis.com?key={CANARY_API_KEY}"),
            "gemini-neon",
            true
        )
        .is_err()
    );
    assert!(
        build_gemini_inventory_url(&format!(
            "https://generativelanguage.googleapis.com?key={CANARY_API_KEY}"
        ))
        .is_err()
    );
    assert_eq!(
        build_gemini_generate_url(
            "https://generativelanguage.googleapis.com",
            "gemini-2.5-pro",
            true
        )?
        .as_str(),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
    );
    assert_eq!(
        build_gemini_inventory_url("https://generativelanguage.googleapis.com")?.as_str(),
        "https://generativelanguage.googleapis.com/v1beta/models"
    );
    Ok(())
}

#[tokio::test]
async fn inv_052_counter_test_rejects_key_query_before_socket_and_never_leaks_canary() -> TestResult
{
    let tls = TlsFixture::new()?;
    let server = EphemeralHttpsServer::start(
        tls.server.clone(),
        MockReply::Sse {
            body: sample_sse_response(),
            extra_headers: String::new(),
        },
    )
    .await?;

    let malicious_urls = [
        format!(
            "https://localhost:{}/v1beta/models/gemini-neon:streamGenerateContent?key={CANARY_API_KEY}",
            server.port
        ),
        format!(
            "https://localhost:{}/v1beta/models/gemini-neon:streamGenerateContent?alt=sse&key={CANARY_API_KEY}",
            server.port
        ),
        format!(
            "https://localhost:{}/v1beta/models/gemini-neon:streamGenerateContent?KEY={CANARY_API_KEY}",
            server.port
        ),
        format!(
            "https://localhost:{}/v1beta/models/gemini-neon:generateContent?api_key={CANARY_API_KEY}",
            server.port
        ),
    ];

    for bad_url in &malicious_urls {
        let err = validate_gemini_url(bad_url, true)
            .err()
            .ok_or("expected INV-052 rejection")?;
        assert_eq!(err, GeminiTransportError::SecretQueryForbidden);
        assert!(!format!("{err:?}").contains(CANARY_API_KEY));
        assert!(!err.to_string().contains(CANARY_API_KEY));
    }

    let bad_cfg = GeminiTransportConfig::new(
        format!("https://localhost:{}?key={CANARY_API_KEY}", server.port),
        GeminiAuthMode::GoogleApiKey,
    )
    .with_custom_ca_certs(vec![tls.ca.clone()]);
    assert!(!format!("{bad_cfg:?}").contains(CANARY_API_KEY));
    let cfg_err = GeminiTransport::new(bad_cfg)
        .err()
        .ok_or("expected bad base URL rejection")?;
    assert_eq!(cfg_err, GeminiTransportError::SecretQueryForbidden);
    assert!(!cfg_err.to_string().contains(CANARY_API_KEY));

    let good_transport = GeminiTransport::new(
        GeminiTransportConfig::new(
            format!("https://localhost:{}", server.port),
            GeminiAuthMode::GoogleApiKey,
        )
        .with_custom_ca_certs(vec![tls.ca.clone()]),
    )?;
    let cred = GeminiCredential::new(CANARY_API_KEY)?;
    assert!(!format!("{cred:?}").contains(CANARY_API_KEY));
    assert!(!format!("{good_transport:?}").contains(CANARY_API_KEY));

    let req = GeminiGenerateRequestBody::from_user_text("hi");
    for bad_url in &malicious_urls {
        let e1 = good_transport
            .stream_generate_at_url(bad_url, "gemini-neon", &req, &cred)
            .await
            .err()
            .ok_or("expected stream INV-052 error")?;
        assert_eq!(e1, GeminiTransportError::SecretQueryForbidden);
        assert!(!e1.to_string().contains(CANARY_API_KEY));

        assert_eq!(
            good_transport
                .generate_at_url(bad_url, "gemini-neon", &req, &cred)
                .await
                .err(),
            Some(GeminiTransportError::SecretQueryForbidden)
        );
        assert_eq!(
            good_transport
                .list_models_at_url(bad_url, &cred)
                .await
                .err(),
            Some(GeminiTransportError::SecretQueryForbidden)
        );
    }

    // Zero sockets ever touched the server!
    assert_eq!(server.request_count(), 0);
    assert!(server.finish().await?.is_empty());
    Ok(())
}

struct AcceptJournal;
impl BrokerJournalPort for AcceptJournal {
    fn append<'a>(
        &'a self,
        _entry: &'a BrokerJournalEntry,
    ) -> BoxFuture<'a, Result<(), BrokerJournalError>> {
        Box::pin(async { Ok(()) })
    }
}

struct BrokerHarness {
    broker: ActionBroker,
    clock: Arc<ManualClock>,
    fence: LineageFence,
    secrets: SecretResolutionSpy<unleash_testkit::InMemoryTestSecretStore>,
    secret_ref: SecretRef,
    authority: unleash_action_broker::EffectiveAuthority,
}

impl BrokerHarness {
    fn new() -> Result<Self, Box<dyn Error>> {
        let clock = Arc::new(ManualClock::new(1_767_225_600_000));
        let fence = LineageFence::new(
            AuthorityGeneration::from_u128(30),
            DaemonEpoch::INITIAL,
            Fence::new(1),
        );
        let broker = ActionBroker::new(
            clock.clone(),
            clock.clone(),
            Arc::new(ManualClockTimer::new(clock.as_ref().clone())),
            Arc::new(DeterministicIdGenerator::new(3030)),
            Arc::new(TestIsolationProbe::standard_available()),
            Arc::new(BrokerExecutionSpy::new()),
            Arc::new(LocalAuthorityFallbackPolicy::default()),
            BrokerConfig::for_test(fence),
            Arc::new(AcceptJournal),
        );
        let secrets = SecretResolutionSpy::in_memory();
        let secret_ref = SecretRef::new("gemini-broker-key")?;
        secrets.store(&secret_ref, SecretString::from(CANARY_API_KEY.to_owned()))?;
        let authority = compute_effective_authority(
            None,
            Revision::INITIAL,
            Revision::INITIAL,
            &[AuthorityLayer {
                layer_name: "gemini-test".into(),
                allowed_effects: Some(BTreeSet::from([EffectsClass::ModelDispatch])),
                denied_effects: BTreeSet::new(),
                allowed_verbs: Some(BTreeSet::from([GEMINI_STREAM_VERB.into()])),
                denied_verbs: BTreeSet::new(),
                allowed_roots: None,
                allowed_network_hosts: Some(BTreeSet::from([
                    "localhost".into(),
                    "127.0.0.1".into(),
                ])),
                allowed_secret_refs: Some(BTreeSet::from([secret_ref.as_opaque_str().to_owned()])),
                model_policy: ModelPolicy::AllowedBounded,
                data_locality: DataLocality::ApprovedRemote,
                isolation_mode: IsolationMode::Standard,
                require_action_isolation: false,
                max_scope_kind: ScopeKind::Global,
                allow_delegation: false,
                allow_cross_repository: false,
            }],
        );
        Ok(Self {
            broker,
            clock,
            fence,
            secrets,
            secret_ref,
            authority,
        })
    }
}

#[tokio::test]
async fn broker_backed_execute_gemini_verifies_receipt_digest_and_secret_binding() -> TestResult {
    let tls = TlsFixture::new()?;
    let server = EphemeralHttpsServer::start(
        tls.server.clone(),
        MockReply::Sse {
            body: sample_sse_response(),
            extra_headers: "x-goog-request-id: broker-req-9\r\n".to_owned(),
        },
    )
    .await?;

    let harness = BrokerHarness::new()?;
    let profile = ProfileRef::new(
        "gemini-profile",
        1,
        Sha256Digest::from_bytes(b"gemini-profile-v1"),
    )?;
    let req = GeminiRequest::new(
        &format!("https://localhost:{}", server.port),
        "gemini-neon",
        true,
        GeminiAuthMode::GoogleApiKey,
        GeminiGenerateRequestBody::from_user_text("Hello broker"),
        profile,
        harness.secret_ref.clone(),
    )?;
    assert!(!format!("{req:?}").contains(CANARY_API_KEY));

    let intent = ActionIntent {
        action_id: ActionId::from_u128(99),
        subject: ActionSubject::new_control_plane(
            ActorId::new("gemini-test")?,
            "receipt:gemini".into(),
        )?,
        project_id: None,
        verb: GEMINI_STREAM_VERB.into(),
        resource_refs: vec![
            NormalizedResourceRef::ModelTarget {
                provider: "google_gemini".into(),
                model_id: "gemini-neon".into(),
                locality: DataLocality::ApprovedRemote,
            },
            NormalizedResourceRef::NetworkEndpoint {
                host: "localhost".into(),
                port: Some(server.port),
                is_private_or_loopback: true,
            },
        ],
        payload_digest: req.payload_digest()?,
        reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
        effects_class: EffectsClass::ModelDispatch,
        scope_revision: Revision::INITIAL,
        policy_revision: Revision::INITIAL,
        lineage_fence: harness.fence,
        action_deadline: TimestampMs::new(harness.clock.utc_ms() + 30_000),
        isolation_requirements: IsolationRequirements::from_authority(&harness.authority),
        secret_refs: vec![harness.secret_ref.clone()],
        provenance: ActionProvenance::EngineInternal,
    };

    let decision = match harness
        .broker
        .authorize_action(intent, &harness.authority)
        .await?
    {
        AuthorizationOutcome::Authorized(d) => d,
        AuthorizationOutcome::ApprovalRequired { .. } => return Err("unexpected approval".into()),
    };

    let execution = execute_gemini(
        req,
        BrokerDispatch {
            broker: &harness.broker,
            action: decision.action_id,
            decision: &decision.decision_ref,
            fence: harness.fence,
            authority: &harness.authority,
            clock: harness.clock,
            secrets: &harness.secrets,
        },
        vec![tls.ca.clone()],
    )
    .await?;

    let receipt = execution.receipt?;
    assert_eq!(receipt.state, ActionState::ObservedSuccess);
    assert_eq!(receipt.action_id, decision.action_id);
    assert_eq!(receipt.evaluation_id, decision.evaluation_id);
    let usage = execution.observed_usage?.ok_or("missing broker usage")?;
    assert_eq!(usage.action_id, receipt.action_id);
    assert_eq!(usage.dispatch_id, receipt.dispatch_id);
    assert_eq!(usage.usage.thoughts_tokens, Some(6));
    let outcome = execution.outcome?.ok_or("missing broker gemini outcome")?;
    assert_eq!(
        receipt.output_digest,
        Some(unleash_protocol::canonical_sha256(&output_value(&outcome))?)
    );
    assert!(
        matches!(outcome, GeminiOutcome::Complete { ref text, .. } if text == "Hello from Gemini Neon!")
    );
    assert_eq!(server.finish().await?.len(), 1);
    Ok(())
}
