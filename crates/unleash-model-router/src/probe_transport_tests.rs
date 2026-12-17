// SPDX-License-Identifier: Apache-2.0
//! T-F012-015 / AC-F012-015 / REQ-MODEL-015 : transport d'une sonde de génération vers une
//! destination distante approuvée, derrière le courtier existant et son journal. Serveur TLS de
//! boucle locale ; aucune clé réelle, aucun réseau hors de la boucle, aucune redirection suivie.

use crate::probe_transport::{
    AdmittedProbe, FrozenProbeRequest, ProbeDispatchPermit, ProbeExecution, ProbeLimits,
    ProbeObservation, ProbeObservationPort, ProbeTlsRoots, ProbeTransportError,
    execute_remote_probe,
};
use crate::provider_answer::{ModelDivergence, ProviderRefusal, RefusedByProvider};
use crate::transport::{BrokerDispatch, ProfileRef, RateLimited, RetryAfter};
use crate::transport_tests::TlsFixture;
use secrecy::SecretString;
use std::collections::BTreeSet;
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::{TlsAcceptor, rustls::ServerConfig};
use unleash_action_broker::{
    ActionBroker, ActionBrokerError, ActionIntent, ActionProvenance, ActionSubject, AuthorityLayer,
    AuthorizationOutcome, BoxFuture, BrokerConfig, BrokerJournalEntry, BrokerJournalError,
    BrokerJournalPort, EffectiveAuthority, EffectsClass, IsolationMode, IsolationRequirements,
    LocalAuthorityFallbackPolicy, NormalizedResourceRef, ScopeKind, SecretStore,
    compute_effective_authority,
};
use unleash_domain::{
    ActionId, ActorId, AuthorityGeneration, DaemonEpoch, DataLocality, Fence, LineageFence,
    ModelPolicy, ReconcileStrategy, Revision, SecretRef, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    canonicalize_to_vec,
    provider_probe::{
        ProbeTerminalKind, ProbeUsage, REMOTE_PROBE_OUTCOME_UNKNOWN,
        REMOTE_PROBE_PERMIT_UNAVAILABLE, REMOTE_PROBE_RATE_LIMITED_UNMAPPED, RemoteProbeDialect,
        RemoteProbePlacement, remote_probe_body,
    },
};
use unleash_testkit::{
    BrokerExecutionSpy, DeterministicIdGenerator, ManualClock, ManualClockTimer,
    SecretResolutionSpy, TestIsolationProbe,
};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const TOKEN: &str = "probe-fixture-token-not-a-secret";
const PROMPT: &str = "Reply with the word OK.";
const RESPONSES: &str = include_str!("../fixtures/openai-responses-2026-11-18-text.sse");
const MESSAGES: &str = include_str!("../fixtures/anthropic-messages-2026-11-18-text.sse");
const NOW: i64 = 1_767_225_600_000;
const DEADLINE: TimestampMs = TimestampMs::new(NOW + 60_000);
const ACTION: ActionId = ActionId::from_u128(100);

struct Broker {
    engine: ActionBroker,
    clock: Arc<ManualClock>,
    fence: LineageFence,
    secrets: SecretResolutionSpy<unleash_testkit::InMemoryTestSecretStore>,
    secret: SecretRef,
}

impl Broker {
    fn new() -> TestResult<Self> {
        let clock = Arc::new(ManualClock::new(NOW));
        let fence = LineageFence::new(
            AuthorityGeneration::from_u128(2),
            DaemonEpoch::INITIAL,
            Fence::new(1),
        );
        let broker = ActionBroker::new(
            clock.clone(),
            clock.clone(),
            Arc::new(ManualClockTimer::new(clock.as_ref().clone())),
            Arc::new(DeterministicIdGenerator::new(702)),
            Arc::new(TestIsolationProbe::standard_available()),
            Arc::new(BrokerExecutionSpy::new()),
            Arc::new(LocalAuthorityFallbackPolicy::default()),
            BrokerConfig::for_test(fence),
            Arc::new(AcceptingJournal),
        );
        let secrets = SecretResolutionSpy::in_memory();
        let secret = SecretRef::new("probe-fixture-credential")?;
        secrets.store(&secret, SecretString::from(TOKEN.to_owned()))?;
        Ok(Self {
            engine: broker,
            clock,
            fence,
            secrets,
            secret,
        })
    }
}

struct AcceptingJournal;

impl BrokerJournalPort for AcceptingJournal {
    fn append<'a>(
        &'a self,
        _entry: &'a BrokerJournalEntry,
    ) -> BoxFuture<'a, Result<(), BrokerJournalError>> {
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct Port {
    persisted: Mutex<Vec<ProbeObservation>>,
}

impl ProbeObservationPort for Port {
    fn persist<'a>(
        &'a self,
        observation: &'a ProbeObservation,
    ) -> BoxFuture<'a, Result<(), ProbeTransportError>> {
        Box::pin(async move {
            self.persisted
                .lock()
                .map_err(|_| ProbeTransportError::StagingUnavailable)?
                .push(observation.clone());
            Ok(())
        })
    }
}

struct Capture {
    request: Vec<u8>,
    connected: bool,
    second: bool,
}

async fn serve(
    listener: TcpListener,
    tls: Arc<ServerConfig>,
    response: String,
    done: tokio::sync::oneshot::Receiver<()>,
) -> std::io::Result<Capture> {
    let accepted = tokio::select! {
        res = tokio::time::timeout(Duration::from_secs(4), listener.accept()) => Some(res??),
        _ = done => tokio::time::timeout(Duration::from_millis(150), listener.accept())
            .await
            .ok()
            .transpose()?,
    };
    let Some((socket, _)) = accepted else {
        return Ok(Capture {
            request: Vec::new(),
            connected: false,
            second: false,
        });
    };
    let mut bytes = Vec::new();
    if let Ok(Ok(mut stream)) = tokio::time::timeout(
        Duration::from_secs(4),
        TlsAcceptor::from(tls).accept(socket),
    )
    .await
    {
        let mut buffer = [0_u8; 1024];
        while bytes.len() < 131_072 {
            let read = tokio::time::timeout(Duration::from_secs(4), stream.read(&mut buffer)).await;
            let Ok(Ok(n)) = read else {
                break;
            };
            if n == 0 {
                break;
            }
            bytes.extend_from_slice(buffer.get(..n).ok_or(std::io::ErrorKind::InvalidData)?);
            if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                let header = String::from_utf8_lossy(
                    bytes.get(..end).ok_or(std::io::ErrorKind::InvalidData)?,
                );
                let len = header
                    .lines()
                    .find_map(|line| {
                        line.split_once(':')
                            .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                            .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                if bytes.len() >= end + 4 + len {
                    break;
                }
            }
        }
        if !bytes.is_empty() {
            stream.write_all(response.as_bytes()).await?;
            stream.shutdown().await?;
        }
    }
    let second = tokio::time::timeout(Duration::from_millis(150), listener.accept())
        .await
        .is_ok();
    Ok(Capture {
        request: bytes,
        connected: true,
        second,
    })
}

fn sse(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn redirect(location: &str) -> String {
    format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

fn body(dialect: RemoteProbeDialect) -> TestResult<Vec<u8>> {
    Ok(canonicalize_to_vec(&remote_probe_body(
        dialect,
        "fixture-model",
        PROMPT,
        32,
    ))?)
}

fn provider(dialect: RemoteProbeDialect) -> &'static str {
    match dialect {
        RemoteProbeDialect::OpenaiResponses => "openai",
        RemoteProbeDialect::AnthropicMessages => "anthropic",
        RemoteProbeDialect::OpenaiChatCompletions => "openai_compatible",
        RemoteProbeDialect::GoogleGeminiNative => "google_gemini",
    }
}

fn route(dialect: RemoteProbeDialect, port: u16) -> String {
    match dialect {
        RemoteProbeDialect::OpenaiResponses => format!("https://localhost:{port}/v1/responses"),
        RemoteProbeDialect::AnthropicMessages => format!("https://localhost:{port}/v1/messages"),
        RemoteProbeDialect::OpenaiChatCompletions => {
            format!("https://localhost:{port}/v1/chat/completions")
        }
        RemoteProbeDialect::GoogleGeminiNative => {
            format!(
                "https://localhost:{port}/v1beta/models/fixture-model:streamGenerateContent?alt=sse"
            )
        }
    }
}

fn request(dialect: RemoteProbeDialect, port: u16) -> TestResult<FrozenProbeRequest> {
    let placement = RemoteProbePlacement {
        endpoint: route(dialect, port),
        host: "localhost".to_owned(),
        port,
        evidence_digest: Sha256Digest::from_bytes(b"fixture placement"),
        admission_digest: Sha256Digest::from_bytes(b"fixture admission"),
        valid_until_ms: DEADLINE,
    };
    Ok(FrozenProbeRequest::from_admitted_body(AdmittedProbe {
        placement: &placement,
        dialect,
        host: "localhost",
        provider: provider(dialect),
        model: "fixture-model",
        profile: ProfileRef::new(
            "fixture-profile",
            1,
            Sha256Digest::from_bytes(b"fixture-profile"),
        )?,
        limits: ProbeLimits {
            connect_ms: 2_000,
            total_ms: 5_000,
        },
        body: body(dialect)?,
        secret_ref: Some(SecretRef::new("probe-fixture-credential")?),
    })?)
}

fn authority(broker: &Broker, locality: DataLocality) -> EffectiveAuthority {
    compute_effective_authority(
        None,
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: "provider_probe_mandate".into(),
            allowed_effects: Some(BTreeSet::from([EffectsClass::ModelDispatch])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from(["model.provider_probe".into()])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(Vec::new()),
            allowed_network_hosts: Some(BTreeSet::from(["localhost".into()])),
            allowed_secret_refs: Some(BTreeSet::from([broker.secret.as_opaque_str().to_owned()])),
            model_policy: ModelPolicy::AllowedBounded,
            data_locality: locality,
            isolation_mode: IsolationMode::Standard,
            require_action_isolation: false,
            max_scope_kind: ScopeKind::Global,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    )
}

fn intent(
    broker: &Broker,
    dialect: RemoteProbeDialect,
    port: u16,
    authority: &EffectiveAuthority,
    payload_digest: Sha256Digest,
) -> TestResult<ActionIntent> {
    Ok(ActionIntent {
        action_id: ACTION,
        subject: ActionSubject::new_control_plane(
            ActorId::new("fixture")?,
            "fixture-receipt".into(),
        )?,
        project_id: None,
        verb: "model.provider_probe".into(),
        resource_refs: vec![
            NormalizedResourceRef::ModelTarget {
                provider: provider(dialect).into(),
                model_id: "fixture-model".into(),
                locality: DataLocality::ApprovedRemote,
            },
            NormalizedResourceRef::NetworkEndpoint {
                host: "localhost".into(),
                port: Some(port),
                is_private_or_loopback: true,
            },
        ],
        payload_digest,
        reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
        effects_class: EffectsClass::ModelDispatch,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: broker.fence,
        action_deadline: DEADLINE,
        isolation_requirements: IsolationRequirements::from_authority(authority),
        secret_refs: vec![broker.secret.clone()],
        provenance: ActionProvenance::EngineInternal,
    })
}

struct Exchange {
    execution: ProbeExecution,
    port: Arc<Port>,
    permit: Option<ProbeDispatchPermit>,
    request: FrozenProbeRequest,
}

/// Un serveur TLS de fixture, une sonde autorisée par le courtier, un échange au plus.
async fn exchange(
    tls: &TlsFixture,
    dialect: RemoteProbeDialect,
    response: impl FnOnce(u16) -> String,
    roots: &ProbeTlsRoots,
    payload_digest: Option<Sha256Digest>,
    refuse_permit: bool,
) -> TestResult<(Capture, Exchange)> {
    let source = TcpListener::bind("127.0.0.1:0").await?;
    let port = source.local_addr()?.port();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let worker = tokio::spawn(serve(source, tls.server.clone(), response(port), done_rx));
    let broker = Broker::new()?;
    let request = request(dialect, port)?;
    let authority = authority(&broker, DataLocality::ApprovedRemote);
    let intent = intent(
        &broker,
        dialect,
        port,
        &authority,
        payload_digest.unwrap_or_else(|| request.body_digest()),
    )?;
    let decision = match broker.engine.authorize_action(intent, &authority).await? {
        AuthorizationOutcome::Authorized(decision) => decision,
        AuthorizationOutcome::ApprovalRequired { .. } => return Err("unexpected approval".into()),
    };
    let sink = Arc::new(Port::default());
    let taken = Arc::new(Mutex::new(None));
    let permit_sink = Arc::clone(&taken);
    let execution = execute_remote_probe(
        request.clone(),
        BrokerDispatch {
            broker: &broker.engine,
            action: ACTION,
            decision: &decision.decision_ref,
            fence: broker.fence,
            authority: &authority,
            clock: broker.clock.clone(),
            secrets: &broker.secrets,
        },
        sink.as_ref(),
        move |permit| {
            if refuse_permit {
                return Err(ProbeTransportError::InvalidRequest);
            }
            *permit_sink
                .lock()
                .map_err(|_| ProbeTransportError::StagingUnavailable)? = Some(permit);
            Ok(())
        },
        roots,
    )
    .await?;
    let _ = done_tx.send(());
    let permit = taken.lock().map_err(|_| "permit sink poisoned")?.take();
    let seen = worker.await??;
    Ok((
        seen,
        Exchange {
            execution,
            port: sink,
            permit,
            request,
        },
    ))
}

fn persisted(port: &Port) -> Vec<ProbeObservation> {
    port.persisted.lock().unwrap().clone()
}

fn text(capture: &Capture) -> String {
    String::from_utf8_lossy(&capture.request).to_ascii_lowercase()
}

async fn unused(listener: &TcpListener) -> bool {
    tokio::time::timeout(Duration::from_millis(150), listener.accept())
        .await
        .is_err()
}

// T-F012-001/015 / AC-F012-001 / REQ-MODEL-001 REQ-MODEL-015 : la sonde Responses envoie exactement
// le corps figé, avec la seule référence de fixture résolue par le courtier, sur la seule route
// autorisée ; le permis est pris avant l'échange et l'usage observé est proposé au port.
#[tokio::test]
async fn t_f012_015_responses_probe_sends_the_frozen_body_with_the_fixture_credential() -> TestResult
{
    let tls = TlsFixture::new()?;
    let roots = ProbeTlsRoots::pinned(std::slice::from_ref(&tls.ca_der))?;
    let (seen, exchange) = exchange(
        &tls,
        RemoteProbeDialect::OpenaiResponses,
        |_| sse(RESPONSES),
        &roots,
        None,
        false,
    )
    .await?;
    let sent = text(&seen);
    assert!(
        sent.starts_with("post /v1/responses http/1.1\r\n"),
        "{sent}"
    );
    assert!(sent.contains("authorization: bearer probe-fixture-token-not-a-secret"));
    assert!(!sent.contains("x-api-key"));
    assert!(
        seen.request
            .ends_with(&body(RemoteProbeDialect::OpenaiResponses)?)
    );
    assert!(!seen.second);
    let receipt = exchange.execution.receipt?;
    assert_eq!(receipt.state, unleash_domain::ActionState::ObservedSuccess);
    let observations = persisted(&exchange.port);
    assert_eq!(observations.len(), 1);
    assert_eq!(
        receipt.output_digest,
        Some(
            observations
                .first()
                .ok_or("observation attendue")?
                .outcome_digest
        )
    );
    // REQ-MODEL-011 : le compteur de raisonnement rapporté par la fixture vaut 1 ; il n'est
    // ni fondu dans la sortie ni fabriqué.
    assert_eq!(
        observations.first().ok_or("observation attendue")?.usage,
        Some(ProbeUsage {
            input: Some(0),
            cached_input: Some(0),
            cache_write: Some(0),
            output: Some(2),
            reasoning: Some(1),
        })
    );
    let permit = exchange.permit.ok_or("permis attendu avant l'échange")?;
    assert_eq!(permit.dispatch_id, receipt.dispatch_id);
    assert_eq!(
        permit.request_digest,
        observations
            .first()
            .ok_or("observation attendue")?
            .request_digest
    );
    assert_eq!(permit.request_digest, exchange.request.payload_digest());
    Ok(())
}

// T-F012-001/015 / AC-F012-001 / REQ-MODEL-001 REQ-MODEL-015 : la sonde Messages suit son dialecte
// propre (`x-api-key`, version d'API, `/v1/messages`), sans jamais emprunter l'authentification
// d'un autre fournisseur.
#[tokio::test]
async fn t_f012_015_messages_probe_uses_its_own_dialect_route_and_credential() -> TestResult {
    let tls = TlsFixture::new()?;
    let roots = ProbeTlsRoots::pinned(std::slice::from_ref(&tls.ca_der))?;
    let (seen, exchange) = exchange(
        &tls,
        RemoteProbeDialect::AnthropicMessages,
        |_| sse(MESSAGES),
        &roots,
        None,
        false,
    )
    .await?;
    let sent = text(&seen);
    assert!(sent.starts_with("post /v1/messages http/1.1\r\n"), "{sent}");
    assert!(sent.contains("x-api-key: probe-fixture-token-not-a-secret"));
    assert!(sent.contains("anthropic-version: 2023-06-01"));
    assert!(!sent.contains("authorization:"));
    assert!(
        seen.request
            .ends_with(&body(RemoteProbeDialect::AnthropicMessages)?)
    );
    let receipt = exchange.execution.receipt?;
    assert_eq!(receipt.state, unleash_domain::ActionState::ObservedSuccess);
    // Ce dialecte ne rapporte ni écriture de cache ni raisonnement : absents, jamais zéro.
    assert_eq!(
        persisted(&exchange.port)
            .first()
            .ok_or("observation attendue")?
            .usage,
        Some(ProbeUsage {
            input: Some(0),
            cached_input: Some(0),
            cache_write: None,
            output: Some(3),
            reasoning: None,
        })
    );
    Ok(())
}

// T-F012-015 / AC-F012-015 / REQ-MODEL-015 : une redirection n'entraîne ni corps ni secret vers une
// autre destination ; l'issue reste inconnue, jamais un succès, et rien n'est observé.
#[tokio::test]
async fn t_f012_015_probe_redirect_never_forwards_body_or_credential() -> TestResult {
    let tls = TlsFixture::new()?;
    let roots = ProbeTlsRoots::pinned(std::slice::from_ref(&tls.ca_der))?;
    let destination = TcpListener::bind("127.0.0.1:0").await?;
    let location = format!(
        "https://localhost:{}/v1/responses",
        destination.local_addr()?.port()
    );
    let (seen, exchange) = exchange(
        &tls,
        RemoteProbeDialect::OpenaiResponses,
        |_| redirect(&location),
        &roots,
        None,
        false,
    )
    .await?;
    assert!(text(&seen).contains("authorization: bearer probe-fixture-token-not-a-secret"));
    assert!(!seen.second);
    assert!(unused(&destination).await);
    assert!(matches!(
        exchange.execution.receipt,
        Err(ActionBrokerError::OutcomeUnknown { reason, .. })
            if reason == REMOTE_PROBE_OUTCOME_UNKNOWN
    ));
    assert!(persisted(&exchange.port).is_empty());
    assert!(
        exchange.permit.is_some(),
        "le dispatch est engagé : la place reste à réconcilier"
    );
    Ok(())
}

// T-F012-007/015 / AC-F012-013 / REQ-MODEL-007 REQ-MODEL-015 : une autorité de certification
// inconnue de la validation en vigueur n'envoie jamais la requête ; l'issue reste inconnue.
#[tokio::test]
async fn t_f012_015_probe_untrusted_certificate_never_sends_the_request() -> TestResult {
    let tls = TlsFixture::new()?;
    let roots = ProbeTlsRoots::platform();
    let (seen, exchange) = exchange(
        &tls,
        RemoteProbeDialect::OpenaiResponses,
        |_| sse(RESPONSES),
        &roots,
        None,
        false,
    )
    .await?;
    assert!(
        seen.request.is_empty(),
        "aucun octet HTTP après un échec TLS"
    );
    assert!(!seen.second);
    assert!(matches!(
        exchange.execution.receipt,
        Err(ActionBrokerError::OutcomeUnknown { .. })
    ));
    assert!(persisted(&exchange.port).is_empty());
    Ok(())
}

// T-F012-015 / AC-F012-015 / REQ-MODEL-015 : sous `data_locality=local_only`, le courtier refuse
// la sonde distante avant tout socket, même pour un nom d'hôte de boucle.
#[tokio::test]
async fn t_f012_015_local_only_authority_refuses_the_remote_probe_before_any_socket() -> TestResult
{
    let source = TcpListener::bind("127.0.0.1:0").await?;
    let port = source.local_addr()?.port();
    let broker = Broker::new()?;
    let request = request(RemoteProbeDialect::OpenaiResponses, port)?;
    let authority = authority(&broker, DataLocality::LocalOnly);
    let intent = intent(
        &broker,
        RemoteProbeDialect::OpenaiResponses,
        port,
        &authority,
        request.body_digest(),
    )?;
    let refused = broker.engine.authorize_action(intent, &authority).await;
    assert!(matches!(
        refused,
        Err(ActionBrokerError::DataLocalityViolation { .. })
    ));
    assert!(unused(&source).await);
    Ok(())
}

// T-F012-007 / AC-F012-007 / REQ-MODEL-007 : sans le permis exact du dispatch, l'exécuteur
// établit un refus sans effet avant toute requête.
#[tokio::test]
async fn t_f012_007_probe_without_its_permit_is_refused_before_any_request() -> TestResult {
    let tls = TlsFixture::new()?;
    let roots = ProbeTlsRoots::pinned(std::slice::from_ref(&tls.ca_der))?;
    let (seen, exchange) = exchange(
        &tls,
        RemoteProbeDialect::OpenaiResponses,
        |_| sse(RESPONSES),
        &roots,
        None,
        true,
    )
    .await?;
    assert!(!seen.connected);
    assert!(seen.request.is_empty());
    assert!(!seen.second);
    assert!(matches!(
        exchange.execution.receipt,
        Err(ActionBrokerError::ContractViolation { reason, .. })
            if reason == REMOTE_PROBE_PERMIT_UNAVAILABLE
    ));
    assert!(exchange.permit.is_none());
    assert!(persisted(&exchange.port).is_empty());
    Ok(())
}

// T-F012-015 / AC-F012-015 / REQ-MODEL-015 : une intention dont l'empreinte diffère du corps figé
// est rejetée par le transport lui-même, avant toute requête.
#[tokio::test]
async fn t_f012_015_probe_intent_diverging_from_the_frozen_body_is_rejected() -> TestResult {
    let tls = TlsFixture::new()?;
    let roots = ProbeTlsRoots::pinned(std::slice::from_ref(&tls.ca_der))?;
    let (seen, exchange) = exchange(
        &tls,
        RemoteProbeDialect::OpenaiResponses,
        |_| sse(RESPONSES),
        &roots,
        Some(Sha256Digest::from_bytes(b"another body")),
        false,
    )
    .await?;
    assert!(!seen.connected);
    assert!(seen.request.is_empty());
    assert!(!seen.second);
    assert!(matches!(
        exchange.execution.receipt,
        Err(ActionBrokerError::ContractViolation { reason, .. })
            if reason == "remote_probe_binding_rejected"
    ));
    assert!(exchange.permit.is_none());
    Ok(())
}

async fn assert_http_refusal_case(
    tls: &TlsFixture,
    roots: &ProbeTlsRoots,
    status: u16,
    expected: ProviderRefusal,
) -> TestResult {
    let body = r#"{"error":{"message":"sensitive-backend-detail"}}"#;
    let reply = format!(
        "HTTP/1.1 {status} Refused\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let (seen, ex) = exchange(
        tls,
        RemoteProbeDialect::OpenaiResponses,
        |_| reply,
        roots,
        None,
        false,
    )
    .await?;
    assert!(!seen.second, "aucune seconde tentative sur refus {status}");
    assert!(matches!(
        &ex.execution.receipt,
        Err(ActionBrokerError::ContractViolation { reason, .. })
            if reason == expected.reason()
    ));
    let refusal = ex
        .execution
        .diagnostics
        .refusal?
        .ok_or("refus fournisseur attendu")?;
    assert_eq!(
        refusal,
        RefusedByProvider {
            action_id: ACTION,
            dispatch_id: refusal.dispatch_id,
            status,
            refusal: expected,
        }
    );
    assert!(persisted(&ex.port).is_empty());
    Ok(())
}

// F012-R02 : les refus avant génération (401/403/404/400) rendent un échec certain sans effet
// ni corps brut ; 429 conserve `Retry-After` sans second POST et garde l'issue inconnue ;
// 5xx et coupure après envoi restent inconnus.
#[tokio::test]
async fn t_f012_r02_probe_classifies_http_refusals_and_rate_limits_without_retry() -> TestResult {
    let tls = TlsFixture::new()?;
    let roots = ProbeTlsRoots::pinned(std::slice::from_ref(&tls.ca_der))?;
    let cases = [
        (401, ProviderRefusal::AuthenticationRefused),
        (403, ProviderRefusal::AccessRefused),
        (404, ProviderRefusal::ModelUnavailable),
        (400, ProviderRefusal::RequestRejected),
    ];
    for (status, expected) in cases {
        assert_http_refusal_case(&tls, &roots, status, expected).await?;
    }

    // 429 : conserve `Retry-After` borné sans deuxième POST ; l'issue reste inconnue.
    let (seen_429, ex_429) = exchange(
        &tls,
        RemoteProbeDialect::OpenaiResponses,
        |_| "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 42\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned(),
        &roots,
        None,
        false,
    )
    .await?;
    assert!(!seen_429.second);
    assert!(matches!(
        &ex_429.execution.receipt,
        Err(ActionBrokerError::OutcomeUnknown { reason, .. })
            if reason == REMOTE_PROBE_RATE_LIMITED_UNMAPPED
    ));
    let rate_limit = ex_429
        .execution
        .diagnostics
        .rate_limited?
        .ok_or("observation 429 attendue")?;
    assert_eq!(
        rate_limit,
        RateLimited {
            action_id: ACTION,
            dispatch_id: rate_limit.dispatch_id,
            retry_after: RetryAfter::Seconds(42),
        }
    );

    // 503 : garde l'issue inconnue sans classer comme refus certain.
    let (seen_503, ex_503) = exchange(
        &tls,
        RemoteProbeDialect::OpenaiResponses,
        |_| {
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_owned()
        },
        &roots,
        None,
        false,
    )
    .await?;
    assert!(!seen_503.second);
    assert!(matches!(
        &ex_503.execution.receipt,
        Err(ActionBrokerError::OutcomeUnknown { reason, .. })
            if reason == REMOTE_PROBE_OUTCOME_UNKNOWN
    ));
    assert!(ex_503.execution.diagnostics.refusal?.is_none());

    // Coupure au milieu d'un flux SSE 200 : reste inconnue.
    let truncated_sse = RESPONSES
        .split("event: response.completed")
        .next()
        .ok_or("fixture coupure")?;
    let (seen_drop, ex_drop) = exchange(
        &tls,
        RemoteProbeDialect::OpenaiResponses,
        |_| sse(truncated_sse),
        &roots,
        None,
        false,
    )
    .await?;
    assert!(!seen_drop.second);
    assert!(matches!(
        &ex_drop.execution.receipt,
        Err(ActionBrokerError::OutcomeUnknown { reason, .. })
            if reason == REMOTE_PROBE_OUTCOME_UNKNOWN
    ));
    Ok(())
}

// F012-R03 : OpenAI Responses soustrait `cached_tokens` de `input_tokens` ; Anthropic Messages garde
// ses compteurs déjà disjoints ; un compteur OpenAI incohérent (`cached > input`) garde l'usage `None`
// et signale `usage_incoherent`.
#[tokio::test]
async fn t_f012_r03_probe_normalizes_disjoint_cache_usage_per_provider() -> TestResult {
    let tls = TlsFixture::new()?;
    let roots = ProbeTlsRoots::pinned(std::slice::from_ref(&tls.ca_der))?;

    // OpenAI Responses : total 1000 dont 600 cachés -> normalisé à input=400, cached=600.
    let openai_cached = RESPONSES
        .replace("\"input_tokens\":0", "\"input_tokens\":1000")
        .replace("\"output_tokens\":2", "\"output_tokens\":10")
        .replace("\"cached_tokens\":0", "\"cached_tokens\":600")
        .replace("\"reasoning_tokens\":1", "\"reasoning_tokens\":0");
    let (_, ex_openai) = exchange(
        &tls,
        RemoteProbeDialect::OpenaiResponses,
        |_| sse(&openai_cached),
        &roots,
        None,
        false,
    )
    .await?;
    ex_openai.execution.receipt?;
    let obs_openai = persisted(&ex_openai.port)
        .into_iter()
        .next()
        .ok_or("observation OpenAI attendue")?;
    assert!(!obs_openai.usage_incoherent);
    assert_eq!(
        obs_openai.usage,
        Some(ProbeUsage {
            input: Some(400),
            cached_input: Some(600),
            cache_write: Some(0),
            output: Some(10),
            reasoning: Some(0),
        })
    );

    // Anthropic Messages : input 400 + cache_read 600 + cache_creation 0 reste disjoint (400 / 600).
    let anthropic_cached = MESSAGES
        .replace("\"input_tokens\":0", "\"input_tokens\":400")
        .replace(
            "\"cache_read_input_tokens\":0",
            "\"cache_read_input_tokens\":600,\"cache_creation_input_tokens\":0",
        )
        .replace("\"output_tokens\":3", "\"output_tokens\":10");
    let (_, ex_anthropic) = exchange(
        &tls,
        RemoteProbeDialect::AnthropicMessages,
        |_| sse(&anthropic_cached),
        &roots,
        None,
        false,
    )
    .await?;
    ex_anthropic.execution.receipt?;
    let obs_anthropic = persisted(&ex_anthropic.port)
        .into_iter()
        .next()
        .ok_or("observation Anthropic attendue")?;
    assert!(!obs_anthropic.usage_incoherent);
    assert_eq!(
        obs_anthropic.usage,
        Some(ProbeUsage {
            input: Some(400),
            cached_input: Some(600),
            cache_write: Some(0),
            output: Some(10),
            reasoning: None,
        })
    );

    // Compteurs OpenAI incohérents (cached 1200 > input 1000) : usage absent et incohérence signalée.
    let openai_incoherent = RESPONSES
        .replace("\"input_tokens\":0", "\"input_tokens\":1000")
        .replace("\"cached_tokens\":0", "\"cached_tokens\":1200");
    let (_, ex_bad) = exchange(
        &tls,
        RemoteProbeDialect::OpenaiResponses,
        |_| sse(&openai_incoherent),
        &roots,
        None,
        false,
    )
    .await?;
    ex_bad.execution.receipt?;
    let obs_bad = persisted(&ex_bad.port)
        .into_iter()
        .next()
        .ok_or("observation incohérente attendue")?;
    assert!(obs_bad.usage_incoherent);
    assert_eq!(obs_bad.usage, None);
    Ok(())
}

// F012-R04 : succès, refusal 2xx, troncature et divergence de modèle restent distincts sur la route probe.
#[tokio::test]
async fn t_f012_r04_probe_preserves_terminal_kind_and_reported_model_divergence() -> TestResult {
    let tls = TlsFixture::new()?;
    let roots = ProbeTlsRoots::pinned(std::slice::from_ref(&tls.ca_der))?;
    let openai_refusal = include_str!("../fixtures/openai-responses-2026-11-18-refusal.sse");
    let openai_truncated = include_str!("../fixtures/openai-responses-2026-11-18-incomplete.sse");
    let openai_invalid = include_str!("../fixtures/openai-responses-2026-11-18-function.sse");
    let diverged_success = RESPONSES.replace("\"fixture-model\"", "\"reported-snapshot-v2\"");

    for (payload, expected_kind, expected_model) in [
        (
            RESPONSES,
            ProbeTerminalKind::Complete,
            Some("fixture-model"),
        ),
        (openai_refusal, ProbeTerminalKind::Refusal, None),
        (openai_truncated, ProbeTerminalKind::Truncated, None),
        (openai_invalid, ProbeTerminalKind::InvalidContract, None),
        (
            diverged_success.as_str(),
            ProbeTerminalKind::Complete,
            Some("reported-snapshot-v2"),
        ),
    ] {
        let (_, ex) = exchange(
            &tls,
            RemoteProbeDialect::OpenaiResponses,
            |_| sse(payload),
            &roots,
            None,
            false,
        )
        .await?;
        ex.execution.receipt?;
        let obs = persisted(&ex.port)
            .into_iter()
            .next()
            .ok_or("observation attendue")?;
        assert_eq!(obs.terminal_kind, expected_kind);
        assert_eq!(obs.reported_model.as_deref(), expected_model);
        let divergence = ex.execution.diagnostics.divergence?;
        if expected_model == Some("reported-snapshot-v2") {
            assert_eq!(
                divergence,
                ModelDivergence::between("fixture-model", Some("reported-snapshot-v2"))
            );
        } else {
            assert_eq!(divergence, None);
        }
    }

    // Même distinction sur le dialecte Anthropic Messages, avec identité rapportée.
    let anthropic_refusal = MESSAGES.replace(
        "\"stop_reason\":\"end_turn\"",
        "\"stop_reason\":\"refusal\"",
    );
    let anthropic_truncated = MESSAGES.replace(
        "\"stop_reason\":\"end_turn\"",
        "\"stop_reason\":\"max_tokens\"",
    );
    let anthropic_diverged = MESSAGES.replace("\"fixture-model\"", "\"claude-reported-snapshot\"");
    for (payload, expected_kind, expected_model) in [
        (MESSAGES, ProbeTerminalKind::Complete, Some("fixture-model")),
        (
            anthropic_refusal.as_str(),
            ProbeTerminalKind::Refusal,
            Some("fixture-model"),
        ),
        (
            anthropic_truncated.as_str(),
            ProbeTerminalKind::Truncated,
            Some("fixture-model"),
        ),
        (
            anthropic_diverged.as_str(),
            ProbeTerminalKind::Complete,
            Some("claude-reported-snapshot"),
        ),
    ] {
        let (_, ex) = exchange(
            &tls,
            RemoteProbeDialect::AnthropicMessages,
            |_| sse(payload),
            &roots,
            None,
            false,
        )
        .await?;
        ex.execution.receipt?;
        let obs = persisted(&ex.port)
            .into_iter()
            .next()
            .ok_or("observation Anthropic attendue")?;
        assert_eq!(obs.terminal_kind, expected_kind);
        assert_eq!(obs.reported_model.as_deref(), expected_model);
    }
    Ok(())
}

#[tokio::test]
async fn bug_p1_4_anthropic_missing_usage_returns_none_not_zero_default() -> TestResult {
    let tls = TlsFixture::new()?;
    let roots = ProbeTlsRoots::pinned(std::slice::from_ref(&tls.ca_der))?;
    let anthropic_no_usage = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"fixture-model\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"OK\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    let (_, ex) = exchange(
        &tls,
        RemoteProbeDialect::AnthropicMessages,
        |_| sse(anthropic_no_usage),
        &roots,
        None,
        false,
    )
    .await?;
    ex.execution.receipt?;
    let obs = persisted(&ex.port)
        .into_iter()
        .next()
        .ok_or("observation Anthropic attendue")?;
    assert_eq!(obs.terminal_kind, ProbeTerminalKind::Complete);
    assert_eq!(obs.usage, None);
    Ok(())
}

#[test]
fn t_f_func_01_probe_accepts_gemini_alt_sse_and_openrouter_prefix_and_rejects_secret_query()
-> TestResult {
    let make_profile = || ProfileRef::new("prof-func01", 1, Sha256Digest::from_bytes(b"p"));
    let limits = ProbeLimits {
        connect_ms: 1_000,
        total_ms: 5_000,
    };
    let secret_ref = SecretRef::new("provider/test")?;

    // 1. Gemini native `:streamGenerateContent?alt=sse` MUST freeze cleanly.
    let gem_placement = RemoteProbePlacement {
        endpoint: String::from(
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse",
        ),
        host: String::from("generativelanguage.googleapis.com"),
        port: 443,
        evidence_digest: Sha256Digest::from_bytes(b"ev-gem"),
        admission_digest: Sha256Digest::from_bytes(b"adm-gem"),
        valid_until_ms: DEADLINE,
    };
    assert!(
        FrozenProbeRequest::from_admitted_body(AdmittedProbe {
            placement: &gem_placement,
            dialect: RemoteProbeDialect::GoogleGeminiNative,
            host: &gem_placement.host,
            provider: "google",
            model: "gemini-2.5-pro",
            profile: make_profile()?,
            limits,
            body: br#"{"contents":[]}"#.to_vec(),
            secret_ref: Some(secret_ref.clone()),
        })
        .is_ok(),
        "Gemini :streamGenerateContent?alt=sse probe MUST be accepted"
    );

    // 2. Gemini `?key=` or `?KEY=` MUST still be rejected pre-network (`INV-052`).
    for bad_ep in [
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?key=AIzaFake",
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse&KEY=AIzaFake",
    ] {
        let bad_placement = RemoteProbePlacement {
            endpoint: String::from(bad_ep),
            host: String::from("generativelanguage.googleapis.com"),
            port: 443,
            evidence_digest: Sha256Digest::from_bytes(b"ev-bad"),
            admission_digest: Sha256Digest::from_bytes(b"adm-bad"),
            valid_until_ms: DEADLINE,
        };
        assert!(
            FrozenProbeRequest::from_admitted_body(AdmittedProbe {
                placement: &bad_placement,
                dialect: RemoteProbeDialect::GoogleGeminiNative,
                host: &bad_placement.host,
                provider: "google",
                model: "gemini-2.5-pro",
                profile: make_profile()?,
                limits,
                body: br#"{"contents":[]}"#.to_vec(),
                secret_ref: Some(secret_ref.clone()),
            })
            .is_err(),
            "Gemini secret query MUST be rejected: {bad_ep}"
        );
    }

    // 3. OpenRouter `/api/v1/chat/completions` + `with_custom_auth_header` MUST freeze cleanly.
    let or_placement = RemoteProbePlacement {
        endpoint: String::from("https://openrouter.ai/api/v1/chat/completions"),
        host: String::from("openrouter.ai"),
        port: 443,
        evidence_digest: Sha256Digest::from_bytes(b"ev-or"),
        admission_digest: Sha256Digest::from_bytes(b"adm-or"),
        valid_until_ms: DEADLINE,
    };
    let frozen_or = FrozenProbeRequest::from_admitted_body(AdmittedProbe {
        placement: &or_placement,
        dialect: RemoteProbeDialect::OpenaiChatCompletions,
        host: &or_placement.host,
        provider: "openrouter",
        model: "openai/gpt-4o-mini",
        profile: make_profile()?,
        limits,
        body: br#"{"model":"openai/gpt-4o-mini","messages":[]}"#.to_vec(),
        secret_ref: Some(secret_ref),
    })?
    .with_custom_auth_header("x-api-key")?;
    assert_eq!(frozen_or.payload_digest().as_raw_bytes().len(), 32);
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Couvre Vertex Bearer + extra_headers + CA privée PEM valide et CA privée refusée"
)]
async fn t_cdx_unl_020_vertex_bearer_extra_headers_and_private_ca_pem() -> TestResult {
    let tls = TlsFixture::new()?;
    let wrong_tls = TlsFixture::new()?;
    let gemini_sse = "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"OK\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":4,\"candidatesTokenCount\":1,\"totalTokenCount\":5},\"modelVersion\":\"gemini-2.5-pro\"}\n\n";

    // 1. Forbidden extra headers MUST be rejected pre-network (`CDX-UNL-020`).
    for forbidden in ["authorization", "x-goog-api-key", "x-forwarded-for", "host"] {
        let probe = request(RemoteProbeDialect::GoogleGeminiNative, 443)?;
        let mut map = std::collections::BTreeMap::new();
        map.insert(forbidden.to_owned(), "injected".to_owned());
        assert!(
            probe.with_extra_headers(map).is_err(),
            "forbidden extra header {forbidden} must be rejected"
        );
    }

    // 2. Vertex AI (`with_bearer_auth(true)`) + private CA PEM (`with_tls_config`) + `extra_headers`
    //    executed with `ProbeTlsRoots::platform()` (NO test root pin override): proves private CA PEM
    //    is actually loaded by the remote generation probe transport!
    let source = TcpListener::bind("127.0.0.1:0").await?;
    let port = source.local_addr()?.port();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let worker = tokio::spawn(serve(source, tls.server.clone(), sse(gemini_sse), done_rx));
    let broker = Broker::new()?;
    let mut extras = std::collections::BTreeMap::new();
    extras.insert("x-title".to_owned(), "Unleash-CDX020".to_owned());
    extras.insert(
        "http-referer".to_owned(),
        "https://unleash.local".to_owned(),
    );
    let req = request(RemoteProbeDialect::GoogleGeminiNative, port)?
        .with_bearer_auth(true)
        .with_placement_class(unleash_protocol::PlacementClass::SelfHostedPrivate)
        .with_tls_config(unleash_protocol::ProviderTlsConfig {
            ca_cert_file: Some(tls.ca_pem_path.to_string_lossy().into_owned()),
            client_cert_file: None,
            client_key_file: None,
        })
        .with_extra_headers(extras.clone())?;
    let auth = authority(&broker, DataLocality::ApprovedRemote);
    let act_intent = intent(
        &broker,
        RemoteProbeDialect::GoogleGeminiNative,
        port,
        &auth,
        req.body_digest(),
    )?;
    let decision = match broker.engine.authorize_action(act_intent, &auth).await? {
        AuthorizationOutcome::Authorized(d) => d,
        AuthorizationOutcome::ApprovalRequired { .. } => return Err("unexpected approval".into()),
    };
    let obs_port = Arc::new(Port::default());
    let exec = execute_remote_probe(
        req,
        BrokerDispatch {
            broker: &broker.engine,
            action: ACTION,
            decision: &decision.decision_ref,
            fence: broker.fence,
            authority: &auth,
            clock: broker.clock.clone(),
            secrets: &broker.secrets,
        },
        obs_port.as_ref(),
        |_| Ok(()),
        &ProbeTlsRoots::platform(),
    )
    .await?;
    let _ = done_tx.send(());
    let capture = worker.await??;
    assert!(
        exec.receipt.is_ok(),
        "Vertex Bearer + private CA PEM + extra_headers probe must succeed: {:?}",
        exec.receipt
    );
    let raw_req = String::from_utf8_lossy(&capture.request).to_ascii_lowercase();
    assert!(
        raw_req.contains(&format!(
            "authorization: bearer {}",
            TOKEN.to_ascii_lowercase()
        )),
        "CDX-UNL-020: Vertex probe MUST send Authorization: Bearer, got:\n{raw_req}"
    );
    assert!(
        !raw_req.contains("x-goog-api-key:"),
        "CDX-UNL-020: Vertex Bearer probe must NOT send x-goog-api-key, got:\n{raw_req}"
    );
    assert!(
        raw_req.contains("x-title: unleash-cdx020")
            && raw_req.contains("http-referer: https://unleash.local"),
        "CDX-UNL-020: extra_headers must be propagated, got:\n{raw_req}"
    );

    // 3. Wrong private CA PEM MUST fail closed (TLS verification failure, never succeeds).
    let source2 = TcpListener::bind("127.0.0.1:0").await?;
    let port2 = source2.local_addr()?.port();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
    let worker2 = tokio::spawn(serve(source2, tls.server.clone(), sse(gemini_sse), stop_rx));
    let broker2 = Broker::new()?;
    let req2 = request(RemoteProbeDialect::GoogleGeminiNative, port2)?
        .with_bearer_auth(true)
        .with_placement_class(unleash_protocol::PlacementClass::SelfHostedPrivate)
        .with_tls_config(unleash_protocol::ProviderTlsConfig {
            ca_cert_file: Some(wrong_tls.ca_pem_path.to_string_lossy().into_owned()),
            client_cert_file: None,
            client_key_file: None,
        })
        .with_extra_headers(extras)?;
    let auth2 = authority(&broker2, DataLocality::ApprovedRemote);
    let act_intent2 = intent(
        &broker2,
        RemoteProbeDialect::GoogleGeminiNative,
        port2,
        &auth2,
        req2.body_digest(),
    )?;
    let decision2 = match broker2.engine.authorize_action(act_intent2, &auth2).await? {
        AuthorizationOutcome::Authorized(d) => d,
        AuthorizationOutcome::ApprovalRequired { .. } => return Err("unexpected approval".into()),
    };
    let obs_port2 = Arc::new(Port::default());
    let exec2 = execute_remote_probe(
        req2,
        BrokerDispatch {
            broker: &broker2.engine,
            action: ACTION,
            decision: &decision2.decision_ref,
            fence: broker2.fence,
            authority: &auth2,
            clock: broker2.clock.clone(),
            secrets: &broker2.secrets,
        },
        obs_port2.as_ref(),
        |_| Ok(()),
        &ProbeTlsRoots::platform(),
    )
    .await?;
    let _ = stop_tx.send(());
    let _ = worker2.await;
    assert!(
        exec2.receipt.is_err(),
        "CDX-UNL-020: untrusted private CA PEM MUST fail closed"
    );
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Tests both self-hosted auth=none success (no Authorization header) and ExternalCloud fail-closed rejection"
)]
async fn t_m88_03_probe_transport_none_auth_self_hosted_only() -> TestResult {
    let tls = TlsFixture::new()?;
    let source = TcpListener::bind("127.0.0.1:0").await?;
    let port = source.local_addr()?.port();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
    let nemotron_sse = concat!(
        "data: {\"id\":\"cmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"OK\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"id\":\"cmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB\",\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":1,\"total_tokens\":11},\"timings\":{\"predicted_n\":1}}\n\n",
        "data: [DONE]\n\n"
    );
    let worker = tokio::spawn(serve(
        source,
        tls.server.clone(),
        sse(nemotron_sse),
        stop_rx,
    ));
    let placement = RemoteProbePlacement {
        endpoint: route(RemoteProbeDialect::OpenaiChatCompletions, port),
        host: "localhost".to_owned(),
        port,
        evidence_digest: Sha256Digest::from_bytes(b"m88-ev"),
        admission_digest: Sha256Digest::from_bytes(b"m88-adm"),
        valid_until_ms: DEADLINE,
    };
    let probe_body = canonicalize_to_vec(
        &unleash_protocol::provider_probe::remote_probe_body_with_thinking(
            RemoteProbeDialect::OpenaiChatCompletions,
            "nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB",
            PROMPT,
            16,
            Some(false),
        ),
    )?;
    let req = FrozenProbeRequest::from_admitted_body(AdmittedProbe {
        placement: &placement,
        dialect: RemoteProbeDialect::OpenaiChatCompletions,
        host: "localhost",
        provider: "openai_compatible",
        model: "nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB",
        profile: ProfileRef::new("m88-prof", 1, Sha256Digest::from_bytes(b"m88-prof"))?,
        limits: ProbeLimits {
            connect_ms: 2_000,
            total_ms: 5_000,
        },
        body: probe_body.clone(),
        secret_ref: None,
    })?
    .with_placement_class(unleash_protocol::PlacementClass::SelfHostedPrivate)
    .with_tls_config(unleash_protocol::ProviderTlsConfig {
        ca_cert_file: Some(tls.ca_pem_path.to_string_lossy().into_owned()),
        client_cert_file: None,
        client_key_file: None,
    });
    let broker = Broker::new()?;
    let auth = compute_effective_authority(
        None,
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: "provider_probe_mandate".into(),
            allowed_effects: Some(BTreeSet::from([EffectsClass::ModelDispatch])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from(["model.provider_probe".into()])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(Vec::new()),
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
    );
    let act_intent = ActionIntent {
        action_id: ACTION,
        subject: ActionSubject::new_control_plane(ActorId::new("fixture")?, "receipt:m88".into())?,
        project_id: None,
        verb: "model.provider_probe".into(),
        resource_refs: vec![
            NormalizedResourceRef::ModelTarget {
                provider: "openai_compatible".into(),
                model_id: "nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB".into(),
                locality: DataLocality::ApprovedRemote,
            },
            NormalizedResourceRef::NetworkEndpoint {
                host: "localhost".into(),
                port: Some(port),
                is_private_or_loopback: true,
            },
        ],
        payload_digest: req.body_digest(),
        reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
        effects_class: EffectsClass::ModelDispatch,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: broker.fence,
        action_deadline: DEADLINE,
        isolation_requirements: IsolationRequirements::from_authority(&auth),
        secret_refs: Vec::new(),
        provenance: ActionProvenance::EngineInternal,
    };
    let decision = match broker
        .engine
        .authorize_action(act_intent.clone(), &auth)
        .await?
    {
        AuthorizationOutcome::Authorized(d) => d,
        AuthorizationOutcome::ApprovalRequired { .. } => return Err("unexpected approval".into()),
    };
    let obs_port = Arc::new(Port::default());
    let exec = execute_remote_probe(
        req,
        BrokerDispatch {
            broker: &broker.engine,
            action: ACTION,
            decision: &decision.decision_ref,
            fence: broker.fence,
            authority: &auth,
            clock: broker.clock.clone(),
            secrets: &broker.secrets,
        },
        obs_port.as_ref(),
        |_| Ok(()),
        &ProbeTlsRoots::platform(),
    )
    .await?;
    let _ = stop_tx.send(());
    let captured = worker.await??;
    assert!(captured.connected);
    let receipt = exec.receipt?;
    assert_eq!(receipt.state, unleash_domain::ActionState::ObservedSuccess);
    let raw_req = std::str::from_utf8(&captured.request)?;
    assert!(
        !raw_req.to_ascii_lowercase().contains("authorization:"),
        "auth=none probe MUST NOT send an Authorization header"
    );
    assert!(
        raw_req.contains("\"chat_template_kwargs\":{\"enable_thinking\":false}"),
        "probe body MUST carry chat_template_kwargs.enable_thinking=false: {raw_req}"
    );
    assert_eq!(
        obs_port
            .persisted
            .lock()
            .map_err(|_| "lock")?
            .first()
            .map(|o| o.terminal_kind),
        Some(ProbeTerminalKind::Complete)
    );

    // Negative cases: ExternalCloud/LocalLoopback auth=none, mismatched secret_refs, and empty
    // resolved secret MUST all fail closed with `remote_probe_binding_rejected` and zero observations.
    let assert_binding_rejected = |label: &str,
                                   exec: ProbeExecution,
                                   port: &Port,
                                   permit_called: &std::sync::atomic::AtomicBool,
                                   expect_permit: bool|
     -> TestResult {
        assert!(
            matches!(
                exec.receipt,
                Err(ActionBrokerError::ContractViolation { ref reason, .. })
                    if reason == "remote_probe_binding_rejected"
            ),
            "{label}: expected ContractViolation(remote_probe_binding_rejected), got {:?}",
            exec.receipt
        );
        assert_eq!(
            permit_called.load(std::sync::atomic::Ordering::SeqCst),
            expect_permit,
            "{label}: unexpected take_permit invocation state"
        );
        assert!(
            persisted(port).is_empty(),
            "{label}: rejected probe MUST NOT persist any observation"
        );
        Ok(())
    };

    for (label, placement_class) in [
        (
            "ExternalCloud",
            unleash_protocol::PlacementClass::ExternalCloud,
        ),
        (
            "LocalLoopback",
            unleash_protocol::PlacementClass::LocalLoopback,
        ),
    ] {
        let bad_req = FrozenProbeRequest::from_admitted_body(AdmittedProbe {
            placement: &placement,
            dialect: RemoteProbeDialect::OpenaiChatCompletions,
            host: "localhost",
            provider: "openai_compatible",
            model: "nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB",
            profile: ProfileRef::new("m88-prof", 1, Sha256Digest::from_bytes(b"m88-prof"))?,
            limits: ProbeLimits {
                connect_ms: 2_000,
                total_ms: 5_000,
            },
            body: probe_body.clone(),
            secret_ref: None,
        })?
        .with_placement_class(placement_class);
        let broker_neg = Broker::new()?;
        let dec_neg = match broker_neg
            .engine
            .authorize_action(act_intent.clone(), &auth)
            .await?
        {
            AuthorizationOutcome::Authorized(d) => d,
            AuthorizationOutcome::ApprovalRequired { .. } => {
                return Err("unexpected approval".into());
            }
        };
        let obs_neg = Arc::new(Port::default());
        let permit_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let permit_flag = Arc::clone(&permit_called);
        let exec_neg = execute_remote_probe(
            bad_req,
            BrokerDispatch {
                broker: &broker_neg.engine,
                action: ACTION,
                decision: &dec_neg.decision_ref,
                fence: broker_neg.fence,
                authority: &auth,
                clock: broker_neg.clock.clone(),
                secrets: &broker_neg.secrets,
            },
            obs_neg.as_ref(),
            move |_| {
                permit_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            },
            &ProbeTlsRoots::platform(),
        )
        .await?;
        assert_binding_rejected(label, exec_neg, obs_neg.as_ref(), &permit_called, false)?;
    }

    // Mismatch (req: None, intent: Some), (req: Some, intent: None), and empty resolved secret.
    let auth_with_secret = compute_effective_authority(
        None,
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: "provider_probe_mandate".into(),
            allowed_effects: Some(BTreeSet::from([EffectsClass::ModelDispatch])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from(["model.provider_probe".into()])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(Vec::new()),
            allowed_network_hosts: Some(BTreeSet::from(["localhost".into()])),
            allowed_secret_refs: Some(BTreeSet::from([broker.secret.as_opaque_str().to_owned()])),
            model_policy: ModelPolicy::AllowedBounded,
            data_locality: DataLocality::ApprovedRemote,
            isolation_mode: IsolationMode::Standard,
            require_action_isolation: false,
            max_scope_kind: ScopeKind::Global,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    );
    let mut intent_with_secret = act_intent.clone();
    intent_with_secret.secret_refs = vec![broker.secret.clone()];
    for (label, req_secret, intent_case, auth_case, empty_secret, expect_permit) in [
        (
            "req_none_intent_some",
            None,
            intent_with_secret.clone(),
            &auth_with_secret,
            false,
            false,
        ),
        (
            "req_some_intent_none",
            Some(broker.secret.clone()),
            act_intent,
            &auth,
            false,
            false,
        ),
        (
            "empty_resolved_secret",
            Some(broker.secret.clone()),
            intent_with_secret,
            &auth_with_secret,
            true,
            true,
        ),
    ] {
        let bad_req = FrozenProbeRequest::from_admitted_body(AdmittedProbe {
            placement: &placement,
            dialect: RemoteProbeDialect::OpenaiChatCompletions,
            host: "localhost",
            provider: "openai_compatible",
            model: "nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB",
            profile: ProfileRef::new("m88-prof", 1, Sha256Digest::from_bytes(b"m88-prof"))?,
            limits: ProbeLimits {
                connect_ms: 2_000,
                total_ms: 5_000,
            },
            body: probe_body.clone(),
            secret_ref: req_secret,
        })?
        .with_placement_class(unleash_protocol::PlacementClass::SelfHostedPrivate);
        let broker_neg = Broker::new()?;
        if empty_secret {
            broker_neg
                .secrets
                .store(&broker_neg.secret, SecretString::from(String::new()))?;
        }
        let dec_neg = match broker_neg
            .engine
            .authorize_action(intent_case, auth_case)
            .await?
        {
            AuthorizationOutcome::Authorized(d) => d,
            AuthorizationOutcome::ApprovalRequired { .. } => {
                return Err("unexpected approval".into());
            }
        };
        let obs_neg = Arc::new(Port::default());
        let permit_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let permit_flag = Arc::clone(&permit_called);
        let exec_neg = execute_remote_probe(
            bad_req,
            BrokerDispatch {
                broker: &broker_neg.engine,
                action: ACTION,
                decision: &dec_neg.decision_ref,
                fence: broker_neg.fence,
                authority: auth_case,
                clock: broker_neg.clock.clone(),
                secrets: &broker_neg.secrets,
            },
            obs_neg.as_ref(),
            move |_| {
                permit_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            },
            &ProbeTlsRoots::platform(),
        )
        .await?;
        assert_binding_rejected(
            label,
            exec_neg,
            obs_neg.as_ref(),
            &permit_called,
            expect_permit,
        )?;
    }
    Ok(())
}
