//! T-F012-007/013/015: loopback sockets, synthetic resolver/CA, memory broker/publisher.
//! This bench does not qualify `SQLite` admission, mandate issuance or a provider.

use crate::connect_transport::{
    CONNECT_VERB, CertificateValidation, ConnectError, ConnectObservation, ConnectObservationPort,
    FixtureOptions, FrozenConnectRequest, NameResolver, execute_fixture,
};
use crate::transport::{BrokerDispatch, ProfileRef};
use crate::transport_tests::TlsFixture;
use secrecy::SecretString;
use std::{
    collections::BTreeSet,
    error::Error,
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_rustls::{TlsAcceptor, rustls::ServerConfig};
use unleash_action_broker::{
    ActionBroker, ActionBrokerError, ActionIntent, ActionProvenance, ActionSubject, AuthorityLayer,
    AuthorizationDecision, AuthorizationOutcome, BoxFuture, BrokerConfig, BrokerJournalEntry,
    BrokerJournalError, BrokerJournalPort, EffectiveAuthority, EffectsClass, IsolationMode,
    IsolationRequirements, LocalAuthorityFallbackPolicy, ScopeKind, SecretStore,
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

type TestResult = Result<(), Box<dyn Error>>;

struct ObservationPublisher {
    attempted: AtomicUsize,
    acknowledged: Arc<AtomicUsize>,
    records: Mutex<Vec<ConnectObservation>>,
    fail: bool,
    closed: Option<Arc<tokio::sync::Notify>>,
    closed_probe: Option<Arc<AtomicBool>>,
}

impl ObservationPublisher {
    fn new(
        fail: bool,
        closed: Option<Arc<tokio::sync::Notify>>,
        closed_probe: Option<Arc<AtomicBool>>,
    ) -> Self {
        Self {
            attempted: AtomicUsize::new(0),
            acknowledged: Arc::new(AtomicUsize::new(0)),
            records: Mutex::new(Vec::new()),
            fail,
            closed,
            closed_probe,
        }
    }
}

impl ConnectObservationPort for ObservationPublisher {
    fn persist<'a>(
        &'a self,
        observation: &'a ConnectObservation,
    ) -> BoxFuture<'a, Result<(), ConnectError>> {
        Box::pin(async move {
            self.attempted.fetch_add(1, Ordering::SeqCst);
            if self
                .closed_probe
                .as_ref()
                .is_some_and(|probe| !probe.load(Ordering::SeqCst))
            {
                return Err(ConnectError::ObservationUnavailable);
            }
            if let Some(closed) = &self.closed {
                tokio::time::timeout(Duration::from_secs(2), closed.notified())
                    .await
                    .map_err(|_| ConnectError::ObservationUnavailable)?;
            }
            self.records
                .lock()
                .map_err(|_| ConnectError::ObservationUnavailable)?
                .push(observation.clone());
            if self.fail {
                return Err(ConnectError::ObservationUnavailable);
            }
            self.acknowledged.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}

fn memory_observation() -> Arc<dyn ConnectObservationPort> {
    Arc::new(ObservationPublisher::new(false, None, None))
}

struct Resolver {
    addresses: Vec<SocketAddr>,
    calls: AtomicUsize,
    rebind: bool,
}
impl Resolver {
    fn pinned(port: u16) -> Arc<Self> {
        Arc::new(Self {
            addresses: vec![SocketAddr::from(([127, 0, 0, 1], port))],
            calls: AtomicUsize::new(0),
            rebind: true,
        })
    }
}
impl NameResolver for Resolver {
    fn resolve<'a>(
        &'a self,
        _host: &'a str,
        port: u16,
    ) -> BoxFuture<'a, Result<Vec<SocketAddr>, ConnectError>> {
        Box::pin(async move {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if self.rebind && call > 0 {
                Ok(vec![SocketAddr::from(([192, 0, 2, 1], port))])
            } else {
                Ok(self.addresses.clone())
            }
        })
    }
}

struct Journal {
    dispatches: Arc<AtomicUsize>,
    observations: Arc<AtomicUsize>,
    required_publication: Option<Arc<AtomicUsize>>,
}
impl BrokerJournalPort for Journal {
    fn append<'a>(
        &'a self,
        entry: &'a BrokerJournalEntry,
    ) -> BoxFuture<'a, Result<(), BrokerJournalError>> {
        Box::pin(async move {
            if let BrokerJournalEntry::Observation { receipt, .. } = entry
                && receipt.state == ActionState::ObservedSuccess
                && self
                    .required_publication
                    .as_ref()
                    .is_some_and(|count| count.load(Ordering::SeqCst) != 1)
            {
                return Err(BrokerJournalError);
            }
            if matches!(entry, BrokerJournalEntry::Dispatch { .. }) {
                self.dispatches.fetch_add(1, Ordering::SeqCst);
            }
            if matches!(entry, BrokerJournalEntry::Observation { .. }) {
                self.observations.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        })
    }
}

struct ConnectHarness {
    broker: ActionBroker,
    clock: Arc<ManualClock>,
    fence: LineageFence,
    secrets: SecretResolutionSpy<unleash_testkit::InMemoryTestSecretStore>,
    dispatches: Arc<AtomicUsize>,
}
impl ConnectHarness {
    fn new() -> Self {
        Self::with_required_publication(None)
    }

    fn with_required_publication(required_publication: Option<Arc<AtomicUsize>>) -> Self {
        let clock = Arc::new(ManualClock::new(1_767_225_600_000));
        let fence = LineageFence::new(
            AuthorityGeneration::from_u128(2),
            DaemonEpoch::INITIAL,
            Fence::new(1),
        );
        let dispatches = Arc::new(AtomicUsize::new(0));
        let broker = ActionBroker::new(
            clock.clone(),
            clock.clone(),
            Arc::new(ManualClockTimer::new(clock.as_ref().clone())),
            Arc::new(DeterministicIdGenerator::new(202)),
            Arc::new(TestIsolationProbe::standard_available()),
            Arc::new(BrokerExecutionSpy::new()),
            Arc::new(LocalAuthorityFallbackPolicy::default()),
            BrokerConfig::for_test(fence),
            Arc::new(Journal {
                dispatches: Arc::clone(&dispatches),
                observations: Arc::new(AtomicUsize::new(0)),
                required_publication,
            }),
        );
        Self {
            broker,
            clock,
            fence,
            secrets: SecretResolutionSpy::in_memory(),
            dispatches,
        }
    }
    fn dispatch<'a>(
        &'a self,
        action: &ActionIntent,
        decision: &'a AuthorizationDecision,
        authority: &'a EffectiveAuthority,
    ) -> BrokerDispatch<'a> {
        BrokerDispatch {
            broker: &self.broker,
            action: action.action_id,
            decision: &decision.decision_ref,
            fence: self.fence,
            authority,
            clock: self.clock.clone(),
            secrets: &self.secrets,
        }
    }
}

fn authority() -> EffectiveAuthority {
    compute_effective_authority(
        None,
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: "synthetic-connect-fixture".to_owned(),
            allowed_effects: Some(BTreeSet::from([EffectsClass::NetworkEgress])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([CONNECT_VERB.to_owned()])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![]),
            allowed_network_hosts: Some(BTreeSet::from([
                "localhost".to_owned(),
                "127.0.0.1".to_owned(),
            ])),
            allowed_secret_refs: Some(BTreeSet::new()),
            model_policy: ModelPolicy::Forbidden,
            data_locality: DataLocality::LocalOnly,
            isolation_mode: IsolationMode::Standard,
            require_action_isolation: false,
            max_scope_kind: ScopeKind::Global,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    )
}

fn request(
    scheme: &str,
    host: &str,
    port: u16,
    timeout: u64,
) -> Result<FrozenConnectRequest, Box<dyn Error>> {
    Ok(FrozenConnectRequest::new_loopback(
        &format!("{scheme}://{host}:{port}/unchanged/path"),
        ProfileRef::new(
            "synthetic-profile",
            1,
            Sha256Digest::from_bytes(b"profile fixture"),
        )?,
        timeout,
    )?)
}

fn intent(
    request: &FrozenConnectRequest,
    broker: &ConnectHarness,
    authority: &EffectiveAuthority,
) -> Result<ActionIntent, Box<dyn Error>> {
    Ok(ActionIntent {
        action_id: ActionId::from_u128(100),
        subject: ActionSubject::new_control_plane(
            ActorId::new("connect-fixture")?,
            "synthetic-fixture-cause".to_owned(),
        )?,
        project_id: None,
        verb: CONNECT_VERB.to_owned(),
        resource_refs: vec![request.resource()],
        payload_digest: request.payload_digest()?,
        reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
        effects_class: EffectsClass::NetworkEgress,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: broker.fence,
        action_deadline: TimestampMs::new(1_767_225_660_000),
        isolation_requirements: IsolationRequirements::from_authority(authority),
        secret_refs: vec![],
        provenance: ActionProvenance::EngineInternal,
    })
}

async fn authorize(
    broker: &ConnectHarness,
    action: ActionIntent,
    authority: &EffectiveAuthority,
) -> Result<AuthorizationDecision, Box<dyn Error>> {
    match broker.broker.authorize_action(action, authority).await? {
        AuthorizationOutcome::Authorized(decision) => Ok(decision),
        AuthorizationOutcome::ApprovalRequired { .. } => Err("unexpected fixture approval".into()),
    }
}

struct Capture {
    tls: bool,
    server_name: Option<String>,
    bytes: Vec<u8>,
    extra_connection: bool,
}

fn serve(
    listener: TcpListener,
    tls: Option<Arc<ServerConfig>>,
) -> JoinHandle<Result<Capture, Box<dyn Error + Send + Sync>>> {
    serve_with_closure(listener, tls, None)
}

fn serve_with_closure(
    listener: TcpListener,
    tls: Option<Arc<ServerConfig>>,
    closed: Option<Arc<tokio::sync::Notify>>,
) -> JoinHandle<Result<Capture, Box<dyn Error + Send + Sync>>> {
    tokio::spawn(async move {
        let (mut socket, _) =
            tokio::time::timeout(Duration::from_secs(2), listener.accept()).await??;
        let mut bytes = Vec::new();
        let (tls_ok, server_name) = if let Some(tls) = tls {
            match tokio::time::timeout(
                Duration::from_secs(2),
                TlsAcceptor::from(tls).accept(socket),
            )
            .await?
            {
                Ok(mut stream) => {
                    let name = stream.get_ref().1.server_name().map(str::to_owned);
                    let result = tokio::time::timeout(
                        Duration::from_secs(2),
                        stream.read_to_end(&mut bytes),
                    )
                    .await?;
                    if let Err(error) = result
                        && error.kind() != ErrorKind::UnexpectedEof
                    {
                        return Err(error.into());
                    }
                    (true, name)
                }
                Err(_) => (false, None),
            }
        } else {
            tokio::time::timeout(Duration::from_secs(2), socket.read_to_end(&mut bytes)).await??;
            (false, None)
        };
        if let Some(closed) = closed {
            closed.notify_one();
        }
        let extra_connection = tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_ok();
        Ok(Capture {
            tls: tls_ok,
            server_name,
            bytes,
            extra_connection,
        })
    })
}

#[tokio::test]
async fn t_f012_013_connect_rejects_secret_ref_before_broker_resolution() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let broker = ConnectHarness::new();
    let secret = SecretRef::new("synthetic-connect-credential-ref")?;
    broker.secrets.store(
        &secret,
        SecretString::from("synthetic-connect-not-a-live-secret".to_owned()),
    )?;
    let mut authority = authority();
    authority
        .allowed_secret_refs
        .insert(secret.as_opaque_str().to_owned());
    let request = request("http", "127.0.0.1", port, 1000)?;
    let mut action = intent(&request, &broker, &authority)?;
    action.secret_refs.push(secret);
    let decision = authorize(&broker, action.clone(), &authority).await?;
    let resolver = Resolver::pinned(port);
    let result = execute_fixture(
        request,
        broker.dispatch(&action, &decision, &authority),
        FixtureOptions {
            resolver: resolver.clone(),
            ca_der: None,
            observation_port: memory_observation(),
            closed_probe: None,
        },
    )
    .await;
    assert_eq!(
        (
            broker.secrets.resolution_attempts(),
            broker.secrets.successful_resolutions()
        ),
        (0, 0),
        "connect ne doit jamais entrer dans le coffre, même pour une ref autorisée et résoluble"
    );
    assert!(matches!(result, Err(ConnectError::InvalidRequest)));
    assert_eq!(broker.dispatches.load(Ordering::SeqCst), 0);
    assert_eq!(resolver.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        broker.broker.action_state(action.action_id),
        Some(ActionState::Authorized)
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn t_f012_013_connect_rejects_unknown_action_or_different_request_before_dispatch()
-> TestResult {
    for different_request in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let broker = ConnectHarness::new();
        let authority = authority();
        let original = request("http", "127.0.0.1", port, 1000)?;
        let mut action = intent(&original, &broker, &authority)?;
        let decision = authorize(&broker, action.clone(), &authority).await?;
        let frozen = if different_request {
            FrozenConnectRequest::new_loopback(
                &format!("http://127.0.0.1:{port}/different/path"),
                ProfileRef::new(
                    "synthetic-profile",
                    1,
                    Sha256Digest::from_bytes(b"profile fixture"),
                )?,
                1000,
            )?
        } else {
            action.action_id = ActionId::from_u128(999);
            original
        };
        let resolver = Resolver::pinned(port);
        let result = execute_fixture(
            frozen,
            broker.dispatch(&action, &decision, &authority),
            FixtureOptions {
                resolver: resolver.clone(),
                ca_der: None,
                observation_port: memory_observation(),
                closed_probe: None,
            },
        )
        .await;
        assert!(matches!(result, Err(ConnectError::InvalidRequest)));
        broker.secrets.assert_zero_secret_resolutions();
        assert_eq!(broker.dispatches.load(Ordering::SeqCst), 0);
        assert_eq!(resolver.calls.load(Ordering::SeqCst), 0);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test]
async fn t_f012_013_connect_tcp_pins_one_resolution_and_sends_no_http() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let peer = listener.local_addr()?;
    let worker = serve(listener, None);
    let resolver = Resolver::pinned(peer.port());
    let broker = ConnectHarness::new();
    let authority = authority();
    let request = request("http", "127.0.0.1", peer.port(), 1000)?;
    let action = intent(&request, &broker, &authority)?;
    let decision = authorize(&broker, action.clone(), &authority).await?;
    let execution = execute_fixture(
        request,
        broker.dispatch(&action, &decision, &authority),
        FixtureOptions {
            resolver: resolver.clone(),
            ca_der: None,
            observation_port: memory_observation(),
            closed_probe: None,
        },
    )
    .await?;
    assert_eq!(execution.receipt?.state, ActionState::ObservedSuccess);
    let observed = execution.observation?.ok_or("missing TCP observation")?;
    assert_eq!(observed.peer, peer);
    assert_eq!(observed.http_application_bytes_sent, 0);
    assert_eq!(
        observed.certificate_validation,
        CertificateValidation::NotTls
    );
    assert_eq!(resolver.calls.load(Ordering::SeqCst), 1);
    assert_eq!(broker.dispatches.load(Ordering::SeqCst), 1);
    broker.secrets.assert_zero_secret_resolutions();
    let capture = worker.await?.map_err(|error| error.to_string())?;
    assert!(capture.bytes.is_empty());
    assert!(!capture.extra_connection);
    Ok(())
}

#[tokio::test]
async fn t_f012_013_connect_tls_uses_profile_name_with_fixture_ca_and_no_http() -> TestResult {
    let tls = TlsFixture::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let peer = listener.local_addr()?;
    let worker = serve(listener, Some(tls.server.clone()));
    let resolver = Resolver::pinned(peer.port());
    let broker = ConnectHarness::new();
    let authority = authority();
    let request = request("https", "localhost", peer.port(), 1000)?;
    let action = intent(&request, &broker, &authority)?;
    let decision = authorize(&broker, action.clone(), &authority).await?;
    let execution = execute_fixture(
        request,
        broker.dispatch(&action, &decision, &authority),
        FixtureOptions {
            resolver: resolver.clone(),
            ca_der: Some(tls.ca_der.clone()),
            observation_port: memory_observation(),
            closed_probe: None,
        },
    )
    .await?;
    let receipt = execution.receipt?;
    assert_eq!(receipt.state, ActionState::ObservedSuccess);
    let observed = execution.observation?.ok_or("missing TLS observation")?;
    assert_eq!(
        observed.certificate_validation,
        CertificateValidation::FixtureRoot
    );
    assert!(!observed.revocation_checked);
    assert_eq!(observed.http_application_bytes_sent, 0);
    assert_eq!(
        receipt.output_digest,
        Some(unleash_protocol::canonical_sha256(&observed)?)
    );
    assert_eq!(resolver.calls.load(Ordering::SeqCst), 1);
    broker.secrets.assert_zero_secret_resolutions();
    let capture = worker.await?.map_err(|error| error.to_string())?;
    assert!(capture.tls);
    assert_eq!(capture.server_name.as_deref(), Some("localhost"));
    assert!(capture.bytes.is_empty());
    assert!(!capture.extra_connection);
    Ok(())
}

#[tokio::test]
async fn t_f012_015_connect_checks_every_address_before_first_socket() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let resolver = Arc::new(Resolver {
        addresses: vec![
            SocketAddr::from(([127, 0, 0, 1], port)),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), port),
        ],
        calls: AtomicUsize::new(0),
        rebind: false,
    });
    let broker = ConnectHarness::new();
    let authority = authority();
    let request = request("http", "127.0.0.1", port, 1000)?;
    let action = intent(&request, &broker, &authority)?;
    let decision = authorize(&broker, action.clone(), &authority).await?;
    let execution = execute_fixture(
        request,
        broker.dispatch(&action, &decision, &authority),
        FixtureOptions {
            resolver: resolver.clone(),
            ca_der: None,
            observation_port: memory_observation(),
            closed_probe: None,
        },
    )
    .await?;
    assert!(
        !execution
            .receipt
            .is_ok_and(|receipt| receipt.state == ActionState::ObservedSuccess)
    );
    assert!(execution.observation?.is_none());
    assert_eq!(resolver.calls.load(Ordering::SeqCst), 1);
    broker.secrets.assert_zero_secret_resolutions();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn t_f012_013_connect_rejects_unknown_fixture_ca_and_wrong_name_without_http() -> TestResult {
    let tls = TlsFixture::new()?;
    let other = TlsFixture::new()?;
    for wrong_name in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let worker = serve(listener, Some(tls.server.clone()));
        let resolver = Resolver::pinned(port);
        let broker = ConnectHarness::new();
        let authority = authority();
        let request = request(
            "https",
            if wrong_name { "127.0.0.1" } else { "localhost" },
            port,
            1000,
        )?;
        let action = intent(&request, &broker, &authority)?;
        let decision = authorize(&broker, action.clone(), &authority).await?;
        let ca = if wrong_name {
            tls.ca_der.clone()
        } else {
            other.ca_der.clone()
        };
        let execution = execute_fixture(
            request,
            broker.dispatch(&action, &decision, &authority),
            FixtureOptions {
                resolver,
                ca_der: Some(ca),
                observation_port: memory_observation(),
                closed_probe: None,
            },
        )
        .await?;
        assert!(
            !execution
                .receipt
                .is_ok_and(|receipt| receipt.state == ActionState::ObservedSuccess)
        );
        assert!(execution.observation?.is_none());
        broker.secrets.assert_zero_secret_resolutions();
        let capture = worker.await?.map_err(|error| error.to_string())?;
        assert!(!capture.tls);
        assert!(capture.bytes.is_empty());
        assert!(!capture.extra_connection);
    }
    Ok(())
}

#[tokio::test]
async fn t_f012_007_connect_tls_deadline_closes_without_http_or_retry() -> TestResult {
    let tls = TlsFixture::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let worker = tokio::spawn(async move {
        let (mut socket, _) =
            tokio::time::timeout(Duration::from_secs(2), listener.accept()).await??;
        let mut bytes = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), socket.read_to_end(&mut bytes)).await??;
        let extra = tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_ok();
        Ok::<_, Box<dyn Error + Send + Sync>>((bytes, extra))
    });
    let resolver = Resolver::pinned(port);
    let broker = ConnectHarness::new();
    let authority = authority();
    let request = request("https", "localhost", port, 100)?;
    let action = intent(&request, &broker, &authority)?;
    let decision = authorize(&broker, action.clone(), &authority).await?;
    let started = tokio::time::Instant::now();
    let execution = execute_fixture(
        request,
        broker.dispatch(&action, &decision, &authority),
        FixtureOptions {
            resolver,
            ca_der: Some(tls.ca_der.clone()),
            observation_port: memory_observation(),
            closed_probe: None,
        },
    )
    .await?;
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(
        !execution
            .receipt
            .is_ok_and(|receipt| receipt.state == ActionState::ObservedSuccess)
    );
    assert!(execution.observation?.is_none());
    let (bytes, extra) = worker.await?.map_err(|error| error.to_string())?;
    broker.secrets.assert_zero_secret_resolutions();
    assert!(
        only_handshake_records(&bytes),
        "only TLS handshake was attempted"
    );
    assert!(!extra);
    Ok(())
}

#[tokio::test]
async fn t_f012_013_connect_durable_observation_ack_precedes_success() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let peer = listener.local_addr()?;
    let closed = Arc::new(tokio::sync::Notify::new());
    let server = serve_with_closure(listener, None, Some(Arc::clone(&closed)));
    let closed_probe = Arc::new(AtomicBool::new(false));
    let publisher = Arc::new(ObservationPublisher::new(
        false,
        Some(closed),
        Some(Arc::clone(&closed_probe)),
    ));
    let broker =
        ConnectHarness::with_required_publication(Some(Arc::clone(&publisher.acknowledged)));
    let authority = authority();
    let request = request("http", "127.0.0.1", peer.port(), 1000)?;
    let request_digest = request.payload_digest()?;
    let action = intent(&request, &broker, &authority)?;
    let decision = authorize(&broker, action.clone(), &authority).await?;
    let execution = execute_fixture(
        request,
        broker.dispatch(&action, &decision, &authority),
        FixtureOptions {
            resolver: Resolver::pinned(peer.port()),
            ca_der: None,
            observation_port: publisher.clone(),
            closed_probe: Some(closed_probe),
        },
    )
    .await?;
    assert_eq!(
        publisher.attempted.load(Ordering::SeqCst),
        1,
        "le corps réel doit être publié avant le succès broker"
    );
    assert_eq!(publisher.acknowledged.load(Ordering::SeqCst), 1);
    let receipt = execution.receipt?;
    assert_eq!(receipt.state, ActionState::ObservedSuccess);
    let document = publisher
        .records
        .lock()
        .map_err(|_| "fixture publisher mutex")?
        .first()
        .cloned()
        .ok_or("missing published observation")?;
    assert_eq!(document.action_id, action.action_id);
    assert_eq!(document.dispatch_id, receipt.dispatch_id);
    assert_eq!(document.request_digest, request_digest);
    assert_eq!(document.peer, peer);
    assert_eq!(document.http_application_bytes_sent, 0);
    assert_eq!(
        receipt.output_digest,
        Some(unleash_protocol::canonical_sha256(&document)?)
    );
    let exposed = execution
        .observation?
        .ok_or("missing acknowledged observation")?;
    assert_eq!(
        unleash_protocol::canonical_sha256(&exposed)?,
        unleash_protocol::canonical_sha256(&document)?
    );
    assert_eq!(broker.dispatches.load(Ordering::SeqCst), 1);
    broker.secrets.assert_zero_secret_resolutions();
    let capture = server.await?.map_err(|error| error.to_string())?;
    assert!(capture.bytes.is_empty());
    assert!(!capture.extra_connection);
    Ok(())
}

#[tokio::test]
async fn t_f012_013_connect_durable_observation_failure_keeps_unknown() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let peer = listener.local_addr()?;
    let closed = Arc::new(tokio::sync::Notify::new());
    let server = serve_with_closure(listener, None, Some(Arc::clone(&closed)));
    let closed_probe = Arc::new(AtomicBool::new(false));
    let publisher = Arc::new(ObservationPublisher::new(
        true,
        Some(closed),
        Some(Arc::clone(&closed_probe)),
    ));
    let broker = ConnectHarness::new();
    let authority = authority();
    let request = request("http", "127.0.0.1", peer.port(), 1000)?;
    let action = intent(&request, &broker, &authority)?;
    let decision = authorize(&broker, action.clone(), &authority).await?;
    let execution = execute_fixture(
        request,
        broker.dispatch(&action, &decision, &authority),
        FixtureOptions {
            resolver: Resolver::pinned(peer.port()),
            ca_der: None,
            observation_port: publisher.clone(),
            closed_probe: Some(closed_probe),
        },
    )
    .await?;
    assert!(
        matches!(
            execution.receipt,
            Err(ActionBrokerError::OutcomeUnknown { .. })
        ),
        "une publication non acquittée après I/O ne fabrique aucun succès"
    );
    assert_eq!(publisher.attempted.load(Ordering::SeqCst), 1);
    assert_eq!(publisher.acknowledged.load(Ordering::SeqCst), 0);
    assert_eq!(
        publisher
            .records
            .lock()
            .map_err(|_| "fixture publisher mutex")?
            .len(),
        1
    );
    assert!(execution.observation?.is_none());
    assert_eq!(
        broker.broker.action_state(action.action_id),
        Some(ActionState::OutcomeUnknown)
    );
    assert_eq!(broker.dispatches.load(Ordering::SeqCst), 1);
    broker.secrets.assert_zero_secret_resolutions();
    let capture = server.await?.map_err(|error| error.to_string())?;
    assert!(capture.bytes.is_empty());
    assert!(!capture.extra_connection);
    Ok(())
}

fn only_handshake_records(mut bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    while !bytes.is_empty() {
        let Some([0x16, 0x03, _, high, low]) = bytes.get(..5) else {
            return false;
        };
        let length = usize::from(u16::from_be_bytes([*high, *low]));
        if length == 0 || bytes.get(5..5 + length).is_none() {
            return false;
        }
        let Some(remaining) = bytes.get(5 + length..) else {
            return false;
        };
        bytes = remaining;
    }
    true
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn t_f012_015_owned_connect_waits_for_accept_before_tls() -> TestResult {
    use crate::connect_transport::OwnedLoopbackPeer;
    use unleash_platform::inspect_process_identity;

    let tls = TlsFixture::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let peer = listener.local_addr()?;
    let process = inspect_process_identity(std::process::id())?;
    let broker = ConnectHarness::new();
    let authority = authority();
    let request = request("https", "localhost", peer.port(), 300)?
        .with_owned_peer(OwnedLoopbackPeer::new(peer, process)?)?;
    let action = intent(&request, &broker, &authority)?;
    let decision = authorize(&broker, action.clone(), &authority).await?;
    let observer = Arc::new(ObservationPublisher::new(false, None, None));

    // Delay accept until the transport's original deadline closes this attempt.
    // The kernel still completes TCP. The raw witness detects any ClientHello.
    let execution = execute_fixture(
        request,
        broker.dispatch(&action, &decision, &authority),
        FixtureOptions {
            resolver: Resolver::pinned(peer.port()),
            ca_der: Some(tls.ca_der.clone()),
            observation_port: observer.clone(),
            closed_probe: None,
        },
    )
    .await?;
    // Exact issue for a failure message: closed product enums only.
    let report = format!(
        "connect execution: receipt={:?} observation={:?}; broker dispatches={}; observer attempts={}",
        execution.receipt,
        execution.observation.as_ref().map(|_| ()),
        broker.dispatches.load(Ordering::SeqCst),
        observer.attempted.load(Ordering::SeqCst)
    );
    assert!(
        matches!(
            execution.receipt,
            Err(ActionBrokerError::OutcomeUnknown { .. })
        ),
        "{report}"
    );
    assert_eq!(broker.dispatches.load(Ordering::SeqCst), 1, "{report}");
    assert_eq!(observer.attempted.load(Ordering::SeqCst), 0, "{report}");
    assert!(execution.observation?.is_none(), "{report}");
    let (mut client, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept()).await??;
    let bytes = tokio::time::timeout(Duration::from_secs(2), client.read(&mut [0_u8; 1])).await??;
    assert_eq!(
        bytes, 0,
        "TLS record reached a socket before native accept could be observed"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
    Ok(())
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn t_f012_015_owned_connect_accepts_verified_tls_peer() -> TestResult {
    use crate::connect_transport::OwnedLoopbackPeer;
    use unleash_platform::inspect_process_identity;

    let tls = TlsFixture::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let peer = listener.local_addr()?;
    let worker = serve(listener, Some(tls.server.clone()));
    let process = inspect_process_identity(std::process::id())?;
    let broker = ConnectHarness::new();
    let authority = authority();
    let request = request("https", "localhost", peer.port(), 2000)?
        .with_owned_peer(OwnedLoopbackPeer::new(peer, process)?)?;
    let action = intent(&request, &broker, &authority)?;
    let decision = authorize(&broker, action.clone(), &authority).await?;
    let execution = execute_fixture(
        request,
        broker.dispatch(&action, &decision, &authority),
        FixtureOptions {
            resolver: Resolver::pinned(peer.port()),
            ca_der: Some(tls.ca_der.clone()),
            observation_port: memory_observation(),
            closed_probe: None,
        },
    )
    .await?;
    // Exact issue for a failure message: closed product enums only.
    let report = format!(
        "connect execution: receipt={:?} observation={:?}; broker dispatches={}",
        execution.receipt,
        execution.observation,
        broker.dispatches.load(Ordering::SeqCst)
    );
    assert!(
        execution
            .receipt
            .as_ref()
            .is_ok_and(|receipt| receipt.state == ActionState::ObservedSuccess),
        "{report}"
    );
    assert!(
        execution
            .observation
            .as_ref()
            .is_ok_and(Option::is_some),
        "{report}"
    );
    assert_eq!(broker.dispatches.load(Ordering::SeqCst), 1, "{report}");
    let captured = worker.await?.map_err(|error| error.to_string())?;
    assert!(captured.tls, "{report}");
    assert_eq!(
        captured.server_name.as_deref(),
        Some("localhost"),
        "{report}"
    );
    assert!(
        captured.bytes.is_empty() && !captured.extra_connection,
        "{report}"
    );
    Ok(())
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn t_f012_015_owned_connect_cannot_reuse_passive_authorization() -> TestResult {
    use crate::connect_transport::OwnedLoopbackPeer;
    use unleash_platform::inspect_process_identity;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let peer = listener.local_addr()?;
    let process = inspect_process_identity(std::process::id())?;
    let broker = ConnectHarness::new();
    let authority = authority();
    let passive = request("http", "127.0.0.1", peer.port(), 1000)?;
    let action = intent(&passive, &broker, &authority)?;
    let decision = authorize(&broker, action.clone(), &authority).await?;
    let guarded = passive.with_owned_peer(OwnedLoopbackPeer::new(peer, process)?)?;
    assert_ne!(guarded.payload_digest()?, action.payload_digest);
    let result = execute_fixture(
        guarded,
        broker.dispatch(&action, &decision, &authority),
        FixtureOptions {
            resolver: Resolver::pinned(peer.port()),
            ca_der: None,
            observation_port: memory_observation(),
            closed_probe: None,
        },
    )
    .await;
    assert!(matches!(result, Err(ConnectError::InvalidRequest)));
    assert_eq!(broker.dispatches.load(Ordering::SeqCst), 0);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
    Ok(())
}
