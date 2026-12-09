// SPDX-License-Identifier: Apache-2.0
//! Deterministic memory-channel HTTP fixtures, never an attested inference executable.
use super::*;
use crate::connect_transport::OwnedLoopbackPeer;
use crate::inventory_transport_tests::{Harness, authority_for};
use crate::ollama::OllamaOutcome;
use crate::ollama_transport::{
    FrozenOllamaChatRequest, OLLAMA_CHAT_VERB, OllamaChatError, OllamaChatExecution,
    OllamaChatObservation, OllamaChatObservationPort, execute_fixture,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use unleash_action_broker::{ActionBrokerError, EffectsClass, SystemClockAndTimer};
use unleash_domain::{ClockPort, ModelPolicy};
use unleash_protocol::provider_probe::OllamaChatPlacement;
type TestResult = Result<(), Box<dyn std::error::Error>>;
const EMPTY: &str = concat!(
    r#"{"model":"timing-memory-fixture","created_at":"2026-12-05T00:00:00Z","message":{"role":"assistant","content":""},"done":false}"#,
    "\n"
);
const TEXT: &str = concat!(
    r#"{"model":"timing-memory-fixture","created_at":"2026-12-05T00:00:00Z","message":{"role":"assistant","content":"observed"},"done":false}"#,
    "\n"
);
const END: &str = concat!(
    r#"{"model":"timing-memory-fixture","created_at":"2026-12-05T00:00:00Z","message":{"role":"assistant","content":" answer"},"done":true,"done_reason":"stop","eval_count":2}"#,
    "\n"
);
fn limits() -> ConversationLimits {
    ConversationLimits {
        connect_ms: 20,
        total_ms: 200,
        output_tokens: 8,
        load_ms: 100,
        first_token_ms: 100,
        generation_ms: 100,
    }
}
fn history() -> Result<ConversationHistory, TransportError> {
    ConversationHistory::new(vec![ConversationMessage {
        role: ConversationRole::User,
        content: "timing fixture prompt".into(),
    }])
}
fn request(
    h: &Harness,
    limits: ConversationLimits,
) -> Result<FrozenOllamaChatRequest, Box<dyn std::error::Error>> {
    let identity = unleash_platform::inspect_process_identity(std::process::id())?;
    let endpoint: std::net::SocketAddr = "127.0.0.1:11434".parse()?;
    let placement = OllamaChatPlacement {
        endpoint: format!("http://{endpoint}/api/chat"),
        boot_identity: identity.boot_identity.as_str().into(),
        process_id: identity.pid,
        process_start_identity: identity.start_identity.as_str().into(),
        evidence_digest: Sha256Digest::from_bytes(b"explicit memory fixture, not qualification"),
        admission_digest: Sha256Digest::from_bytes(b"explicit memory fixture admission"),
        valid_until_ms: TimestampMs::new(h.clock.now_ms().as_i64() + 1000),
    };
    Ok(FrozenOllamaChatRequest::from_conversation(
        &placement,
        ProfileRef::new(
            "timing-memory-fixture",
            1,
            Sha256Digest::from_bytes(b"timing fixture"),
        )?,
        OwnedLoopbackPeer::new(endpoint, identity)?,
        "timing-memory-fixture",
        &history()?,
        limits,
    )?)
}
struct Adoption(AtomicUsize);
impl OllamaChatObservationPort for Adoption {
    fn persist<'a>(
        &'a self,
        _: &'a OllamaChatObservation,
        _: &'a OllamaOutcome,
    ) -> BoxFuture<'a, Result<(), OllamaChatError>> {
        Box::pin(async move {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}
async fn read_request(stream: &mut DuplexStream) -> std::io::Result<Vec<u8>> {
    let mut request = Vec::new();
    let mut buffer = [0; 1024];
    loop {
        let n = stream.read(&mut buffer).await?;
        if n == 0 {
            return Ok(request);
        }
        request.extend_from_slice(buffer.get(..n).ok_or(std::io::ErrorKind::InvalidData)?);
        if request.len() > 131_072 {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
            let head =
                String::from_utf8_lossy(request.get(..end).ok_or(std::io::ErrorKind::InvalidData)?);
            let length = head
                .lines()
                .find_map(|line| {
                    line.split_once(':')
                        .filter(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            if request.len() >= end + 4 + length {
                return Ok(request);
            }
        }
    }
}
async fn serve(
    mut stream: DuplexStream,
    header_delay: u64,
    parts: Vec<(u64, String)>,
    chunked: bool,
) -> std::io::Result<Vec<u8>> {
    let request = read_request(&mut stream).await?;
    if request.is_empty() {
        return Ok(request);
    }
    tokio::time::sleep(Duration::from_millis(header_delay)).await;
    let length: usize = parts.iter().map(|(_, text)| text.len()).sum();
    let framing = if chunked {
        "Transfer-Encoding: chunked".into()
    } else {
        format!("Content-Length: {length}")
    };
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\n{framing}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(header.as_bytes()).await.is_err() {
        return Ok(request);
    }
    for (delay, part) in parts {
        tokio::time::sleep(Duration::from_millis(delay)).await;
        let bytes = if chunked {
            format!("{:x}\r\n{part}\r\n", part.len())
        } else {
            part
        };
        if stream.write_all(bytes.as_bytes()).await.is_err() {
            return Ok(request);
        }
    }
    if chunked {
        let _ = stream.write_all(b"0\r\n\r\n").await;
    }
    let _ = stream.shutdown().await;
    Ok(request)
}
async fn exchange(
    limits: ConversationLimits,
    header_delay: u64,
    parts: Vec<(u64, String)>,
    chunked: bool,
    connect_delay: u64,
) -> Result<(OllamaChatExecution, usize, Vec<u8>), Box<dyn std::error::Error>> {
    let h = Harness::with_authority(authority_for(
        EffectsClass::ModelDispatch,
        OLLAMA_CHAT_VERB,
        ModelPolicy::AllowedBounded,
    ));
    let request = request(&h, limits)?;
    let (action, decision) = h
        .authorize_effect(
            OLLAMA_CHAT_VERB,
            EffectsClass::ModelDispatch,
            request.resources(),
            request.payload_digest(),
        )
        .await?;
    let (client, server) = tokio::io::duplex(1 << 16);
    let server = tokio::spawn(serve(server, header_delay, parts, chunked));
    let adoption = Adoption(AtomicUsize::new(0));
    let result = execute_fixture(
        request,
        crate::transport::BrokerDispatch {
            broker: &h.broker,
            action,
            decision: &decision.decision_ref,
            fence: h.fence,
            authority: &h.authority,
            clock: h.clock.clone(),
            secrets: &h.secrets,
        },
        &adoption,
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(connect_delay)).await;
            Ok(client)
        }),
        Arc::new(SystemClockAndTimer::new()),
    )
    .await?;
    let request = server.await??;
    h.assert_one_dispatch_no_secret();
    Ok((result, adoption.0.load(Ordering::SeqCst), request))
}
fn unknown(result: &OllamaChatExecution) -> bool {
    matches!(
        &result.receipt,
        Err(ActionBrokerError::OutcomeUnknown { .. })
    ) && result.result.is_none()
}
#[test]
fn conversation_phase_bounds_are_positive_exact_and_frozen() -> TestResult {
    let h = Harness::with_authority(authority_for(
        EffectsClass::ModelDispatch,
        OLLAMA_CHAT_VERB,
        ModelPolicy::AllowedBounded,
    ));
    let baseline = request(&h, limits())?.payload_digest();
    for changed in [
        ConversationLimits {
            load_ms: 50,
            ..limits()
        },
        ConversationLimits {
            first_token_ms: 50,
            ..limits()
        },
        ConversationLimits {
            generation_ms: 50,
            ..limits()
        },
    ] {
        assert_ne!(baseline, request(&h, changed)?.payload_digest());
    }
    for invalid in [
        ConversationLimits {
            load_ms: 0,
            ..limits()
        },
        ConversationLimits {
            first_token_ms: 0,
            ..limits()
        },
        ConversationLimits {
            generation_ms: 0,
            ..limits()
        },
    ] {
        assert!(
            history()?
                .ollama_body("timing-memory-fixture", invalid)
                .is_err()
        );
    }
    assert!(
        request(
            &h,
            ConversationLimits {
                load_ms: 180_000,
                first_token_ms: 9_007_199_254_740_991,
                generation_ms: 300_000,
                ..limits()
            }
        )
        .is_ok()
    );
    Ok(())
}
#[tokio::test(start_paused = true)]
async fn conversation_startup_limits_ignore_headers_and_empty_frames() -> TestResult {
    for (load_ms, first_token_ms, header_delay) in [(30, 100, 0), (100, 30, 0), (30, 100, 40)] {
        let (result, persisted, request) = exchange(
            ConversationLimits {
                load_ms,
                first_token_ms,
                ..limits()
            },
            header_delay,
            vec![(0, EMPTY.into()), (40, TEXT.into()), (0, END.into())],
            false,
            0,
        )
        .await?;
        assert!(
            unknown(&result),
            "opaque startup exceeded its bound but succeeded"
        );
        assert_eq!(persisted, 0);
        assert!(!request.is_empty());
    }
    Ok(())
}
#[tokio::test(start_paused = true)]
async fn conversation_generation_starts_at_first_validated_content() -> TestResult {
    let (result, persisted, _) = exchange(
        ConversationLimits {
            load_ms: 30,
            first_token_ms: 30,
            generation_ms: 50,
            ..limits()
        },
        0,
        vec![(0, EMPTY.into()), (20, TEXT.into()), (40, END.into())],
        false,
        0,
    )
    .await?;
    assert!(result.receipt.is_ok());
    assert!(result.result.is_some());
    assert_eq!(persisted, 1);
    let (result, persisted, _) = exchange(
        ConversationLimits {
            generation_ms: 10,
            ..limits()
        },
        0,
        vec![(20, TEXT.into()), (20, END.into())],
        false,
        0,
    )
    .await?;
    assert!(unknown(&result));
    assert_eq!(persisted, 0);
    Ok(())
}
#[tokio::test(start_paused = true)]
async fn conversation_chunked_partial_json_is_not_first_content() -> TestResult {
    let split = TEXT.len() - 1;
    let prefix = TEXT.get(..split).ok_or("fixture prefix")?.to_owned();
    let newline = TEXT.get(split..).ok_or("fixture newline")?.to_owned();
    let (result, persisted, _) = exchange(
        ConversationLimits {
            first_token_ms: 30,
            ..limits()
        },
        0,
        vec![(0, prefix), (40, newline), (0, END.into())],
        true,
        0,
    )
    .await?;
    assert!(unknown(&result));
    assert_eq!(persisted, 0);
    let (result, persisted, _) = exchange(
        limits(),
        0,
        vec![(10, TEXT.into()), (10, END.into())],
        true,
        0,
    )
    .await?;
    assert!(result.receipt.is_ok());
    assert_eq!(persisted, 1);
    Ok(())
}
#[tokio::test(start_paused = true)]
async fn conversation_total_remains_above_all_phase_clocks() -> TestResult {
    let (result, persisted, _) = exchange(
        ConversationLimits {
            total_ms: 50,
            load_ms: 180_000,
            first_token_ms: 180_000,
            generation_ms: 300_000,
            ..limits()
        },
        0,
        vec![(10, TEXT.into()), (60, END.into())],
        false,
        0,
    )
    .await?;
    assert!(unknown(&result));
    assert_eq!(persisted, 0);
    let (result, persisted, request) = exchange(
        limits(),
        0,
        vec![(0, TEXT.into()), (0, END.into())],
        false,
        40,
    )
    .await?;
    assert!(unknown(&result));
    assert_eq!(persisted, 0);
    assert!(request.is_empty());
    Ok(())
}

#[test]
fn conversation_native_progress_requires_a_complete_content_event() -> TestResult {
    const COMPAT: &str = concat!(
        "data: {\"id\":\"fixture\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"fixture-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"fixture\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"fixture-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello\"},\"finish_reason\":null}]}\n\n"
    );
    for (dialect, body, marker) in [
        (
            ConversationDialect::OpenaiResponses,
            include_str!("../../fixtures/openai-responses-2026-11-18-text.sse"),
            "event: response.output_text.delta",
        ),
        (
            ConversationDialect::AnthropicMessages,
            include_str!("../../fixtures/anthropic-messages-2026-11-18-text.sse"),
            "event: content_block_delta",
        ),
        (
            ConversationDialect::OpenaiChatCompletions,
            COMPAT,
            "data: {\"id\":\"fixture\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"fixture-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello\"}",
        ),
    ] {
        let start = body.find(marker).ok_or("content event marker missing")?;
        let prefix = body.get(..start).ok_or("prefix missing")?;
        let tail = body.get(start..).ok_or("tail missing")?;
        let end = tail.find("\n\n").ok_or("event delimiter missing")? + 2;
        let event = tail.get(..end).ok_or("event missing")?;
        let partial = event.len() - 1;
        let mut parser = super::decoder::ProgressDecoder::new(dialect)?;
        parser.push(prefix.as_bytes())?;
        assert!(
            !parser.observed_content(),
            "headers or empty events counted as text"
        );
        parser.push(
            event
                .as_bytes()
                .get(..partial)
                .ok_or("partial event missing")?,
        )?;
        assert!(
            !parser.observed_content(),
            "incomplete event counted as text"
        );
        parser.push(event.as_bytes().get(partial..).ok_or("delimiter missing")?)?;
        assert!(parser.observed_content(), "validated text was not observed");
        assert!(parser.push(b"event: unsupported\ndata: {}\n\n").is_err());
        assert!(
            !parser.observed_content(),
            "poisoned stream retained live progress"
        );
    }
    Ok(())
}
