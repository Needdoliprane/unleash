// SPDX-License-Identifier: Apache-2.0
//! Fixtures are ordinary local TLS servers, never attested Ollama or provider identity.
use super::*;
use crate::transport::{BrokerDispatch, ProfileRef, RetryAfter};
use crate::transport_tests::{BrokerFixture, TlsFixture, response, serve};
use std::collections::BTreeSet;
use std::error::Error;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::net::TcpListener;
use unleash_action_broker::{
    ActionIntent, ActionProvenance, ActionSubject, AuthorityLayer, AuthorizationOutcome,
    EffectsClass, IsolationMode, IsolationRequirements, ScopeKind, compute_effective_authority,
};
use unleash_domain::{ActionState, ActorId, ModelPolicy, ReconcileStrategy, Revision};
type TestResult = Result<(), Box<dyn Error>>;
const COMPLETIONS: &str = concat!(
    "data: {\"id\":\"fixture\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"fixture-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hello\"},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"fixture\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"fixture-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"id\":\"fixture\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"fixture-model\",\"choices\":[],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7,\"prompt_tokens_details\":{\"cached_tokens\":1}}}\n\n",
    "data: [DONE]\n\n"
);
struct Adoption {
    calls: AtomicUsize,
    reject: bool,
    digest: Mutex<Option<Sha256Digest>>,
}
impl Adoption {
    fn new(reject: bool) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            reject,
            digest: Mutex::new(None),
        }
    }
}
impl ConversationObservationPort for Adoption {
    fn persist<'a>(
        &'a self,
        o: &'a ConversationObservation,
        result: &'a ConversationOutcome,
    ) -> BoxFuture<'a, Result<(), TransportError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(
                canonical_sha256(result).map_err(|_| TransportError::Digest)?,
                o.outcome_digest
            );
            *self
                .digest
                .lock()
                .map_err(|_| TransportError::StagingUnavailable)? = Some(o.outcome_digest);
            if self.reject {
                Err(TransportError::StagingUnavailable)
            } else {
                Ok(())
            }
        })
    }
}
fn history() -> Result<ConversationHistory, TransportError> {
    ConversationHistory::new(vec![
        ConversationMessage {
            role: ConversationRole::User,
            content: "first user turn".into(),
        },
        ConversationMessage {
            role: ConversationRole::Assistant,
            content: "observed assistant turn".into(),
        },
        ConversationMessage {
            role: ConversationRole::User,
            content: "current user turn".into(),
        },
    ])
}
fn request(
    port: u16,
    dialect: ConversationDialect,
) -> Result<FrozenRemoteConversationRequest, TransportError> {
    FrozenRemoteConversationRequest::new(
        &format!("https://localhost:{port}{}", dialect.path()),
        "explicit-tls-fixture",
        dialect,
        "fixture-model",
        ProfileRef::new("fixture-profile", 1, Sha256Digest::from_bytes(b"fixture"))?,
        None,
        DataLocality::ApprovedRemote,
        &history()?,
        ConversationLimits {
            connect_ms: 2000,
            total_ms: 60000,
            output_tokens: 4096,
            load_ms: 60_000,
            first_token_ms: 60_000,
            generation_ms: 60_000,
        },
    )
}
fn authority(allow: bool) -> unleash_action_broker::EffectiveAuthority {
    compute_effective_authority(
        None,
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: "explicit-conversation-tls-fixture".into(),
            allowed_effects: Some(if allow {
                BTreeSet::from([EffectsClass::ModelDispatch])
            } else {
                BTreeSet::new()
            }),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([REMOTE_CONVERSATION_VERB.into()])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![]),
            allowed_network_hosts: Some(BTreeSet::from(["localhost".into()])),
            allowed_secret_refs: Some(BTreeSet::new()),
            model_policy: ModelPolicy::AllowedBounded,
            data_locality: DataLocality::ApprovedRemote,
            isolation_mode: IsolationMode::Standard,
            require_action_isolation: false,
            max_scope_kind: ScopeKind::Global,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    )
}
fn intent(
    b: &BrokerFixture,
    r: &FrozenRemoteConversationRequest,
    a: &unleash_action_broker::EffectiveAuthority,
) -> Result<ActionIntent, Box<dyn Error>> {
    Ok(ActionIntent {
        action_id: ActionId::from_u128(100),
        subject: ActionSubject::new_control_plane(
            ActorId::new("conversation-fixture")?,
            "explicit-tls-fixture".into(),
        )?,
        project_id: None,
        verb: REMOTE_CONVERSATION_VERB.into(),
        resource_refs: r.resources(),
        payload_digest: r.payload_digest()?,
        reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
        effects_class: EffectsClass::ModelDispatch,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: b.fence,
        action_deadline: TimestampMs::new(1_767_225_660_000),
        isolation_requirements: IsolationRequirements::from_authority(a),
        secret_refs: vec![],
        provenance: ActionProvenance::EngineInternal,
    })
}
async fn run(
    b: &BrokerFixture,
    r: FrozenRemoteConversationRequest,
    port: &dyn ConversationObservationPort,
    ca: reqwest::Certificate,
) -> Result<ConversationExecution, Box<dyn Error>> {
    let a = authority(true);
    let action = intent(b, &r, &a)?;
    let AuthorizationOutcome::Authorized(d) = b.broker.authorize_action(action.clone(), &a).await?
    else {
        return Err("unexpected fixture approval".into());
    };
    Ok(super::remote::execute_fixture(
        r,
        BrokerDispatch {
            broker: &b.broker,
            action: action.action_id,
            decision: &d.decision_ref,
            fence: b.fence,
            authority: &a,
            clock: b.clock.clone(),
            secrets: &b.secrets,
        },
        port,
        ca,
    )
    .await?)
}
#[test]
fn completions_decoder_requires_one_terminal_and_preserves_native_usage() -> TestResult {
    let out = decoder::decode(
        ConversationDialect::OpenaiChatCompletions,
        COMPLETIONS.as_bytes(),
    )?;
    assert_eq!(out.text, "Hello");
    assert_eq!(out.terminal, ConversationTerminal::Complete);
    assert_eq!(out.usage.ok_or("fixture usage absent")?.input, Some(4));
    assert_eq!(out.reported_model.as_deref(), Some("fixture-model"));
    assert!(
        decoder::decode(
            ConversationDialect::OpenaiChatCompletions,
            COMPLETIONS.replace("data: [DONE]\n\n", "").as_bytes()
        )
        .is_err()
    );
    assert!(
        decoder::decode(
            ConversationDialect::OpenaiChatCompletions,
            COMPLETIONS
                .replace(
                    "\"role\":\"assistant\"",
                    "\"role\":\"assistant\",\"tool_calls\":[]"
                )
                .as_bytes()
        )
        .is_err()
    );
    let out = decoder::decode(
        ConversationDialect::OpenaiChatCompletions,
        COMPLETIONS
            .replace("\"cached_tokens\":1", "\"cached_tokens\":6")
            .as_bytes(),
    )?;
    assert!(out.usage_incoherent);
    assert!(out.usage.is_none());
    Ok(())
}
#[tokio::test]
async fn tls_native_dialects_preserve_roles_and_persist_before_receipt() -> TestResult {
    let tls = TlsFixture::new()?;
    for (dialect, body, key) in [
        (
            ConversationDialect::OpenaiResponses,
            include_str!("../../fixtures/openai-responses-2026-11-18-text.sse"),
            "input",
        ),
        (
            ConversationDialect::AnthropicMessages,
            include_str!("../../fixtures/anthropic-messages-2026-11-18-text.sse"),
            "messages",
        ),
        (
            ConversationDialect::OpenaiChatCompletions,
            COMPLETIONS,
            "messages",
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let worker = serve(
            listener,
            tls.server.clone(),
            response(
                "200 OK",
                "Content-Type: text/event-stream\r\n",
                body,
                body.len(),
            ),
        );
        let broker = BrokerFixture::new()?;
        let adopt = Adoption::new(false);
        let result = run(&broker, request(port, dialect)?, &adopt, tls.ca.clone()).await?;
        let receipt = result.receipt?;
        let output = result.result.ok_or("fixture output not released")?;
        assert_eq!(receipt.state, ActionState::ObservedSuccess);
        assert_eq!(
            receipt.output_digest,
            Some(output.observation.outcome_digest)
        );
        assert_eq!(adopt.calls.load(Ordering::SeqCst), 1);
        assert!(!output.outcome.text.is_empty());
        assert!(output.outcome.usage.is_some());
        let capture = worker.await??;
        assert!(!capture.second_socket);
        let start = capture
            .request
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or("missing fixture HTTP separator")?
            + 4;
        let encoded: Value =
            serde_json::from_slice(capture.request.get(start..).ok_or("missing fixture body")?)?;
        assert_eq!(
            encoded
                .pointer(&format!("/{key}/0/content"))
                .and_then(Value::as_str),
            Some("first user turn")
        );
        assert_eq!(
            encoded
                .pointer(&format!("/{key}/1/role"))
                .and_then(Value::as_str),
            Some("assistant")
        );
        assert_eq!(
            encoded
                .pointer(&format!("/{key}/2/content"))
                .and_then(Value::as_str),
            Some("current user turn")
        );
    }
    Ok(())
}
#[tokio::test]
async fn tls_refusals_are_certain_and_never_adopted() -> TestResult {
    let tls = TlsFixture::new()?;
    for status in [
        "400 Bad Request",
        "401 Unauthorized",
        "403 Forbidden",
        "404 Not Found",
        "413 Too Large",
        "415 Unsupported",
        "422 Unprocessable",
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let worker = serve(listener, tls.server.clone(), response(status, "", "", 0));
        let broker = BrokerFixture::new()?;
        let adopt = Adoption::new(false);
        let result = run(
            &broker,
            request(port, ConversationDialect::OpenaiChatCompletions)?,
            &adopt,
            tls.ca.clone(),
        )
        .await?;
        assert!(matches!(
            result.receipt,
            Err(ActionBrokerError::ContractViolation { .. })
        ));
        assert!(result.refusal.is_some());
        assert!(result.result.is_none());
        assert_eq!(adopt.calls.load(Ordering::SeqCst), 0);
        assert!(!worker.await??.second_socket);
    }
    Ok(())
}
#[tokio::test]
async fn tls_ambiguous_status_and_interruption_keep_unknown_without_retry() -> TestResult {
    let tls = TlsFixture::new()?;
    for (status, headers, body, declared) in [
        ("429 Too Many Requests", "Retry-After: 7\r\n", "", 0),
        ("500 Failed", "", "", 0),
        (
            "302 Found",
            "Location: https://unreachable.invalid/\r\n",
            "",
            0,
        ),
        (
            "200 OK",
            "Content-Type: text/event-stream\r\n",
            "data: invalid\n\n",
            15,
        ),
        (
            "200 OK",
            "Content-Type: text/event-stream\r\n",
            "",
            MAX_CONVERSATION_RESPONSE_BYTES + 1,
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let worker = serve(
            listener,
            tls.server.clone(),
            response(status, headers, body, declared),
        );
        let broker = BrokerFixture::new()?;
        let adopt = Adoption::new(false);
        let result = run(
            &broker,
            request(port, ConversationDialect::OpenaiChatCompletions)?,
            &adopt,
            tls.ca.clone(),
        )
        .await?;
        assert!(matches!(
            result.receipt,
            Err(ActionBrokerError::OutcomeUnknown { .. })
        ));
        assert!(result.result.is_none());
        assert_eq!(adopt.calls.load(Ordering::SeqCst), 0);
        if status.starts_with("429") {
            assert_eq!(
                result
                    .rate_limited
                    .ok_or("rate-limit hint absent")?
                    .retry_after,
                RetryAfter::Seconds(7)
            );
        }
        assert!(!worker.await??.second_socket);
    }
    Ok(())
}
#[tokio::test]
async fn persistence_failure_never_releases_model_output() -> TestResult {
    let tls = TlsFixture::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let worker = serve(
        listener,
        tls.server.clone(),
        response(
            "200 OK",
            "Content-Type: text/event-stream\r\n",
            COMPLETIONS,
            COMPLETIONS.len(),
        ),
    );
    let broker = BrokerFixture::new()?;
    let adopt = Adoption::new(true);
    let result = run(
        &broker,
        request(port, ConversationDialect::OpenaiChatCompletions)?,
        &adopt,
        tls.ca.clone(),
    )
    .await?;
    assert!(matches!(
        result.receipt,
        Err(ActionBrokerError::OutcomeUnknown { .. })
    ));
    assert!(result.result.is_none());
    assert_eq!(adopt.calls.load(Ordering::SeqCst), 1);
    assert!(!worker.await??.second_socket);
    Ok(())
}
#[tokio::test]
async fn denied_authority_prevents_any_socket() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let broker = BrokerFixture::new()?;
    let request = request(port, ConversationDialect::OpenaiChatCompletions)?;
    let a = authority(false);
    assert!(
        broker
            .broker
            .authorize_action(intent(&broker, &request, &a)?, &a)
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
    Ok(())
}

struct BlockingAdoption(tokio::sync::Notify);
impl ConversationObservationPort for BlockingAdoption {
    fn persist<'a>(
        &'a self,
        _: &'a ConversationObservation,
        _: &'a ConversationOutcome,
    ) -> BoxFuture<'a, Result<(), TransportError>> {
        Box::pin(async move {
            self.0.notify_one();
            std::future::pending().await
        })
    }
}
#[tokio::test]
async fn total_deadline_includes_blocked_result_persistence() -> TestResult {
    let tls = TlsFixture::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let worker = serve(
        listener,
        tls.server.clone(),
        response(
            "200 OK",
            "Content-Type: text/event-stream\r\n",
            COMPLETIONS,
            COMPLETIONS.len(),
        ),
    );
    let broker = BrokerFixture::new()?;
    let adopt = BlockingAdoption(tokio::sync::Notify::new());
    let mut request = request(port, ConversationDialect::OpenaiChatCompletions)?;
    // Freeze again with a short explicit total, rather than altering a frozen manifest.
    request = FrozenRemoteConversationRequest::new(
        request.endpoint.as_str(),
        "explicit-tls-fixture",
        request.dialect,
        "fixture-model",
        ProfileRef::new("fixture-profile", 1, Sha256Digest::from_bytes(b"fixture"))?,
        None,
        DataLocality::ApprovedRemote,
        &history()?,
        ConversationLimits {
            connect_ms: 100,
            total_ms: 500,
            output_tokens: 4096,
            load_ms: 60_000,
            first_token_ms: 60_000,
            generation_ms: 60_000,
        },
    )?;
    let start = tokio::time::Instant::now();
    let result = run(&broker, request, &adopt, tls.ca.clone()).await?;
    assert!(matches!(
        result.receipt,
        Err(ActionBrokerError::OutcomeUnknown { .. })
    ));
    assert!(result.result.is_none());
    assert!(start.elapsed() < std::time::Duration::from_secs(3));
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), adopt.0.notified())
            .await
            .is_ok()
    );
    assert!(!worker.await??.second_socket);
    Ok(())
}
#[tokio::test]
async fn cancellation_after_dispatch_keeps_reconciliation_required() -> TestResult {
    let tls = TlsFixture::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let worker = serve(
        listener,
        tls.server.clone(),
        response(
            "200 OK",
            "Content-Type: text/event-stream\r\n",
            COMPLETIONS,
            COMPLETIONS.len(),
        ),
    );
    let broker = BrokerFixture::new()?;
    let adopt = BlockingAdoption(tokio::sync::Notify::new());
    {
        let future = run(
            &broker,
            request(port, ConversationDialect::OpenaiChatCompletions)?,
            &adopt,
            tls.ca.clone(),
        );
        tokio::pin!(future);
        tokio::select! {
         ()=adopt.0.notified()=>{},
         result=&mut future=>return Err(format!("fixture completed before cancellation: {}",result.is_ok()).into()),
         ()=tokio::time::sleep(std::time::Duration::from_secs(3))=>return Err("fixture did not reach persistence".into()),
        }
        // Drop the exact in-flight broker future. No synthetic cancellation receipt.
    }
    assert!(matches!(
        broker.broker.action_state(ActionId::from_u128(100)),
        Some(ActionState::Dispatching | ActionState::InFlight)
    ));
    assert!(!worker.await??.second_socket);
    Ok(())
}
#[test]
fn local_history_binding_preserves_q09_placement_and_4096_bound() -> TestResult {
    use crate::connect_transport::OwnedLoopbackPeer;
    use crate::ollama_transport::FrozenOllamaChatRequest;
    use unleash_platform::{BootIdentity, IdentityBackend, OsProcessIdentity, StartIdentity};
    use unleash_protocol::provider_probe::OllamaChatPlacement;
    let process = OsProcessIdentity {
        pid: 301,
        pgid: 301,
        owner_uid: 501,
        boot_identity: BootIdentity::new("explicit-memory-fixture-boot")?,
        start_identity: StartIdentity::new("explicit-memory-fixture-start")?,
        backend: IdentityBackend::LinuxProcfs,
    };
    let endpoint: std::net::SocketAddr = "127.0.0.1:11434".parse()?;
    let placement = OllamaChatPlacement {
        endpoint: format!("http://{endpoint}/api/chat"),
        boot_identity: process.boot_identity.as_str().into(),
        process_id: process.pid,
        process_start_identity: process.start_identity.as_str().into(),
        evidence_digest: Sha256Digest::from_bytes(b"explicit memory fixture, not attested"),
        admission_digest: Sha256Digest::from_bytes(b"explicit fixture admission"),
        valid_until_ms: TimestampMs::new(1_767_225_660_000),
    };
    let make_profile = || {
        ProfileRef::new(
            "explicit-memory-fixture-profile",
            1,
            Sha256Digest::from_bytes(b"fixture"),
        )
    };
    let make_limits = || ConversationLimits {
        connect_ms: 2000,
        total_ms: 60000,
        output_tokens: 4096,
        load_ms: 60_000,
        first_token_ms: 60_000,
        generation_ms: 60_000,
    };
    let request = FrozenOllamaChatRequest::from_conversation(
        &placement,
        make_profile()?,
        OwnedLoopbackPeer::new(endpoint, process.clone())?,
        "fixture-model",
        &history()?,
        make_limits(),
    )?;
    let body = request.request_body()?;
    assert_eq!(
        body.pointer("/messages/1/content").and_then(Value::as_str),
        Some("observed assistant turn")
    );
    assert_eq!(
        body.pointer("/options/num_predict").and_then(Value::as_u64),
        Some(4096)
    );
    let mut changed = placement.clone();
    changed.evidence_digest = Sha256Digest::from_bytes(b"other explicit fixture evidence");
    let other = FrozenOllamaChatRequest::from_conversation(
        &changed,
        make_profile()?,
        OwnedLoopbackPeer::new(endpoint, process.clone())?,
        "fixture-model",
        &history()?,
        make_limits(),
    )?;
    assert_ne!(request.payload_digest(), other.payload_digest());
    changed.process_id += 1;
    assert!(
        FrozenOllamaChatRequest::from_conversation(
            &changed,
            make_profile()?,
            OwnedLoopbackPeer::new(endpoint, process)?,
            "fixture-model",
            &history()?,
            make_limits()
        )
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn generation_deadline_includes_blocked_result_persistence_compatible_tls() -> TestResult {
    let tls = TlsFixture::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let worker = serve(
        listener,
        tls.server.clone(),
        response(
            "200 OK",
            "Content-Type: text/event-stream\r\n",
            COMPLETIONS,
            COMPLETIONS.len(),
        ),
    );
    let broker = BrokerFixture::new()?;
    let adopt = BlockingAdoption(tokio::sync::Notify::new());
    let request = FrozenRemoteConversationRequest::new(
        &format!("https://localhost:{port}/v1/chat/completions"),
        "explicit-tls-fixture",
        ConversationDialect::OpenaiChatCompletions,
        "fixture-model",
        ProfileRef::new("fixture-profile", 1, Sha256Digest::from_bytes(b"fixture"))?,
        None,
        DataLocality::ApprovedRemote,
        &history()?,
        ConversationLimits {
            connect_ms: 2000,
            total_ms: 60_000,
            output_tokens: 8,
            load_ms: 60_000,
            first_token_ms: 60_000,
            generation_ms: 10_000,
        },
    )?;
    let future = run(&broker, request, &adopt, tls.ca.clone());
    tokio::pin!(future);
    tokio::select! {
        () = adopt.0.notified() => {},
        result = &mut future => return Err(format!("completed before adoption: {}", result.is_ok()).into()),
        () = tokio::time::sleep(std::time::Duration::from_secs(3)) => return Err("TLS fixture did not reach adoption".into()),
    }
    // Complete actual local TLS/HTTP before pausing time. This is a provider fixture,
    // never an attested inference server, and uses no cloud endpoint or credential.
    tokio::time::pause();
    let adoption_start = tokio::time::Instant::now();
    tokio::time::advance(std::time::Duration::from_millis(10_001)).await;
    let result = future.await?;
    assert!(matches!(
        result.receipt,
        Err(ActionBrokerError::OutcomeUnknown { .. })
    ));
    assert!(result.result.is_none());
    assert!(
        adoption_start.elapsed() < std::time::Duration::from_secs(11),
        "total deadline masked the generation bound"
    );
    assert!(!worker.await??.second_socket);
    Ok(())
}

#[tokio::test]
async fn bug_p1_3_post_persistence_clock_advance_preserves_completed_response() -> TestResult {
    struct ClockAdvancingAdoption {
        clock: std::sync::Arc<unleash_testkit::ManualClock>,
        advance_ms: u64,
    }
    impl ConversationObservationPort for ClockAdvancingAdoption {
        fn persist<'a>(
            &'a self,
            _: &'a ConversationObservation,
            _: &'a ConversationOutcome,
        ) -> BoxFuture<'a, Result<(), TransportError>> {
            Box::pin(async move {
                self.clock
                    .advance(std::time::Duration::from_millis(self.advance_ms));
                Ok(())
            })
        }
    }

    let tls = TlsFixture::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let worker = serve(
        listener,
        tls.server.clone(),
        response(
            "200 OK",
            "Content-Type: text/event-stream\r\n",
            COMPLETIONS,
            COMPLETIONS.len(),
        ),
    );
    let broker = BrokerFixture::new()?;
    let adopt = ClockAdvancingAdoption {
        clock: broker.clock.clone(),
        advance_ms: 120_000,
    };
    let result = run(
        &broker,
        request(port, ConversationDialect::OpenaiChatCompletions)?,
        &adopt,
        tls.ca.clone(),
    )
    .await?;
    assert!(
        result.receipt.is_ok(),
        "post-persist wall-clock expiry must not reject persisted response: {:?}",
        result.receipt
    );
    let res = result.result.ok_or("ConversationResult expected")?;
    assert_eq!(res.outcome.text, "Hello");
    assert!(!worker.await??.second_socket);
    Ok(())
}

async fn run_with_secret(
    b: &BrokerFixture,
    r: FrozenRemoteConversationRequest,
    port: &dyn ConversationObservationPort,
    ca: reqwest::Certificate,
) -> Result<ConversationExecution, Box<dyn Error>> {
    let auth = compute_effective_authority(
        None,
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: "explicit-conversation-tls-secret-fixture".into(),
            allowed_effects: Some(BTreeSet::from([EffectsClass::ModelDispatch])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([REMOTE_CONVERSATION_VERB.into()])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![]),
            allowed_network_hosts: Some(BTreeSet::from(["localhost".into()])),
            allowed_secret_refs: Some(BTreeSet::from([b.secret.as_opaque_str().to_owned()])),
            model_policy: ModelPolicy::AllowedBounded,
            data_locality: DataLocality::ApprovedRemote,
            isolation_mode: IsolationMode::Standard,
            require_action_isolation: false,
            max_scope_kind: ScopeKind::Global,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    );
    let action = ActionIntent {
        action_id: ActionId::from_u128(101),
        subject: ActionSubject::new_control_plane(
            ActorId::new("conversation-fixture")?,
            "explicit-tls-fixture".into(),
        )?,
        project_id: None,
        verb: REMOTE_CONVERSATION_VERB.into(),
        resource_refs: r.resources(),
        payload_digest: r.payload_digest()?,
        reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
        effects_class: EffectsClass::ModelDispatch,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: b.fence,
        action_deadline: TimestampMs::new(1_767_225_660_000),
        isolation_requirements: IsolationRequirements::from_authority(&auth),
        secret_refs: vec![b.secret.clone()],
        provenance: ActionProvenance::EngineInternal,
    };
    let AuthorizationOutcome::Authorized(d) =
        b.broker.authorize_action(action.clone(), &auth).await?
    else {
        return Err("unexpected fixture approval".into());
    };
    Ok(super::remote::execute_fixture(
        r,
        BrokerDispatch {
            broker: &b.broker,
            action: action.action_id,
            decision: &d.decision_ref,
            fence: b.fence,
            authority: &auth,
            clock: b.clock.clone(),
            secrets: &b.secrets,
        },
        port,
        ca,
    )
    .await?)
}

fn default_test_limits() -> ConversationLimits {
    ConversationLimits {
        connect_ms: 2_000,
        total_ms: 60_000,
        output_tokens: 4_096,
        load_ms: 60_000,
        first_token_ms: 60_000,
        generation_ms: 60_000,
    }
}

#[tokio::test]
async fn t_f_func_02_gemini_native_sse_and_x_goog_api_key_over_tls() -> TestResult {
    let tls = TlsFixture::new()?;
    let conv_limits = default_test_limits();
    let gemini_sse = concat!(
        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Bonjour Gemini\"}]}}],\"modelVersion\":\"gemini-2.5-pro\"}\n\n",
        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"!\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":10,\"cachedContentTokenCount\":2,\"candidatesTokenCount\":4,\"thoughtsTokenCount\":1,\"totalTokenCount\":15},\"modelVersion\":\"gemini-2.5-pro\"}\n\n"
    );

    // 1. Gemini `?key=` MUST be rejected pre-network (`INV-052`).
    let secret_query_err = FrozenRemoteConversationRequest::new(
        "https://localhost:443/v1beta/models/gemini-2.5-pro:streamGenerateContent?key=AIzaSecret",
        "google",
        ConversationDialect::GoogleGeminiNative,
        "gemini-2.5-pro",
        ProfileRef::new("prof-gemini", 1, Sha256Digest::from_bytes(b"p"))?,
        Some(SecretRef::new("provider/gemini")?),
        DataLocality::ApprovedRemote,
        &history()?,
        conv_limits,
    );
    assert!(
        secret_query_err.is_err(),
        "Gemini conversation endpoint with ?key= MUST be rejected pre-network"
    );

    // 2. Real TLS Gemini `:streamGenerateContent?alt=sse` with `x-goog-api-key` header (zero `?key=`).
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let worker = serve(
        listener,
        tls.server.clone(),
        response(
            "200 OK",
            "Content-Type: text/event-stream\r\n",
            gemini_sse,
            gemini_sse.len(),
        ),
    );
    let broker = BrokerFixture::new()?;
    let gem_req = FrozenRemoteConversationRequest::new(
        &format!(
            "https://localhost:{port}/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        ),
        "google",
        ConversationDialect::GoogleGeminiNative,
        "gemini-2.5-pro",
        ProfileRef::new("prof-gemini", 1, Sha256Digest::from_bytes(b"p"))?,
        Some(broker.secret.clone()),
        DataLocality::ApprovedRemote,
        &history()?,
        conv_limits,
    )?;
    let adopt = Adoption::new(false);
    let gem_exec = run_with_secret(&broker, gem_req, &adopt, tls.ca.clone()).await?;
    assert!(
        gem_exec.receipt.is_ok(),
        "Gemini receipt failed: {:?}",
        gem_exec.receipt
    );
    let gem_outcome = gem_exec
        .result
        .ok_or("Gemini ConversationResult expected")?;
    assert_eq!(gem_outcome.outcome.terminal, ConversationTerminal::Complete);
    assert_eq!(gem_outcome.outcome.text, "Bonjour Gemini!");
    assert_eq!(
        gem_outcome.outcome.reported_model.as_deref(),
        Some("gemini-2.5-pro")
    );
    let cap_gem = worker.await??;
    let raw_gem_req = std::str::from_utf8(&cap_gem.request)?;
    assert!(
        raw_gem_req.starts_with(
            "POST /v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse HTTP/1.1\r\n"
        ),
        "unexpected Gemini request line: {raw_gem_req}"
    );
    assert!(
        raw_gem_req
            .to_ascii_lowercase()
            .contains("x-goog-api-key: fixture-token-not-a-secret"),
        "Gemini MUST transmit key via x-goog-api-key header"
    );
    Ok(())
}

#[tokio::test]
async fn t_f_func_02_openrouter_prefix_and_custom_auth_header_over_tls() -> TestResult {
    let tls = TlsFixture::new()?;
    let listener2 = TcpListener::bind("127.0.0.1:0").await?;
    let port2 = listener2.local_addr()?.port();
    let worker2 = serve(
        listener2,
        tls.server.clone(),
        response(
            "200 OK",
            "Content-Type: text/event-stream\r\n",
            COMPLETIONS,
            COMPLETIONS.len(),
        ),
    );
    let broker2 = BrokerFixture::new()?;
    let or_req = FrozenRemoteConversationRequest::new(
        &format!("https://localhost:{port2}/api/v1/chat/completions"),
        "openrouter",
        ConversationDialect::OpenaiChatCompletions,
        "fixture-model",
        ProfileRef::new("prof-or", 1, Sha256Digest::from_bytes(b"p"))?,
        Some(broker2.secret.clone()),
        DataLocality::ApprovedRemote,
        &history()?,
        default_test_limits(),
    )?
    .with_custom_auth_header("x-custom-key")?;
    let adopt2 = Adoption::new(false);
    let or_exec = run_with_secret(&broker2, or_req, &adopt2, tls.ca.clone()).await?;
    assert!(
        or_exec.receipt.is_ok(),
        "OpenRouter receipt failed: {:?}",
        or_exec.receipt
    );
    let cap_or = worker2.await??;
    let raw_or_req = std::str::from_utf8(&cap_or.request)?;
    assert!(
        raw_or_req.starts_with("POST /api/v1/chat/completions HTTP/1.1\r\n"),
        "unexpected OpenRouter request line: {raw_or_req}"
    );
    assert!(
        raw_or_req
            .to_ascii_lowercase()
            .contains("x-custom-key: fixture-token-not-a-secret"),
        "CustomHeader MUST be sent verbatim without Bearer prefix"
    );
    Ok(())
}

#[test]
fn t_m88_01_completions_decoder_accepts_llamacpp_timings_and_rejects_unknown_fields() -> TestResult
{
    let nemotron_sse = concat!(
        "data: {\"id\":\"chatcmpl-m88\",\"object\":\"chat.completion.chunk\",\"created\":1797489954,\"model\":\"nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB\",\"system_fingerprint\":\"b13368-7b923e60a\",\"id_slot\":0,\"prompt_progress\":{\"total\":26,\"cache\":0,\"processed\":26,\"time_ms\":12},\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":null},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"chatcmpl-m88\",\"object\":\"chat.completion.chunk\",\"created\":1797489954,\"model\":\"nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"plan\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"chatcmpl-m88\",\"object\":\"chat.completion.chunk\",\"created\":1797489954,\"model\":\"nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"{\\\"ok\\\":true}\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"chatcmpl-m88\",\"object\":\"chat.completion.chunk\",\"created\":1797489954,\"model\":\"nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"id\":\"chatcmpl-m88\",\"object\":\"chat.completion.chunk\",\"created\":1797489954,\"model\":\"nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB\",\"system_fingerprint\":\"b13368-7b923e60a\",\"choices\":[],\"usage\":{\"completion_tokens\":6,\"prompt_tokens\":26,\"total_tokens\":32,\"prompt_tokens_details\":{\"cached_tokens\":0}},\"timings\":{\"cache_n\":0,\"prompt_n\":26,\"prompt_ms\":142.5,\"predicted_n\":6,\"predicted_ms\":167.2}}\n\n",
        "data: [DONE]\n\n"
    );
    let out = decoder::decode(
        ConversationDialect::OpenaiChatCompletions,
        nemotron_sse.as_bytes(),
    )?;
    assert_eq!(out.terminal, ConversationTerminal::Complete);
    assert_eq!(out.text, "{\"ok\":true}");
    assert_eq!(
        out.reported_model.as_deref(),
        Some("nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB")
    );
    let usage = out.usage.ok_or("missing usage")?;
    assert_eq!(usage.input, Some(26));
    assert_eq!(usage.output, Some(6));
    assert!(!out.usage_incoherent);

    assert!(
        decoder::decode(
            ConversationDialect::OpenaiChatCompletions,
            nemotron_sse
                .replace("\"id_slot\":0,", "\"evil_field\":true,")
                .as_bytes(),
        )
        .is_err(),
        "unknown non-llama.cpp chunk field MUST remain rejected"
    );
    assert!(
        decoder::decode(
            ConversationDialect::OpenaiChatCompletions,
            nemotron_sse
                .replace(
                    "\"content\":\"{\\\"ok\\\":true}\"",
                    "\"tool_calls\":[{\"id\":\"call_1\",\"type\":\"function\"}]"
                )
                .as_bytes(),
        )
        .is_err(),
        "tool_calls in delta MUST remain rejected by the conversation stream decoder"
    );
    assert!(
        decoder::decode(
            ConversationDialect::OpenaiChatCompletions,
            nemotron_sse
                .replace(
                    "\"finish_reason\":\"stop\"",
                    "\"finish_reason\":\"tool_calls\""
                )
                .as_bytes(),
        )
        .is_err(),
        "finish_reason=tool_calls MUST remain rejected by the conversation stream decoder"
    );
    Ok(())
}

#[test]
fn t_m88_02_conversation_with_enable_thinking_requires_non_cloud_chat_completions() -> TestResult {
    let base = request(8443, ConversationDialect::OpenaiChatCompletions)?;
    let base_digest = base.payload_digest()?;
    // ExternalCloud default rejects with_enable_thinking.
    assert!(base.with_enable_thinking(false).is_err());

    // SelfHostedPrivate accepts and updates both request_body and encoded/digest.
    let self_hosted = request(8443, ConversationDialect::OpenaiChatCompletions)?
        .with_placement(PlacementClass::SelfHostedPrivate)?
        .with_enable_thinking(false)?;
    assert_eq!(
        self_hosted.request_body().get("chat_template_kwargs"),
        Some(&json!({ "enable_thinking": false }))
    );
    assert!(
        std::str::from_utf8(&self_hosted.encoded)?
            .contains("\"chat_template_kwargs\":{\"enable_thinking\":false}")
    );
    assert_ne!(self_hosted.payload_digest()?, base_digest);

    // Switching back to ExternalCloud after enabling fails closed.
    assert!(
        self_hosted
            .with_placement(PlacementClass::ExternalCloud)
            .is_err()
    );

    // Non-chat-completions dialect fails closed even on SelfHostedPrivate.
    assert!(
        request(8443, ConversationDialect::OpenaiResponses)?
            .with_placement(PlacementClass::SelfHostedPrivate)?
            .with_enable_thinking(false)
            .is_err()
    );
    Ok(())
}

#[test]
fn t_m183_openrouter_free_only_guard_blocks_paid_and_allows_free_models() {
    use crate::transport::{enforce_openrouter_free_only_str, is_openrouter_free_model};

    // Free models allowed under OPENROUTER_FREE_ONLY=true
    assert!(is_openrouter_free_model(
        "meta-llama/llama-3.3-70b-instruct:free"
    ));
    assert!(is_openrouter_free_model("openrouter/free"));
    assert!(
        enforce_openrouter_free_only_str(
            "https://openrouter.ai/api/v1/chat/completions",
            "openrouter",
            "meta-llama/llama-3.3-70b-instruct:free",
            true,
        )
        .is_ok()
    );
    assert!(
        enforce_openrouter_free_only_str(
            "https://openrouter.ai/api/v1/chat/completions",
            "openai-compatible",
            "openrouter/free",
            true,
        )
        .is_ok()
    );

    // Paid OpenRouter models MUST fail closed (0 network dispatch) when enforced=true
    for paid in [
        "openai/gpt-4o",
        "anthropic/claude-sonnet-4",
        "google/gemini-2.5-pro",
        "openai/gpt-4o-mini:nitro",
        "",
    ] {
        assert!(
            enforce_openrouter_free_only_str(
                "https://openrouter.ai/api/v1/chat/completions",
                "openrouter",
                paid,
                true,
            )
            .is_err(),
            "paid OpenRouter model {paid:?} must be refused under OPENROUTER_FREE_ONLY=true"
        );
        // Even if provider string is disguised as openai-compatible, openrouter.ai host is caught!
        assert!(
            enforce_openrouter_free_only_str(
                "https://openrouter.ai/api/v1/chat/completions",
                "openai-compatible",
                paid,
                true,
            )
            .is_err(),
            "openrouter.ai host with paid model {paid:?} must be refused"
        );
    }

    // Non-OpenRouter providers are unaffected by OPENROUTER_FREE_ONLY=true
    assert!(
        enforce_openrouter_free_only_str(
            "https://api.openai.com/v1/responses",
            "openai",
            "gpt-6-luna",
            true,
        )
        .is_ok()
    );
    assert!(
        enforce_openrouter_free_only_str(
            "https://api.anthropic.com/v1/messages",
            "anthropic",
            "claude-haiku-5-5",
            true,
        )
        .is_ok()
    );
    // When enforced=false, OpenRouter non-free is not blocked by this guard.
    assert!(
        enforce_openrouter_free_only_str(
            "https://openrouter.ai/api/v1/chat/completions",
            "openrouter",
            "openai/gpt-4o",
            false,
        )
        .is_ok()
    );
}

#[tokio::test]
async fn t_m183_airgap_local_llm_503_fails_closed_with_zero_cloud_fallback() -> TestResult {
    let tls = TlsFixture::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let worker = serve(
        listener,
        tls.server.clone(),
        response(
            "503 Service Unavailable",
            "Content-Type: application/json\r\n",
            "{\"error\":\"ovtp-local-llm unavailable\"}",
            40,
        ),
    );
    let broker = BrokerFixture::new()?;
    let req = FrozenRemoteConversationRequest::new(
        &format!("https://localhost:{port}/v1/chat/completions"),
        "openai-compatible",
        ConversationDialect::OpenaiChatCompletions,
        "nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB",
        ProfileRef::new(
            "prof-airgap-nemotron",
            1,
            Sha256Digest::from_bytes(b"airgap"),
        )?,
        Some(broker.secret.clone()),
        DataLocality::ApprovedRemote,
        &history()?,
        default_test_limits(),
    )?
    .with_placement(PlacementClass::SelfHostedPrivate)?
    .with_enable_thinking(false)?;

    let adopt = Adoption::new(false);
    let exec = run_with_secret(&broker, req, &adopt, tls.ca.clone()).await?;
    // 503 on Airgap local LLM MUST fail closed as OutcomeUnknown, ZERO result, ZERO retry, ZERO Cloud fallback!
    assert!(
        exec.result.is_none(),
        "503 must never synthesize an assistant answer"
    );
    assert!(
        exec.refusal.is_none(),
        "503 is an outage, not a 4xx refusal"
    );
    assert!(exec.rate_limited.is_none(), "503 is not 429 rate-limit");
    assert!(
        matches!(
            exec.receipt,
            Err(unleash_action_broker::ActionBrokerError::OutcomeUnknown { .. })
        ),
        "503 from local Airgap LLM must fail closed with OutcomeUnknown without retry or Cloud fallback: {:?}",
        exec.receipt
    );
    let captured = worker.await??;
    assert!(
        std::str::from_utf8(&captured.request)?
            .starts_with("POST /v1/chat/completions HTTP/1.1\r\n"),
        "exactly one request to local Airgap LLM endpoint"
    );
    Ok(())
}
