// SPDX-License-Identifier: Apache-2.0
//! T-F012-015 et T-F012-016 : transport Ollama et délais de génération.
//!
//! L'échange HTTP est exercé sur un canal établi, substitué au socket loopback
//! vérifié (cette vérification native est couverte sur macOS par
//! `inventory_transport_tests`). Horloge contrôlée : aucun sommeil, aucun
//! serveur Ollama ni modèle réel, mémoire seulement.

use std::error::Error;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use unleash_action_broker::{
    ActionBrokerError, ActionState, AuthorizationDecision, BoxFuture, BrokerAuditEvent,
    EffectsClass, NormalizedResourceRef,
};
use unleash_domain::{ClockPort, DispatchId, ModelPolicy, Sha256Digest, TimestampMs};
use unleash_platform::{BootIdentity, IdentityBackend, OsProcessIdentity, StartIdentity};
use unleash_protocol::provider_probe::OllamaChatPlacement;
use unleash_testkit::{ManualClock, ManualClockTimer};

use crate::connect_transport::OwnedLoopbackPeer;
use crate::inventory_transport_tests::{Harness, authority_for, inventory_profile};
use crate::ollama::{OllamaDurationUnit, OllamaNativeDurations, OllamaOutcome};
use crate::ollama_transport::{
    FrozenOllamaChatRequest, OLLAMA_CHAT_VERB, OllamaChatError, OllamaChatExecution,
    OllamaChatLimits, OllamaChatObservation, OllamaChatObservationPort, execute_fixture,
    execute_managed_fixture,
};
use crate::transport::BrokerDispatch;

type TestError = Box<dyn Error>;
type TestResult = Result<(), TestError>;

const MODEL: &str = "synthetic-model";
const ENDPOINT: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 11434);
/// Délai de connexion de la fixture.
const CONNECT_MS: u64 = 1_000;
/// Délai de génération de la fixture.
const GENERATION_MS: u64 = 2_000;
/// Durée de vie de l'autorisation dans le harnais partagé (`action_deadline`).
const AUTHORITY_MS: u64 = 60_000;
const LIMITS: OllamaChatLimits = OllamaChatLimits {
    connect_ms: CONNECT_MS,
    total_ms: GENERATION_MS,
    output_tokens: 8,
};
const PROGRESS: &str = concat!(
    r#"{"model":"synthetic-model","created_at":"2026-11-20T00:00:00Z","message":{"role":"assistant","content":"Answer"},"done":false}"#,
    "\n",
);
const END: &str = concat!(
    r#"{"model":"synthetic-model","created_at":"2026-11-20T00:00:01Z","message":{"role":"assistant","content":"!"},"done":true,"done_reason":"stop","eval_count":2}"#,
    "\n",
);

/// Garde de progression de la fixture ; jamais atteinte par un test conforme.
const GUARD: Duration = Duration::from_secs(5);

/// Réponse du double de serveur : temps simulé écoulé pendant que la génération
/// est en cours, puis octets complets envoyés au transport.
struct Reply {
    elapsed_ms: u64,
    tokio_delay: Duration,
    wire: Vec<u8>,
}

impl Reply {
    fn after(elapsed_ms: u64, wire: Vec<u8>) -> Self {
        Self {
            elapsed_ms,
            tokio_delay: Duration::ZERO,
            wire,
        }
    }

    fn after_simulated_wait(elapsed_ms: u64, wire: Vec<u8>) -> Self {
        Self {
            elapsed_ms,
            tokio_delay: Duration::from_millis(elapsed_ms),
            wire,
        }
    }
}

fn ok(body: &str) -> Vec<u8> {
    let mut wire = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    wire.extend_from_slice(body.as_bytes());
    wire
}

/// Fraîcheur publiée par le writer pour un placement géré.
#[derive(Clone, Copy)]
struct Freshness(u64);

struct PlacementExpiryAtDispatch {
    clock: Arc<ManualClock>,
    committed_dispatches: Arc<AtomicUsize>,
    advanced: OnceLock<()>,
}

impl ClockPort for PlacementExpiryAtDispatch {
    fn now_ms(&self) -> TimestampMs {
        // The shared journal counts the marker before the broker calls the executor.
        if self.committed_dispatches.load(Ordering::SeqCst) != 0 {
            self.advanced
                .get_or_init(|| self.clock.advance_ms(CONNECT_MS));
        }
        self.clock.now_ms()
    }
}

fn managed_fixture_process() -> Result<OsProcessIdentity, TestError> {
    Ok(OsProcessIdentity {
        pid: 301,
        pgid: 301,
        owner_uid: 501,
        boot_identity: BootIdentity::new("fixture-boot")?,
        start_identity: StartIdentity::new("fixture-start")?,
        backend: IdentityBackend::LinuxProcfs,
    })
}

fn admitted_request(
    process: OsProcessIdentity,
    now: TimestampMs,
    freshness: Freshness,
    limits: OllamaChatLimits,
) -> Result<(FrozenOllamaChatRequest, Vec<u8>), TestError> {
    let placement = OllamaChatPlacement {
        endpoint: format!("http://{ENDPOINT}/api/chat"),
        boot_identity: process.boot_identity.as_str().to_owned(),
        process_id: process.pid,
        process_start_identity: process.start_identity.as_str().to_owned(),
        evidence_digest: Sha256Digest::from_bytes(b"placement fixture"),
        admission_digest: Sha256Digest::from_bytes(b"admission fixture"),
        valid_until_ms: TimestampMs::new(
            now.as_i64() + i64::try_from(freshness.0).map_err(|_| "fixture freshness overflow")?,
        ),
    };
    let body = unleash_protocol::canonicalize_to_vec(&serde_json::json!({
        "model":MODEL,"messages":[{"role":"user","content":"Fixture prompt"}],
        "stream":true,"options":{"num_predict":8},"tools":[]
    }))?;
    let request = FrozenOllamaChatRequest::from_admitted_body(
        &placement,
        inventory_profile()?,
        OwnedLoopbackPeer::new(ENDPOINT, process)?,
        MODEL,
        limits,
        body.clone(),
        Sha256Digest::from_bytes(&body),
    )?;
    Ok((request, body))
}

async fn read_request(stream: &mut DuplexStream) -> io::Result<Vec<u8>> {
    let mut head = Vec::new();
    loop {
        let byte = tokio::time::timeout(GUARD, stream.read_u8()).await??;
        head.push(byte);
        if head.ends_with(b"\r\n\r\n") {
            break;
        }
        if head.len() > 16_384 {
            return Err(io::Error::other("fixture request head exceeded bound"));
        }
    }
    let text = std::str::from_utf8(&head).map_err(|_| io::ErrorKind::InvalidData)?;
    let length = text
        .lines()
        .find_map(|line| {
            line.split_once(':')
                .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        })
        .ok_or_else(|| io::Error::other("fixture content-length missing"))?;
    if length > 1 << 20 {
        return Err(io::Error::other("fixture request body exceeded bound"));
    }
    let mut body = vec![0; length];
    tokio::time::timeout(GUARD, stream.read_exact(&mut body)).await??;
    head.extend_from_slice(&body);
    Ok(head)
}

/// Reçoit une requête, fait avancer le temps simulé de `elapsed_ms`, puis
/// répond. Une fermeture précoce du transport n'est pas une erreur de fixture.
async fn serve(
    mut stream: DuplexStream,
    reply: Reply,
    clock: Arc<ManualClock>,
) -> io::Result<Vec<u8>> {
    let request = read_request(&mut stream).await?;
    if !reply.tokio_delay.is_zero() {
        tokio::time::sleep(reply.tokio_delay).await;
    }
    clock.advance_ms(reply.elapsed_ms);
    let _written = stream.write_all(&reply.wire).await;
    let _closed = stream.shutdown().await;
    Ok(request)
}

/// Répond à une requête de probe, puis vérifie la fin du flux client.
async fn serve_once(mut stream: DuplexStream, reply: &[u8]) -> io::Result<Vec<u8>> {
    let request = read_request(&mut stream).await?;
    stream.write_all(reply).await?;
    stream.shutdown().await?;
    let mut extra = [0];
    let trailing = tokio::time::timeout(GUARD, stream.read(&mut extra)).await??;
    assert_eq!(
        trailing, 0,
        "only one request may cross the managed channel"
    );
    Ok(request)
}

struct Observed {
    adopted: bool,
    observations: Mutex<Vec<(OllamaChatObservation, serde_json::Value)>>,
}

impl Observed {
    fn new(adopted: bool) -> Arc<Self> {
        Arc::new(Self {
            adopted,
            observations: Mutex::new(Vec::new()),
        })
    }

    fn len(&self) -> Result<usize, TestError> {
        Ok(self
            .observations
            .lock()
            .map_err(|_| "observation lock")?
            .len())
    }
}

impl OllamaChatObservationPort for Observed {
    fn persist<'a>(
        &'a self,
        observation: &'a OllamaChatObservation,
        outcome: &'a OllamaOutcome,
    ) -> BoxFuture<'a, Result<(), OllamaChatError>> {
        Box::pin(async move {
            let normalized =
                serde_json::to_value(outcome).map_err(|_| OllamaChatError::DigestUnavailable)?;
            self.observations
                .lock()
                .map_err(|_| OllamaChatError::Unavailable)?
                .push((observation.clone(), normalized));
            if self.adopted {
                Ok(())
            } else {
                Err(OllamaChatError::Unavailable)
            }
        })
    }
}

struct Exchange {
    execution: OllamaChatExecution,
    state: ActionState,
    observed: Arc<Observed>,
    /// Requête exacte reçue par le double de serveur.
    request: Vec<u8>,
}

async fn exchange(
    freshness: Freshness,
    limits: OllamaChatLimits,
    reply: Reply,
    observed: Arc<Observed>,
) -> Result<Exchange, TestError> {
    exchange_with_connection_delay(freshness, limits, reply, observed, 0).await
}

async fn exchange_with_connection_delay(
    freshness: Freshness,
    limits: OllamaChatLimits,
    reply: Reply,
    observed: Arc<Observed>,
    connection_ms: u64,
) -> Result<Exchange, TestError> {
    let harness = Harness::with_authority(authority_for(
        EffectsClass::ModelDispatch,
        OLLAMA_CHAT_VERB,
        ModelPolicy::AllowedBounded,
    ));
    let process = unleash_platform::inspect_process_identity(std::process::id())?;
    let (request, _) = admitted_request(process, harness.clock.now_ms(), freshness, limits)?;
    let (action, decision) = harness
        .authorize_effect(
            OLLAMA_CHAT_VERB,
            EffectsClass::ModelDispatch,
            request.resources(),
            request.payload_digest(),
        )
        .await?;
    let (client, server) = tokio::io::duplex(1 << 20);
    let fixture = tokio::spawn(serve(server, reply, harness.clock.clone()));
    let dispatch = BrokerDispatch {
        broker: &harness.broker,
        action,
        decision: &decision.decision_ref,
        fence: harness.fence,
        authority: &harness.authority,
        clock: harness.clock.clone(),
        secrets: &harness.secrets,
    };
    let timer = Arc::new(ManualClockTimer::new(harness.clock.as_ref().clone()));
    let clock = harness.clock.clone();
    let channel = Box::pin(async move {
        if connection_ms > 0 {
            tokio::time::sleep(Duration::from_millis(connection_ms)).await;
            clock.advance_ms(connection_ms);
        }
        Ok(client)
    });
    let execution = execute_fixture(request, dispatch, observed.as_ref(), channel, timer).await?;
    let request = fixture.await??;
    let state = harness
        .broker
        .action_state(action)
        .ok_or("broker action missing")?;
    harness.assert_one_dispatch_no_secret();
    Ok(Exchange {
        execution,
        state,
        observed,
        request,
    })
}

// T-F012-015 / AC-F012-015 / REQ-MODEL-015
#[tokio::test]
async fn t_f012_015_managed_probe_transfers_the_admitted_body_once() -> TestResult {
    let verb = "model.provider_probe";
    let harness = Harness::with_authority(authority_for(
        EffectsClass::ModelDispatch,
        verb,
        ModelPolicy::AllowedBounded,
    ));
    let (request, body) = admitted_request(
        managed_fixture_process()?,
        harness.clock.now_ms(),
        Freshness(CONNECT_MS),
        LIMITS,
    )?;
    let body_digest = Sha256Digest::from_bytes(&body);
    let transport_digest = request.payload_digest();
    assert_ne!(body_digest, transport_digest);
    let (action, decision) = harness
        .authorize_effect(
            verb,
            EffectsClass::ModelDispatch,
            request.resources(),
            body_digest,
        )
        .await?;
    let dispatch = BrokerDispatch {
        broker: &harness.broker,
        action,
        decision: &decision.decision_ref,
        fence: harness.fence,
        authority: &harness.authority,
        clock: harness.clock.clone(),
        secrets: &harness.secrets,
    };
    let (client, server) = tokio::io::duplex(1 << 20);
    let response = format!("{PROGRESS}{END}");
    let reply = ok(&response);
    let observed = Observed::new(true);
    let channel = Box::pin(async move { Ok(client) });
    let timer = Arc::new(ManualClockTimer::new(harness.clock.as_ref().clone()));
    let (execution, wire_request) = tokio::join!(
        execute_managed_fixture(
            request,
            dispatch,
            observed.as_ref(),
            |committed| {
                assert_eq!(committed.action_id(), action);
                assert_eq!(committed.request_digest(), transport_digest);
                assert!(harness.broker.audit_events().iter().any(|event| {
                    matches!(event, BrokerAuditEvent::ActionDispatchCommitted {
                        action_id, dispatch_id, ..
                    } if *action_id == action && *dispatch_id == committed.dispatch_id())
                }));
                Ok(())
            },
            channel,
            timer,
        ),
        serve_once(server, &reply),
    );
    assert!(
        execution.is_ok(),
        "authorized managed probe should reach the transport: {:?}",
        execution.as_ref().err()
    );
    let execution = execution?;
    let receipt = execution.receipt?;
    assert_eq!(receipt.state, ActionState::ObservedSuccess);
    assert!(execution.result.is_some());
    harness.assert_one_dispatch_no_secret();

    let wire_request = wire_request?;
    let (_, wire_body) = std::str::from_utf8(&wire_request)?
        .split_once("\r\n\r\n")
        .ok_or("HTTP request body missing")?;
    assert_eq!(wire_body.as_bytes(), body.as_slice());
    let facts = observed
        .observations
        .lock()
        .map_err(|_| "observation lock")?;
    let [(native, _)] = facts.as_slice() else {
        return Err("expected one adopted native observation".into());
    };
    assert_eq!(native.action_id, action);
    assert_eq!(native.dispatch_id, receipt.dispatch_id);
    assert_eq!(native.request_digest, transport_digest);
    assert_eq!(
        native.response_digest,
        Sha256Digest::from_bytes(response.as_bytes())
    );
    assert_eq!(Some(native.outcome_digest), receipt.output_digest);
    Ok(())
}

// T-F012-007 / AC-F012-007 / REQ-MODEL-007
#[tokio::test]
async fn t_f012_007_expired_managed_placement_reaches_permit_refusal() -> TestResult {
    assert_managed_pre_exchange_refusal(ManagedPreExchange::DivergentEndpoint).await?;
    assert_managed_pre_exchange_refusal(ManagedPreExchange::ExpiredPlacement).await
}

#[derive(Clone, Copy)]
enum ManagedPreExchange {
    DivergentEndpoint,
    ExpiredPlacement,
}

impl ManagedPreExchange {
    fn broker_resources(
        self,
        request: &FrozenOllamaChatRequest,
    ) -> Result<Vec<NormalizedResourceRef>, TestError> {
        let mut resources = request.resources();
        if matches!(self, Self::DivergentEndpoint) {
            let [_, NormalizedResourceRef::NetworkEndpoint { port, .. }] = resources.as_mut_slice()
            else {
                return Err("expected the model and its endpoint".into());
            };
            *port = Some(11435);
        }
        Ok(resources)
    }
}

async fn assert_managed_pre_exchange_refusal(case: ManagedPreExchange) -> TestResult {
    let verb = "model.provider_probe";
    let harness = Harness::with_authority(authority_for(
        EffectsClass::ModelDispatch,
        verb,
        ModelPolicy::AllowedBounded,
    ));
    let initial = harness.clock.now_ms();
    let expiry = TimestampMs::new(initial.as_i64() + i64::try_from(CONNECT_MS)?);
    let (request, body) = admitted_request(
        managed_fixture_process()?,
        initial,
        Freshness(CONNECT_MS),
        LIMITS,
    )?;
    let transport_digest = request.payload_digest();
    let (action, decision) = harness
        .authorize_effect(
            verb,
            EffectsClass::ModelDispatch,
            case.broker_resources(&request)?,
            Sha256Digest::from_bytes(&body),
        )
        .await?;
    let clock: Arc<dyn ClockPort> = match case {
        ManagedPreExchange::DivergentEndpoint => harness.clock.clone(),
        ManagedPreExchange::ExpiredPlacement => Arc::new(PlacementExpiryAtDispatch {
            clock: Arc::clone(&harness.clock),
            committed_dispatches: Arc::clone(&harness.dispatches),
            advanced: OnceLock::new(),
        }),
    };
    let dispatch = BrokerDispatch {
        broker: &harness.broker,
        action,
        decision: &decision.decision_ref,
        fence: harness.fence,
        authority: &harness.authority,
        clock: Arc::clone(&clock),
        secrets: &harness.secrets,
    };
    let channel_opens = Arc::new(AtomicUsize::new(0));
    let opens = Arc::clone(&channel_opens);
    let channel = Box::pin(async move {
        opens.fetch_add(1, Ordering::SeqCst);
        Ok(tokio::io::duplex(64).0)
    });
    let observed = Observed::new(true);
    let claim = OnceLock::new();
    let timer = Arc::new(ManualClockTimer::new(harness.clock.as_ref().clone()));
    let execution = execute_managed_fixture(
        request,
        dispatch,
        observed.as_ref(),
        |committed| {
            assert_eq!(harness.dispatches.load(Ordering::SeqCst), 1);
            assert_eq!(committed.action_id(), action);
            assert_eq!(committed.request_digest(), transport_digest);
            assert_eq!(
                clock.now_ms(),
                expiry,
                "the claim must see the expired placement"
            );
            assert!(claim.set(committed.dispatch_id()).is_ok());
            Err(OllamaChatError::Unavailable)
        },
        channel,
        timer,
    )
    .await?;
    harness.assert_one_dispatch_no_secret();
    assert_eq!(channel_opens.load(Ordering::SeqCst), 0);
    assert_eq!(observed.len()?, 0);
    assert!(execution.result.is_none());
    let dispatch_id = failed_managed_dispatch(&harness, &decision)?;
    let (expected_claim, reason, now) = match case {
        ManagedPreExchange::DivergentEndpoint => (None, "ollama_chat_binding_rejected", initial),
        ManagedPreExchange::ExpiredPlacement => (
            Some(dispatch_id),
            "ollama_chat_managed_permit_unavailable",
            expiry,
        ),
    };
    assert_eq!(harness.clock.now_ms(), now);
    assert_eq!(
        claim.get().copied(),
        expected_claim,
        "permit claim before transport: {:?}",
        execution.receipt
    );
    assert!(matches!(
        execution.receipt,
        Err(ActionBrokerError::ContractViolation {
            reason: reported,
            terminal_immutable: false,
        }) if reported == reason
    ));
    Ok(())
}

fn failed_managed_dispatch(
    harness: &Harness,
    decision: &AuthorizationDecision,
) -> Result<DispatchId, TestError> {
    let events = harness.broker.audit_events();
    let dispatch = events
        .iter()
        .find_map(|event| match event {
            BrokerAuditEvent::ActionDispatchCommitted {
                action_id,
                dispatch_id,
                decision_ref,
            } if *action_id == decision.action_id && decision_ref == &decision.decision_ref => {
                Some(*dispatch_id)
            }
            _ => None,
        })
        .ok_or("managed dispatch audit missing")?;
    assert!(events.iter().any(|event| matches!(
        event,
        BrokerAuditEvent::ActionObserved {
            action_id,
            dispatch_id,
            state: ActionState::ObservedFailure,
        } if *action_id == decision.action_id && *dispatch_id == dispatch
    )));
    Ok(dispatch)
}

// T-F012-016 / AC-F012-016 / REQ-MODEL-016
#[tokio::test]
async fn t_f012_016_ollama_chat_generation_outlasting_the_connect_deadline_completes() -> TestResult
{
    // Le writer publie la fraîcheur d'un placement géré pour le seul délai de
    // connexion. La génération dépasse ce délai et reste dans le sien.
    let run = exchange(
        Freshness(CONNECT_MS),
        LIMITS,
        Reply::after(CONNECT_MS + 500, ok(&format!("{PROGRESS}{END}"))),
        Observed::new(true),
    )
    .await?;
    assert_eq!(run.state, ActionState::ObservedSuccess);
    let result = run.execution.result.ok_or("observed result unavailable")?;
    assert!(matches!(
        result.outcome,
        OllamaOutcome::Completed { text, .. } if text == "Answer!"
    ));
    assert_eq!(run.observed.len()?, 1);
    let request = std::str::from_utf8(&run.request)?;
    assert!(request.starts_with("POST /api/chat HTTP/1.1\r\n"));
    assert!(request.contains("\"content\":\"Fixture prompt\""));
    Ok(())
}

// T-F012-016 / AC-F012-016 / REQ-MODEL-016
#[tokio::test(start_paused = true)]
async fn t_f012_016_ollama_chat_slow_channel_preserves_generation_budget() -> TestResult {
    // 600 ms de connexion puis 1 600 ms de génération : la durée totale dépasse
    // 2 000 ms, mais chaque phase tient dans sa propre fenêtre et l'autorité reste valide.
    let run = exchange_with_connection_delay(
        Freshness(CONNECT_MS),
        LIMITS,
        Reply::after_simulated_wait(1_600, ok(&format!("{PROGRESS}{END}"))),
        Observed::new(true),
        600,
    )
    .await?;
    assert_eq!(run.state, ActionState::ObservedSuccess);
    let result = run
        .execution
        .result
        .ok_or("observed result unavailable after slow connection")?;
    assert!(matches!(
        result.outcome,
        OllamaOutcome::Completed { text, .. } if text == "Answer!"
    ));
    assert_eq!(run.observed.len()?, 1);
    let request = std::str::from_utf8(&run.request)?;
    assert!(request.starts_with("POST /api/chat HTTP/1.1\r\n"));
    assert!(request.contains("\"content\":\"Fixture prompt\""));
    Ok(())
}

// T-F012-016 / AC-F012-016 / REQ-MODEL-016
#[tokio::test]
async fn t_f012_016_ollama_chat_generation_past_its_deadline_stays_unknown() -> TestResult {
    // Le placement reste frais : seul le délai de génération est dépassé.
    let run = exchange(
        Freshness(2 * AUTHORITY_MS),
        LIMITS,
        Reply::after(GENERATION_MS + 1, ok(&format!("{PROGRESS}{END}"))),
        Observed::new(true),
    )
    .await?;
    assert_eq!(run.state, ActionState::OutcomeUnknown);
    assert!(run.execution.result.is_none());
    assert_eq!(run.observed.len()?, 0);
    Ok(())
}

// T-F012-016 / AC-F012-016 / REQ-MODEL-007
#[tokio::test]
async fn t_f012_016_ollama_chat_authority_expiring_during_generation_stays_unknown() -> TestResult {
    // Le placement et le délai de génération couvrent l'échange ; l'autorisation
    // du dispatch, elle, expire pendant la génération.
    let run = exchange(
        Freshness(2 * AUTHORITY_MS),
        OllamaChatLimits {
            total_ms: 2 * AUTHORITY_MS,
            ..LIMITS
        },
        Reply::after(AUTHORITY_MS + 1, ok(&format!("{PROGRESS}{END}"))),
        Observed::new(true),
    )
    .await?;
    assert_eq!(run.state, ActionState::OutcomeUnknown);
    assert!(run.execution.result.is_none());
    assert_eq!(run.observed.len()?, 0);
    Ok(())
}

// F012-R05 : l'observation transport et l'issue décodée conservent les 4 durées natives et
// laissent `None` quand aucune durée n'est présente sur le fil.
#[tokio::test]
async fn t_f012_r05_ollama_transport_preserves_durations_and_absence() -> TestResult {
    let end_with_durations = concat!(
        r#"{"model":"synthetic-model","created_at":"2026-11-20T00:00:01Z","message":{"role":"assistant","content":"!"},"done":true,"done_reason":"stop","eval_count":2,"total_duration":900000,"load_duration":100000,"prompt_eval_duration":200000,"eval_duration":600000}"#,
        "\n",
    );
    let with_durations = exchange(
        Freshness(CONNECT_MS),
        LIMITS,
        Reply::after(10, ok(&format!("{PROGRESS}{end_with_durations}"))),
        Observed::new(true),
    )
    .await?;
    assert_eq!(with_durations.state, ActionState::ObservedSuccess);
    let result = with_durations
        .execution
        .result
        .ok_or("observed result unavailable")?;
    let expected = Some(OllamaNativeDurations {
        unit: OllamaDurationUnit::Nanoseconds,
        total_duration: Some(900_000),
        load_duration: Some(100_000),
        prompt_eval_duration: Some(200_000),
        eval_duration: Some(600_000),
    });
    assert_eq!(result.observation.durations, expected);
    assert_eq!(result.outcome.durations(), expected);

    let without_durations = exchange(
        Freshness(CONNECT_MS),
        LIMITS,
        Reply::after(10, ok(&format!("{PROGRESS}{END}"))),
        Observed::new(true),
    )
    .await?;
    let result_none = without_durations
        .execution
        .result
        .ok_or("observed result unavailable")?;
    assert_eq!(result_none.observation.durations, None);
    assert_eq!(result_none.outcome.durations(), None);
    Ok(())
}

// Q09 / REQ-MODEL-015 : `localhost` en HTTP est admis uniquement avec un `OwnedLoopbackPeer`
// explicite ; `verify_local_ollama_show` rejette 3xx, `remote_host`, `remote_model` et excès.
#[test]
fn t_q09_frozen_connect_request_allows_localhost_only_with_owned_peer() -> TestResult {
    let profile = inventory_profile()?;
    let process = managed_fixture_process()?;
    let peer = OwnedLoopbackPeer::new(ENDPOINT, process)?;

    assert!(
        crate::connect_transport::FrozenConnectRequest::new_loopback(
            "http://localhost:11434/api/chat",
            inventory_profile()?,
            CONNECT_MS,
        )
        .is_err()
    );
    let owned = crate::connect_transport::FrozenConnectRequest::new_owned_loopback(
        "http://localhost:11434/api/chat",
        profile,
        CONNECT_MS,
        peer,
    )?;
    assert_eq!(
        owned.resource(),
        NormalizedResourceRef::NetworkEndpoint {
            host: "localhost".to_owned(),
            port: Some(11434),
            is_private_or_loopback: true,
        }
    );
    assert_ne!(owned.payload_digest()?, Sha256Digest::from_bytes(b"empty"));
    assert!(
        crate::connect_transport::FrozenConnectRequest::new_owned_loopback(
            "http://example.invalid:11434/api/chat",
            inventory_profile()?,
            CONNECT_MS,
            OwnedLoopbackPeer::new(ENDPOINT, managed_fixture_process()?)?,
        )
        .is_err()
    );
    Ok(())
}

async fn spawn_show_server_fixture(
    responses: Vec<Vec<u8>>,
) -> Result<(SocketAddr, Arc<AtomicUsize>, tokio::task::JoinHandle<()>), TestError> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let addr = listener.local_addr()?;
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_ref = Arc::clone(&hits);
    let handle = tokio::spawn(async move {
        for wire in responses {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req = [0_u8; 4096];
                let _ = sock.read(&mut req).await;
                hits_ref.fetch_add(1, Ordering::SeqCst);
                let _ = sock.write_all(&wire).await;
                let _ = sock.shutdown().await;
            }
        }
    });
    Ok((addr, hits, handle))
}

#[tokio::test]
async fn t_q09_verify_local_ollama_show_rejects_remote_offload_redirects_and_oversize() -> TestResult
{
    let http_json = |status: &str, body: &str| {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .into_bytes()
    };
    let clean =
        r#"{"modelfile":"FROM llama","details":{"family":"qwen3","parameter_size":"0.6B"}}"#;
    let redirect = b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/evil\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
    let remote_host = r#"{"remote_host":"https://ollama.com","modelfile":"FROM remote"}"#;
    let nested_remote_model =
        r#"{"modelfile":"FROM cloud","details":{"remote_model":"gpt-oss:120b-cloud"}}"#;
    let oversized_body = format!("{{\"pad\":\"{}\"}}", "a".repeat(1_100_000));
    let (addr, hits, srv) = spawn_show_server_fixture(vec![
        http_json("200 OK", clean),
        http_json("200 OK", clean),
        redirect,
        http_json("200 OK", remote_host),
        http_json("200 OK", nested_remote_model),
        http_json("404 Not Found", r#"{"error":"not found"}"#),
        http_json("200 OK", &oversized_body),
    ])
    .await?;

    let timeout = Duration::from_secs(2);
    let ip_ok = crate::ollama_transport::verify_local_ollama_show(
        &format!("http://{addr}/"),
        addr,
        "qwen3:0.6b",
        timeout,
    )
    .await?;
    assert_eq!(ip_ok.show_endpoint, format!("http://{addr}/api/show"));
    assert_eq!(
        ip_ok.response_digest,
        Sha256Digest::from_bytes(clean.as_bytes())
    );

    let localhost_ok = crate::ollama_transport::verify_local_ollama_show(
        &format!("http://localhost:{}/api/chat", addr.port()),
        addr,
        "qwen3:0.6b",
        timeout,
    )
    .await?;
    assert_eq!(
        localhost_ok.show_endpoint,
        format!("http://localhost:{}/api/show", addr.port())
    );

    for (expected_err, label) in [
        (
            crate::ollama_transport::OllamaShowError::RedirectRejected,
            "redirect",
        ),
        (
            crate::ollama_transport::OllamaShowError::RemoteOffloadDeclared,
            "remote_host",
        ),
        (
            crate::ollama_transport::OllamaShowError::RemoteOffloadDeclared,
            "remote_model",
        ),
        (
            crate::ollama_transport::OllamaShowError::RequestFailed,
            "404",
        ),
        (
            crate::ollama_transport::OllamaShowError::ResponseTooLarge,
            "oversize",
        ),
    ] {
        let res = crate::ollama_transport::verify_local_ollama_show(
            &format!("http://{addr}/"),
            addr,
            "qwen3:0.6b",
            timeout,
        )
        .await;
        assert_eq!(res, Err(expected_err), "case={label}");
    }

    assert_eq!(hits.load(Ordering::SeqCst), 7);
    let _ = srv.await;
    Ok(())
}

// F-RES-01 : HTTP 404/500 et erreur NDJSON explicite d'Ollama DOIVENT remonter en
// ConfirmedFailureNoEffect (`ActionState::ObservedFailure`) et JAMAIS en OutcomeUnknown (anti-deadlock).
#[tokio::test]
async fn t_f_res_01_ollama_http_404_500_and_failed_ndjson_confirm_no_effect() -> TestResult {
    let not_found = b"HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: 38\r\nConnection: close\r\n\r\n{\"error\":\"model 'missing' not found\"}".to_vec();
    let run_404 = exchange(
        Freshness(CONNECT_MS),
        LIMITS,
        Reply::after(1, not_found),
        Observed::new(true),
    )
    .await?;
    assert_eq!(
        run_404.state,
        ActionState::ObservedFailure,
        "HTTP 404 Ollama must fail cleanly as ConfirmedFailureNoEffect (ObservedFailure), never OutcomeUnknown"
    );
    assert!(run_404.execution.result.is_none());

    let oom_500 = b"HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: 26\r\nConnection: close\r\n\r\n{\"error\":\"out of memory\"}".to_vec();
    let run_500 = exchange(
        Freshness(CONNECT_MS),
        LIMITS,
        Reply::after(1, oom_500),
        Observed::new(true),
    )
    .await?;
    assert_eq!(
        run_500.state,
        ActionState::ObservedFailure,
        "HTTP 500 Ollama must fail cleanly as ConfirmedFailureNoEffect (ObservedFailure), never OutcomeUnknown"
    );

    let failed_ndjson = ok("{\"error\":\"model runner crashed\"}\n");
    let run_ndjson = exchange(
        Freshness(CONNECT_MS),
        LIMITS,
        Reply::after(1, failed_ndjson),
        Observed::new(true),
    )
    .await?;
    assert_eq!(
        run_ndjson.state,
        ActionState::ObservedFailure,
        "OllamaOutcome::Failed must map to ConfirmedFailureNoEffect (ObservedFailure), never OutcomeUnknown"
    );
    Ok(())
}
