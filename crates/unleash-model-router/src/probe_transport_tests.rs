//! T-F012-015 / AC-F012-015 / REQ-MODEL-015 : transport d'une sonde de génération vers une
//! destination distante approuvée, derrière le courtier existant et son journal. Serveur TLS de
//! boucle locale ; aucune clé réelle, aucun réseau hors de la boucle, aucune redirection suivie.

use crate::probe_transport::{
    AdmittedProbe, FrozenProbeRequest, ProbeDispatchPermit, ProbeLimits, ProbeObservation,
    ProbeObservationPort, ProbeTlsRoots, ProbeTransportError, execute_remote_probe,
};
use crate::transport::{BrokerDispatch, ProfileRef};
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
    ActionBroker, ActionBrokerError, ActionIntent, ActionProvenance, ActionReceipt, ActionSubject,
    AuthorityLayer, AuthorizationOutcome, BoxFuture, BrokerConfig, BrokerJournalEntry,
    BrokerJournalError, BrokerJournalPort, EffectiveAuthority, EffectsClass, IsolationMode,
    IsolationRequirements, LocalAuthorityFallbackPolicy, NormalizedResourceRef, ScopeKind,
    SecretStore, compute_effective_authority,
};
use unleash_domain::{
    ActionId, ActorId, AuthorityGeneration, DaemonEpoch, DataLocality, Fence, LineageFence,
    ModelPolicy, ReconcileStrategy, Revision, SecretRef, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    canonicalize_to_vec,
    provider_probe::{
        ProbeUsage, REMOTE_PROBE_OUTCOME_UNKNOWN, REMOTE_PROBE_PERMIT_UNAVAILABLE,
        RemoteProbeDialect, RemoteProbePlacement, remote_probe_body,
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
    }
}

fn route(dialect: RemoteProbeDialect, port: u16) -> String {
    let path = match dialect {
        RemoteProbeDialect::OpenaiResponses => "responses",
        RemoteProbeDialect::AnthropicMessages => "messages",
    };
    format!("https://localhost:{port}/v1/{path}")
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
        secret_ref: SecretRef::new("probe-fixture-credential")?,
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
    receipt: Result<ActionReceipt, ActionBrokerError>,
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
            receipt: execution.receipt,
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
    let receipt = exchange.receipt?;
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
    let receipt = exchange.receipt?;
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
        exchange.receipt,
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
        exchange.receipt,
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
        exchange.receipt,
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
        exchange.receipt,
        Err(ActionBrokerError::ContractViolation { reason, .. })
            if reason == "remote_probe_binding_rejected"
    ));
    assert!(exchange.permit.is_none());
    Ok(())
}
