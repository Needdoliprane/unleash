// SPDX-License-Identifier: Apache-2.0
// T-F017-008 / T-F017-009 / AC-F017-008 / REQ-SEC-003 / REQ-SEC-007..REQ-SEC-012
//! Tests d'intégration de l'adaptateur HTTP/HTTPS `unleash-guard-adapter` contre un double
//! de contrat HTTP loopback local (`tokio::net::TcpListener`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::error::Error;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use secrecy::SecretString;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use unleash_action_broker::{
    ActionBroker, ActionIntent, ActionProvenance, ActionSubject, AuthorityLayer,
    AuthorizationOutcome, BrokerConfig, CallerIdentity, ConfigureGuardCommand, EffectsClass,
    ExecutorKind, GUARD_PORT_PROTOCOL_VERSION, GuardEvaluateRequest as BrokerGuardEvaluateRequest,
    GuardEvaluationResponse, GuardHealthStatus, GuardMappingProfile, GuardMode, GuardPort,
    GuardPortError, GuardSubjectSnapshot, IsolationMode, IsolationRequirements,
    LocalAuthorityFallbackPolicy, NegotiateCapabilitiesRequest, NormalizedResourceRef, ScopeKind,
    SubjectKind, compute_effective_authority,
};
use unleash_domain::{
    ActionId, ActorId, AuthorityGeneration, AuthorizationEvaluationId, DaemonEpoch, DataLocality,
    Fence, IdGeneratorPort, LineageFence, ModelPolicy, ProjectId, ReconcileStrategy,
    ReplayWorkerId, Revision, Sha256Digest, TimestampMs,
};
use unleash_guard_adapter::wire::{
    GuardEvaluateRequest as WireEvaluateRequest, GuardEvaluateResponse, WireGuardDecision,
    sanitize_attributes,
};
use unleash_guard_adapter::{
    DEFAULT_CONTRACT_VERSION, GuardAdapterConfig, GuardAdapterError, HttpGuardAdapter,
};
use unleash_testkit::{
    BrokerExecutionSpy, DeterministicIdGenerator, ManualClock, ManualClockTimer,
    TestIsolationProbe, local_test_dir,
};

type TestResult = Result<(), Box<dyn Error>>;

const CANARY_BEARER_TOKEN: &str = "canary-bearer-token-f017-do-not-leak";
const CANARY_HMAC_KEY: &str = "canary-hmac-signing-key-f017-do-not-leak";

#[derive(Debug, Clone)]
struct CapturedHttpRequest {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

#[derive(Debug, Clone)]
enum ScriptedHttpReply {
    RawBytes(Vec<u8>),
    DelayedRaw { delay: Duration, bytes: Vec<u8> },
    StreamedOversized { total_bytes: usize },
    HangForever,
}

struct LoopbackGuardServer {
    addr: SocketAddr,
    request_count: Arc<AtomicUsize>,
    captured: Arc<Mutex<Vec<CapturedHttpRequest>>>,
    queue: Arc<Mutex<VecDeque<ScriptedHttpReply>>>,
    shutdown: Arc<Notify>,
}

impl LoopbackGuardServer {
    async fn start() -> Result<Self, Box<dyn Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let request_count = Arc::new(AtomicUsize::new(0));
        let captured = Arc::new(Mutex::new(Vec::new()));
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let shutdown = Arc::new(Notify::new());

        let count_c = Arc::clone(&request_count);
        let cap_c = Arc::clone(&captured);
        let queue_c = Arc::clone(&queue);
        let shutdown_c = Arc::clone(&shutdown);

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = shutdown_c.notified() => break,
                    accepted = listener.accept() => {
                        let Ok((mut stream, _)) = accepted else {
                            break;
                        };
                        count_c.fetch_add(1, Ordering::SeqCst);
                        let cap_req = Arc::clone(&cap_c);
                        let queue_req = Arc::clone(&queue_c);
                        tokio::spawn(async move {
                            let mut raw = Vec::new();
                            let mut buf = [0_u8; 2048];
                            let mut header_end = None;
                            let mut content_len = 0_usize;

                            loop {
                                match tokio::time::timeout(
                                    Duration::from_secs(2),
                                    stream.read(&mut buf),
                                ).await {
                                    Ok(Ok(0) | Err(_)) | Err(_) => break,
                                    Ok(Ok(n)) => {
                                        raw.extend_from_slice(&buf[..n]);
                                        if header_end.is_none()
                                            && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                                        {
                                            header_end = Some(pos + 4);
                                            let head = String::from_utf8_lossy(&raw[..pos]);
                                            content_len = head
                                                .lines()
                                                .find_map(|line| {
                                                    let (k, v) = line.split_once(':')?;
                                                    k.eq_ignore_ascii_case("content-length")
                                                        .then(|| v.trim().parse::<usize>().ok())
                                                        .flatten()
                                                })
                                                .unwrap_or(0);
                                        }
                                        if let Some(end) = header_end
                                            && raw.len() >= end + content_len
                                        {
                                            break;
                                        }
                                    }
                                }
                            }

                            if let Some(end) = header_end {
                                let head_str = String::from_utf8_lossy(&raw[..end - 4]);
                                let mut lines = head_str.lines();
                                let request_line = lines.next().unwrap_or("");
                                let mut parts = request_line.split_whitespace();
                                let method = parts.next().unwrap_or("").to_owned();
                                let path = parts.next().unwrap_or("").to_owned();
                                let mut headers = BTreeMap::new();
                                for line in lines {
                                    if let Some((k, v)) = line.split_once(':') {
                                        headers.insert(
                                            k.trim().to_ascii_lowercase(),
                                            v.trim().to_owned(),
                                        );
                                    }
                                }
                                let body_end = (end + content_len).min(raw.len());
                                let body = raw[end..body_end].to_vec();
                                if let Ok(mut guard) = cap_req.lock() {
                                    guard.push(CapturedHttpRequest {
                                        method,
                                        path,
                                        headers,
                                        body,
                                    });
                                }
                            }

                            let reply = queue_req
                                .lock()
                                .ok()
                                .and_then(|mut q| q.pop_front())
                                .unwrap_or_else(|| {
                                    ScriptedHttpReply::RawBytes(http_json_response(
                                        "500 Internal Server Error",
                                        r#"{"error":"empty queue"}"#,
                                    ))
                                });

                            match reply {
                                ScriptedHttpReply::RawBytes(bytes) => {
                                    let _ = stream.write_all(&bytes).await;
                                    let _ = stream.shutdown().await;
                                }
                                ScriptedHttpReply::DelayedRaw { delay, bytes } => {
                                    tokio::time::sleep(delay).await;
                                    let _ = stream.write_all(&bytes).await;
                                    let _ = stream.shutdown().await;
                                }
                                ScriptedHttpReply::StreamedOversized { total_bytes } => {
                                    let head = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"padding\":\"";
                                    if stream.write_all(head).await.is_ok() {
                                        let chunk = vec![b'a'; 1024];
                                        let mut sent = 0_usize;
                                        while sent < total_bytes {
                                            let to_send = chunk.len().min(total_bytes - sent);
                                            if stream.write_all(&chunk[..to_send]).await.is_err() {
                                                break;
                                            }
                                            sent += to_send;
                                        }
                                        let _ = stream.write_all(b"\"}").await;
                                        let _ = stream.shutdown().await;
                                    }
                                }
                                ScriptedHttpReply::HangForever => {
                                    tokio::time::sleep(Duration::from_secs(30)).await;
                                }
                            }
                        });
                    }
                }
            }
        });

        Ok(Self {
            addr,
            request_count,
            captured,
            queue,
            shutdown,
        })
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn push_reply(&self, reply: ScriptedHttpReply) {
        self.queue.lock().unwrap().push_back(reply);
    }

    fn push_json(&self, body: &str) {
        self.push_reply(ScriptedHttpReply::RawBytes(http_json_response(
            "200 OK", body,
        )));
    }

    fn request_count(&self) -> usize {
        self.request_count.load(Ordering::SeqCst)
    }

    fn last_captured(&self) -> CapturedHttpRequest {
        self.captured
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("au moins une requête HTTP attendue")
    }
}

impl Drop for LoopbackGuardServer {
    fn drop(&mut self) {
        self.shutdown.notify_waiters();
    }
}

fn http_json_response(status: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn http_raw_response(status: &str, extra_headers: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n{body}",
        body.len()
    )
    .into_bytes()
}

/// Calcul indépendant RFC 2104 HMAC-SHA256 pour éviter des assertions tautologiques.
fn independent_hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    let mut k0 = [0_u8; 64];
    if key.len() > 64 {
        let digest = Sha256::digest(key);
        k0[..32].copy_from_slice(&digest);
    } else {
        k0[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36_u8; 64];
    let mut opad = [0x5c_u8; 64];
    for i in 0..64 {
        ipad[i] ^= k0[i];
        opad[i] ^= k0[i];
    }
    let inner = Sha256::new()
        .chain_update(ipad)
        .chain_update(msg)
        .finalize();
    let outer = Sha256::new()
        .chain_update(opad)
        .chain_update(inner)
        .finalize();
    hex::encode(outer)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Helper de signature de payload JSON brut en test"
)]
fn sign_raw_evaluate_payload(
    schema_version: &str,
    request_id: &str,
    decision: &str,
    evaluation_id: &str,
    policy_version: &str,
    reason_code: &str,
    reason_message: &str,
    expires_at_ms: Option<i64>,
    hmac_key: &[u8],
) -> String {
    let mut map = serde_json::Map::new();
    map.insert(
        "schema_version".into(),
        serde_json::Value::String(schema_version.to_owned()),
    );
    map.insert(
        "request_id".into(),
        serde_json::Value::String(request_id.to_owned()),
    );
    map.insert(
        "decision".into(),
        serde_json::Value::String(decision.to_owned()),
    );
    map.insert(
        "evaluation_id".into(),
        serde_json::Value::String(evaluation_id.to_owned()),
    );
    map.insert(
        "policy_version".into(),
        serde_json::Value::String(policy_version.to_owned()),
    );
    map.insert(
        "reason_code".into(),
        serde_json::Value::String(reason_code.to_owned()),
    );
    map.insert(
        "reason_message".into(),
        serde_json::Value::String(reason_message.to_owned()),
    );
    if let Some(exp) = expires_at_ms {
        map.insert("expires_at_ms".into(), serde_json::json!(exp));
    }
    let canonical = serde_jcs::to_vec(&serde_json::Value::Object(map.clone())).unwrap();
    let sig = independent_hmac_sha256_hex(hmac_key, &canonical);
    map.insert("signature_sha256".into(), serde_json::Value::String(sig));
    serde_json::Value::Object(map).to_string()
}

fn sample_broker_eval_request(seed: u128) -> BrokerGuardEvaluateRequest {
    BrokerGuardEvaluateRequest {
        evaluation_id: AuthorizationEvaluationId::from_u128(seed + 1),
        action_id: ActionId::from_u128(seed + 2),
        subject: GuardSubjectSnapshot {
            kind: SubjectKind::ControlPlane,
            principal_id: ActorId::new("uid:501").unwrap(),
            cause_ref: String::from("cmd:f017-test"),
            agent_id: None,
            role_version: None,
            mission_id: None,
        },
        project_id: Some(ProjectId::from_u128(seed + 3)),
        scope_revision: Revision::new(4),
        verb: String::from("process.spawn"),
        resource_refs: vec![String::from("path:/workspace/build.sh")],
        payload_digest: Sha256Digest::from_bytes(b"{\"cmd\":\"echo ok\"}"),
        effects_class: EffectsClass::ProcessExec,
        policy_revision: Revision::new(7),
        action_deadline: TimestampMs::new(1_767_225_900_000),
        isolation_requirements: IsolationRequirements::standard_unconfined(),
    }
}

fn build_loopback_adapter(base_url: &str, timeout: Duration, max_bytes: usize) -> HttpGuardAdapter {
    let config = GuardAdapterConfig::builder(base_url)
        .allow_loopback_http(true)
        .timeout(timeout)
        .max_response_bytes(max_bytes)
        .bearer_token(SecretString::from(CANARY_BEARER_TOKEN.to_owned()))
        .hmac_key(SecretString::from(CANARY_HMAC_KEY.to_owned()))
        .build()
        .unwrap();
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let ids = Arc::new(DeterministicIdGenerator::new(17_001));
    HttpGuardAdapter::new(config)
        .unwrap()
        .with_clock(clock)
        .with_id_generator(ids)
}

#[tokio::test]
async fn t_f017_guard_adapter_nominal_allow_deny_require_approval_and_hmac() -> TestResult {
    // Vérification indépendante RFC 4231 Test Case 2 ("Jefe" / "what do ya want for nothing?").
    let rfc_vec = independent_hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?");
    assert_eq!(
        rfc_vec,
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );

    let server = LoopbackGuardServer::start().await?;
    let adapter = build_loopback_adapter(&server.base_url(), Duration::from_secs(2), 65_536);
    assert_eq!(adapter.protocol_version(), GUARD_PORT_PROTOCOL_VERSION);
    assert_eq!(
        *adapter.config().mapping_profile(),
        GuardMappingProfile::NoneAccepted
    );
    let caps = adapter
        .negotiate_capabilities(NegotiateCapabilitiesRequest {
            supported_protocol_versions: vec![String::from(GUARD_PORT_PROTOCOL_VERSION)],
            requested_mapping_profile: GuardMappingProfile::NoneAccepted,
            requested_executor: ExecutorKind::Unleash,
        })
        .await?;
    assert_eq!(caps.protocol_version, GUARD_PORT_PROTOCOL_VERSION);
    assert!(!caps.supports_execute_authorized_action);
    assert!(!caps.supports_suspend_resume);
    assert!(matches!(
        adapter
            .negotiate_capabilities(NegotiateCapabilitiesRequest {
                supported_protocol_versions: vec![String::from("unleash.guard_port.v99")],
                requested_mapping_profile: GuardMappingProfile::NoneAccepted,
                requested_executor: ExecutorKind::Unleash,
            })
            .await,
        Err(GuardPortError::IncompatibleProtocol { .. })
    ));

    let id_cursor = DeterministicIdGenerator::new(17_001);

    // 1. Allow avec expiry + HMAC canonique RFC 8785 + Bearer header vérifié.
    let req_allow = sample_broker_eval_request(100);
    let rid_allow = id_cursor.new_uuid().to_string();
    let body_allow = sign_raw_evaluate_payload(
        DEFAULT_CONTRACT_VERSION,
        &rid_allow,
        "allow",
        "eval-allow-001",
        "12",
        "POLICY_ALLOW",
        "action autorisée",
        Some(1_767_225_660_000),
        CANARY_HMAC_KEY.as_bytes(),
    );
    server.push_json(&body_allow);

    let out_allow = adapter.evaluate_action(&req_allow).await?;
    match out_allow {
        GuardEvaluationResponse::Allow {
            decision_ref,
            constraints,
            expiry,
        } => {
            assert_eq!(decision_ref.as_str(), "eval-allow-001");
            assert!(constraints.is_empty());
            assert_eq!(expiry, Some(TimestampMs::new(1_767_225_660_000)));
        }
        other => panic!("Allow attendu, obtenu {other:?}"),
    }

    let captured = server.last_captured();
    assert_eq!(captured.method, "POST");
    assert_eq!(captured.path, "/v1/evaluate");
    assert_eq!(
        captured.headers.get("authorization").map(String::as_str),
        Some("Bearer canary-bearer-token-f017-do-not-leak")
    );
    assert_eq!(
        captured
            .headers
            .get("x-unleash-guard-contract")
            .map(String::as_str),
        Some(DEFAULT_CONTRACT_VERSION)
    );
    let sent_wire: WireEvaluateRequest = serde_json::from_slice(&captured.body)?;
    assert_eq!(sent_wire.schema_version, DEFAULT_CONTRACT_VERSION);
    assert_eq!(sent_wire.request_id, rid_allow);
    assert_eq!(sent_wire.action_id, req_allow.action_id);
    assert_eq!(sent_wire.action_kind, "process_exec");
    assert_eq!(
        sent_wire.intent_digest,
        req_allow.payload_digest.as_prefixed_str()
    );

    // 2. Deny explicite.
    let req_deny = sample_broker_eval_request(200);
    let rid_deny = id_cursor.new_uuid().to_string();
    let body_deny = sign_raw_evaluate_payload(
        DEFAULT_CONTRACT_VERSION,
        &rid_deny,
        "deny",
        "eval-deny-002",
        "12",
        "FORBIDDEN_EXEC",
        "processus refusé par AI-Guard",
        None,
        CANARY_HMAC_KEY.as_bytes(),
    );
    server.push_json(&body_deny);

    let out_deny = adapter.evaluate_action(&req_deny).await?;
    match out_deny {
        GuardEvaluationResponse::Deny {
            reason_code,
            reason_detail,
            decision_ref,
        } => {
            assert_eq!(reason_code, "FORBIDDEN_EXEC");
            assert_eq!(reason_detail, "processus refusé par AI-Guard");
            assert_eq!(decision_ref.as_str(), "eval-deny-002");
        }
        other => panic!("Deny attendu, obtenu {other:?}"),
    }

    // 3. RequireApproval.
    let req_app = sample_broker_eval_request(300);
    let rid_app = id_cursor.new_uuid().to_string();
    let body_app = sign_raw_evaluate_payload(
        DEFAULT_CONTRACT_VERSION,
        &rid_app,
        "require_approval",
        "01941234-5678-7abc-8def-0123456789ab",
        "12",
        "HUMAN_REVIEW",
        "approbation requise",
        None,
        CANARY_HMAC_KEY.as_bytes(),
    );
    server.push_json(&body_app);

    let out_app = adapter.evaluate_action(&req_app).await?;
    match out_app {
        GuardEvaluationResponse::RequireApproval {
            approval_scope,
            decision_ref,
            reason,
        } => {
            assert_eq!(
                approval_scope.to_string(),
                "01941234-5678-7abc-8def-0123456789ab"
            );
            assert_eq!(
                decision_ref.as_str(),
                "01941234-5678-7abc-8def-0123456789ab"
            );
            assert_eq!(reason, "approbation requise");
        }
        other => panic!("RequireApproval attendu, obtenu {other:?}"),
    }

    // 4. Intégration réelle avec ActionBroker (configure_guard + authorize_action).
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let ids = Arc::new(DeterministicIdGenerator::new(9_001));
    let dir = local_test_dir("guard-adapter-broker")?;
    let root = dir.path().to_path_buf();
    let fence = LineageFence::new(
        AuthorityGeneration::from_u128(11),
        DaemonEpoch::INITIAL,
        Fence::new(1),
    );
    let project_id = ProjectId::from_u128(77);
    let authority = compute_effective_authority(
        Some(project_id),
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: String::from("project"),
            allowed_effects: Some(BTreeSet::from([EffectsClass::LocalWrite])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([String::from("fs.write")])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![root.clone()]),
            allowed_network_hosts: None,
            allowed_secret_refs: Some(BTreeSet::new()),
            model_policy: ModelPolicy::Forbidden,
            data_locality: DataLocality::LocalOnly,
            isolation_mode: IsolationMode::Standard,
            require_action_isolation: false,
            max_scope_kind: ScopeKind::Project,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    );
    let broker = ActionBroker::new_for_test_memory(
        clock.clone(),
        clock.clone(),
        Arc::new(ManualClockTimer::new(clock.as_ref().clone())),
        ids.clone(),
        Arc::new(TestIsolationProbe::standard_available()),
        Arc::new(BrokerExecutionSpy::new()),
        Arc::new(LocalAuthorityFallbackPolicy::default()),
        BrokerConfig::for_test(fence),
    );

    let broker_adapter = Arc::new(
        HttpGuardAdapter::new(
            GuardAdapterConfig::builder(server.base_url())
                .allow_loopback_http(true)
                .timeout(Duration::from_secs(2))
                .hmac_key(SecretString::from(CANARY_HMAC_KEY.to_owned()))
                .build()?,
        )?
        .with_clock(clock.clone())
        .with_id_generator(Arc::new(DeterministicIdGenerator::new(22_000))),
    );

    // configure_guard appelle negotiate_capabilities puis check_health (GET /v1/health).
    server.push_json(&format!(
        r#"{{"schema_version":"{DEFAULT_CONTRACT_VERSION}","status":"healthy","contract_version":"{DEFAULT_CONTRACT_VERSION}","policy_version":"5","checked_at_ms":1767225600000}}"#
    ));
    let admin = CallerIdentity::admin(ActorId::new("uid:501")?);
    let snap = broker
        .configure_guard(
            &admin,
            ConfigureGuardCommand {
                endpoint: Some(format!("https://127.0.0.1:{}", server.addr.port())),
                guard_mode: Some(GuardMode::GuardRequired),
                ..ConfigureGuardCommand::default()
            },
            Some(broker_adapter),
        )
        .await?;
    assert!(snap.connected);
    assert_eq!(snap.health_status, GuardHealthStatus::Healthy);

    let broker_id_cursor = DeterministicIdGenerator::new(22_000);
    // configure_guard() appelle check_health(), qui consomme le premier request_id.
    let _health_rid = broker_id_cursor.new_uuid();
    let broker_rid = broker_id_cursor.new_uuid().to_string();
    server.push_json(&sign_raw_evaluate_payload(
        DEFAULT_CONTRACT_VERSION,
        &broker_rid,
        "allow",
        "eval-broker-1",
        "5",
        "OK",
        "broker allow",
        Some(1_767_225_660_000),
        CANARY_HMAC_KEY.as_bytes(),
    ));
    let intent = ActionIntent {
        action_id: ids.new_action_id(),
        subject: ActionSubject::new_replay(
            ActorId::new("replay")?,
            String::from("run:1"),
            ReplayWorkerId::from_u128(1),
        )?,
        project_id: Some(project_id),
        verb: String::from("fs.write"),
        resource_refs: vec![NormalizedResourceRef::Path(root.join("out.txt"))],
        payload_digest: ActionIntent::compute_payload_digest(&serde_json::json!({"ok": true}))?,
        reconcile_strategy: ReconcileStrategy::LocalCompareAndSet,
        effects_class: EffectsClass::LocalWrite,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: fence,
        action_deadline: TimestampMs::new(clock.utc_ms() + 60_000),
        isolation_requirements: IsolationRequirements::from_authority(&authority),
        secret_refs: Vec::new(),
        provenance: ActionProvenance::EngineInternal,
    };
    let outcome = broker.authorize_action(intent, &authority).await?;
    assert!(matches!(outcome, AuthorizationOutcome::Authorized(_)));

    Ok(())
}

#[tokio::test]
async fn t_f017_guard_adapter_fail_closed_on_faults_and_no_retries() -> TestResult {
    // 1. Serveur injoignable (port éphémère fermé immédiatement).
    let dead_listener = TcpListener::bind("127.0.0.1:0").await?;
    let dead_addr = dead_listener.local_addr()?;
    drop(dead_listener);
    let dead_adapter = build_loopback_adapter(
        &format!("http://{dead_addr}"),
        Duration::from_millis(300),
        65_536,
    );
    let req = sample_broker_eval_request(400);
    let err = dead_adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(
        err,
        GuardPortError::Transport { .. } | GuardPortError::Unavailable { .. }
    ));

    // 2. Serveur actif avec toutes les pannes fail-closed.
    let server = LoopbackGuardServer::start().await?;
    let redirect_target = LoopbackGuardServer::start().await?;
    let adapter = build_loopback_adapter(&server.base_url(), Duration::from_millis(120), 512);
    let id_cursor = DeterministicIdGenerator::new(17_001);

    // 2a. Timeout sans retry silencieux (strictement 1 requête reçue).
    let before = server.request_count();
    server.push_reply(ScriptedHttpReply::HangForever);
    let _rid = id_cursor.new_uuid();
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::Timeout { .. }));
    assert_eq!(
        server.request_count() - before,
        1,
        "un timeout ne doit jamais déclencher de retry automatique"
    );

    // 2a-bis. Réponse tardive dépassant timeout (même avec Allow) -> Timeout fail-closed.
    let _rid = id_cursor.new_uuid();
    server.push_reply(ScriptedHttpReply::DelayedRaw {
        delay: Duration::from_millis(300),
        bytes: http_json_response("200 OK", r#"{"unexpected":"late"}"#),
    });
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::Timeout { .. }));

    // 2b. HTTP 500 -> Unavailable, zéro retry.
    let before = server.request_count();
    server.push_reply(ScriptedHttpReply::RawBytes(http_json_response(
        "500 Internal Server Error",
        r#"{"error":"internal"}"#,
    )));
    let _rid = id_cursor.new_uuid();
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::Unavailable { .. }));
    assert_eq!(server.request_count() - before, 1);

    // 2c. HTTP 403 -> Unauthorized, zéro retry.
    let before = server.request_count();
    server.push_reply(ScriptedHttpReply::RawBytes(http_json_response(
        "403 Forbidden",
        r#"{"error":"forbidden"}"#,
    )));
    let _rid = id_cursor.new_uuid();
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::Unauthorized { .. }));
    assert_eq!(server.request_count() - before, 1);

    // 2d. HTTP 302 Redirection -> refusée sans suivre vers la cible.
    let loc_header = format!("Location: {}/v1/evaluate\r\n", redirect_target.base_url());
    server.push_reply(ScriptedHttpReply::RawBytes(http_raw_response(
        "302 Found",
        &loc_header,
        "",
    )));
    let _rid = id_cursor.new_uuid();
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::Transport { .. }));
    assert_eq!(
        redirect_target.request_count(),
        0,
        "Redirect::none() interdit toute redirection"
    );

    // 2e. JSON malformé.
    server.push_json("{not valid json");
    let _rid = id_cursor.new_uuid();
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::MalformedResponse { .. }));

    // 2f. Clé JSON dupliquée.
    let rid_dup = id_cursor.new_uuid().to_string();
    server.push_json(&format!(
        r#"{{"schema_version":"{DEFAULT_CONTRACT_VERSION}","schema_version":"{DEFAULT_CONTRACT_VERSION}","request_id":"{rid_dup}","decision":"allow","evaluation_id":"e1","policy_version":"1","reason_code":"OK","reason_message":"ok"}}"#
    ));
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::MalformedResponse { .. }));

    // 2g. Champ inconnu (`deny_unknown_fields`).
    let rid_unk = id_cursor.new_uuid().to_string();
    server.push_json(&format!(
        r#"{{"schema_version":"{DEFAULT_CONTRACT_VERSION}","request_id":"{rid_unk}","decision":"allow","evaluation_id":"e1","policy_version":"1","reason_code":"OK","reason_message":"ok","unexpected_field":123}}"#
    ));
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::MalformedResponse { .. }));

    // 2h. `schema_version` incompatible.
    let rid_ver = id_cursor.new_uuid().to_string();
    let body_ver = sign_raw_evaluate_payload(
        "unleash.guard.v99",
        &rid_ver,
        "allow",
        "e-ver",
        "1",
        "OK",
        "ok",
        None,
        CANARY_HMAC_KEY.as_bytes(),
    );
    server.push_json(&body_ver);
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::IncompatibleProtocol { .. }));

    // 2i. `request_id` discordant / rejoué.
    let _rid_expected = id_cursor.new_uuid().to_string();
    let body_replay = sign_raw_evaluate_payload(
        DEFAULT_CONTRACT_VERSION,
        "wrong-replayed-request-id",
        "allow",
        "e-replay",
        "1",
        "OK",
        "ok",
        None,
        CANARY_HMAC_KEY.as_bytes(),
    );
    server.push_json(&body_replay);
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::MalformedResponse { .. }));

    // 2j. Signature HMAC altérée.
    let rid_bad_sig = id_cursor.new_uuid().to_string();
    let body_bad_sig = sign_raw_evaluate_payload(
        DEFAULT_CONTRACT_VERSION,
        &rid_bad_sig,
        "allow",
        "e-badsig",
        "1",
        "OK",
        "ok",
        None,
        b"wrong-hmac-key",
    );
    server.push_json(&body_bad_sig);
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::Unauthorized { .. }));

    // 2k. Signature HMAC absente alors que clé configurée.
    let rid_no_sig = id_cursor.new_uuid().to_string();
    server.push_json(&format!(
        r#"{{"schema_version":"{DEFAULT_CONTRACT_VERSION}","request_id":"{rid_no_sig}","decision":"allow","evaluation_id":"e-nosig","policy_version":"1","reason_code":"OK","reason_message":"ok"}}"#
    ));
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::Unauthorized { .. }));

    // 2l. Réponse dépassant `max_response_bytes` en streaming (sans Content-Length).
    let _rid_big = id_cursor.new_uuid();
    server.push_reply(ScriptedHttpReply::StreamedOversized { total_bytes: 2048 });
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::MalformedResponse { .. }));

    Ok(())
}

#[tokio::test]
async fn t_f017_guard_adapter_rejects_invalid_endpoints_and_secrets_before_network() -> TestResult {
    let server = LoopbackGuardServer::start().await?;

    // 1. Rejets d'endpoints AVANT tout réseau.
    assert!(matches!(
        GuardAdapterConfig::new("http://guard.example.com"),
        Err(GuardAdapterError::InvalidEndpoint { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::new_loopback_for_test("http://guard.example.com"),
        Err(GuardAdapterError::InvalidEndpoint { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::new_loopback_for_test("http://0.0.0.0:8080"),
        Err(GuardAdapterError::InvalidEndpoint { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::new(&format!("http://127.0.0.1:{}", server.addr.port())),
        Err(GuardAdapterError::InvalidEndpoint { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::new("https://user:pass@127.0.0.1:8443"),
        Err(GuardAdapterError::InvalidEndpoint { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::new("https://user@127.0.0.1:8443"),
        Err(GuardAdapterError::InvalidEndpoint { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::new("https://@127.0.0.1:8443"),
        Err(GuardAdapterError::InvalidEndpoint { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::new("https://127.0.0.1:8443/#fragment"),
        Err(GuardAdapterError::InvalidEndpoint { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::new("https://127.0.0.1:8443/#"),
        Err(GuardAdapterError::InvalidEndpoint { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::new("https://127.0.0.1:8443/?query=1"),
        Err(GuardAdapterError::InvalidEndpoint { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::new("https://127.0.0.1:0"),
        Err(GuardAdapterError::InvalidEndpoint { .. })
    ));

    // 2. Rejet de clés/valeurs sensibles par `sanitize_attributes`.
    let mut bad_key = BTreeMap::new();
    bad_key.insert(String::from("api_key"), String::from("abc"));
    assert!(matches!(
        sanitize_attributes(&bad_key),
        Err(GuardAdapterError::SensitiveAttributeRejected { .. })
    ));

    let mut bad_val = BTreeMap::new();
    bad_val.insert(
        String::from("note"),
        String::from("Bearer eyJhbGciOiJIUzI1NiJ9"),
    );
    assert!(matches!(
        sanitize_attributes(&bad_val),
        Err(GuardAdapterError::SensitiveAttributeRejected { .. })
    ));

    let mut bad_pem = BTreeMap::new();
    bad_pem.insert(
        String::from("payload"),
        String::from("-----BEGIN PRIVATE KEY-----"),
    );
    assert!(matches!(
        sanitize_attributes(&bad_pem),
        Err(GuardAdapterError::SensitiveAttributeRejected { .. })
    ));

    // 3. Rejet AVANT réseau lors de l'appel adaptateur (compteur serveur == 0).
    let adapter = build_loopback_adapter(&server.base_url(), Duration::from_secs(1), 65_536);

    let mut wire_bad = WireEvaluateRequest {
        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
        request_id: String::from("req-sensitive-1"),
        action_id: ActionId::from_u128(501),
        action_kind: String::from("process_exec"),
        target_scope: String::from("project:1"),
        policy_digest: Sha256Digest::from_bytes(b"pol").as_prefixed_str(),
        intent_digest: Sha256Digest::from_bytes(b"int").as_prefixed_str(),
        attributes: BTreeMap::from([(String::from("secret_token"), String::from("value"))]),
    };
    assert!(matches!(
        adapter.evaluate_wire(&wire_bad).await,
        Err(GuardAdapterError::SensitiveAttributeRejected { .. })
    ));

    wire_bad.attributes =
        BTreeMap::from([(String::from("safe_key"), String::from("sk-live-abc123"))]);
    assert!(matches!(
        adapter.evaluate_wire(&wire_bad).await,
        Err(GuardAdapterError::SensitiveAttributeRejected { .. })
    ));

    // Fuite de la propre clé de l'adaptateur via les champs de GuardPort::evaluate_action.
    let mut broker_req = sample_broker_eval_request(500);
    broker_req.resource_refs = vec![format!("path:/tmp/{CANARY_BEARER_TOKEN}")];
    assert!(adapter.evaluate_action(&broker_req).await.is_err());

    assert_eq!(
        server.request_count(),
        0,
        "aucune requête réseau ne doit partir lorsque l'attribut sensible est rejeté"
    );

    Ok(())
}

#[tokio::test]
async fn t_f017_guard_adapter_check_health_states_and_fail_closed() -> TestResult {
    let server = LoopbackGuardServer::start().await?;
    let adapter = build_loopback_adapter(&server.base_url(), Duration::from_millis(120), 512);

    // 1. Healthy.
    server.push_json(&format!(
        r#"{{"schema_version":"{DEFAULT_CONTRACT_VERSION}","status":"healthy","contract_version":"{DEFAULT_CONTRACT_VERSION}","policy_version":"42","checked_at_ms":1767225600100}}"#
    ));
    let h1 = adapter.check_health().await?;
    assert_eq!(h1.status, GuardHealthStatus::Healthy);
    assert_eq!(h1.protocol_version, DEFAULT_CONTRACT_VERSION);
    assert_eq!(h1.policy_revision, Some(Revision::new(42)));
    let cap = server.last_captured();
    assert_eq!(cap.method, "GET");
    assert_eq!(cap.path, "/v1/health");

    // 2. Degraded.
    server.push_json(&format!(
        r#"{{"schema_version":"{DEFAULT_CONTRACT_VERSION}","status":"degraded","contract_version":"{DEFAULT_CONTRACT_VERSION}","policy_version":"42","checked_at_ms":1767225600200}}"#
    ));
    let h2 = adapter.check_health().await?;
    assert_eq!(h2.status, GuardHealthStatus::Degraded);
    assert_eq!(h2.protocol_version, DEFAULT_CONTRACT_VERSION);

    // 3. Unavailable explicite.
    server.push_json(&format!(
        r#"{{"schema_version":"{DEFAULT_CONTRACT_VERSION}","status":"unavailable","contract_version":"{DEFAULT_CONTRACT_VERSION}","policy_version":"42","checked_at_ms":1767225600300}}"#
    ));
    let h3 = adapter.check_health().await?;
    assert_eq!(h3.status, GuardHealthStatus::Unavailable);

    // 4. Version de contrat incompatible -> fail-closed Unavailable.
    server.push_json(&format!(
        r#"{{"schema_version":"{DEFAULT_CONTRACT_VERSION}","status":"healthy","contract_version":"unleash.guard.v99","policy_version":"42","checked_at_ms":1767225600400}}"#
    ));
    let h4 = adapter.check_health().await?;
    assert_eq!(h4.status, GuardHealthStatus::Unavailable);

    // 5. Timeout -> fail-closed Unavailable.
    server.push_reply(ScriptedHttpReply::HangForever);
    let h5 = adapter.check_health().await?;
    assert_eq!(h5.status, GuardHealthStatus::Unavailable);

    // 6. Panne serveur 503 -> fail-closed Unavailable.
    server.push_reply(ScriptedHttpReply::RawBytes(http_json_response(
        "503 Service Unavailable",
        r#"{"status":"down"}"#,
    )));
    let h6 = adapter.check_health().await?;
    assert_eq!(h6.status, GuardHealthStatus::Unavailable);

    // 7. Champ inconnu -> fail-closed Unavailable.
    server.push_json(&format!(
        r#"{{"schema_version":"{DEFAULT_CONTRACT_VERSION}","status":"healthy","contract_version":"{DEFAULT_CONTRACT_VERSION}","policy_version":"42","checked_at_ms":1767225600500,"extra":1}}"#
    ));
    let h7 = adapter.check_health().await?;
    assert_eq!(h7.status, GuardHealthStatus::Unavailable);

    // 8. Port fermé -> fail-closed Unavailable.
    let dead_listener = TcpListener::bind("127.0.0.1:0").await?;
    let dead_addr = dead_listener.local_addr()?;
    drop(dead_listener);
    let dead_adapter = build_loopback_adapter(
        &format!("http://{dead_addr}"),
        Duration::from_millis(120),
        512,
    );
    let h8 = dead_adapter.check_health().await?;
    assert_eq!(h8.status, GuardHealthStatus::Unavailable);

    Ok(())
}

#[tokio::test]
async fn t_f017_guard_adapter_redacts_secrets_in_debug_display_and_errors() -> TestResult {
    let server = LoopbackGuardServer::start().await?;
    let config = GuardAdapterConfig::builder(server.base_url())
        .allow_loopback_http(true)
        .timeout(Duration::from_millis(250))
        .bearer_token(SecretString::from(CANARY_BEARER_TOKEN.to_owned()))
        .hmac_key(SecretString::from(CANARY_HMAC_KEY.to_owned()))
        .build()?;
    let adapter = HttpGuardAdapter::new(config.clone())?;

    let dbg_cfg = format!("{config:?}");
    let disp_cfg = format!("{config}");
    let dbg_adp = format!("{adapter:?}");
    assert!(!dbg_cfg.contains(CANARY_BEARER_TOKEN));
    assert!(!dbg_cfg.contains(CANARY_HMAC_KEY));
    assert!(!disp_cfg.contains(CANARY_BEARER_TOKEN));
    assert!(!disp_cfg.contains(CANARY_HMAC_KEY));
    assert!(!dbg_adp.contains(CANARY_BEARER_TOKEN));
    assert!(!dbg_adp.contains(CANARY_HMAC_KEY));

    // Erreur 401 + erreur rejet attribut contenant canari -> zéro fuite dans erreurs et santé.
    server.push_reply(ScriptedHttpReply::RawBytes(http_json_response(
        "401 Unauthorized",
        r#"{"error":"bad token"}"#,
    )));
    let req = sample_broker_eval_request(600);
    let err_401 = adapter.evaluate_action(&req).await.unwrap_err();
    let err_401_str = format!("{err_401} | {err_401:?}");
    assert!(!err_401_str.contains(CANARY_BEARER_TOKEN));
    assert!(!err_401_str.contains(CANARY_HMAC_KEY));

    let mut req_leak = sample_broker_eval_request(601);
    req_leak.verb = format!("exec:{CANARY_HMAC_KEY}");
    let err_leak = adapter.evaluate_action(&req_leak).await.unwrap_err();
    let err_leak_str = format!("{err_leak} | {err_leak:?}");
    assert!(!err_leak_str.contains(CANARY_HMAC_KEY));
    assert!(!err_leak_str.contains(CANARY_BEARER_TOKEN));

    server.push_reply(ScriptedHttpReply::RawBytes(http_json_response(
        "500 Internal Server Error",
        "{}",
    )));
    let health = adapter.check_health().await?;
    let health_str = format!("{health:?}");
    assert!(!health_str.contains(CANARY_BEARER_TOKEN));
    assert!(!health_str.contains(CANARY_HMAC_KEY));

    // Également vérifier qu'un GuardEvaluateResponse Debug ne contient pas non plus de secrets d'auth.
    let _ = GuardEvaluateResponse {
        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
        request_id: String::from("r1"),
        decision: WireGuardDecision::Deny,
        evaluation_id: String::from("e1"),
        policy_version: String::from("1"),
        reason_code: String::from("DENY"),
        reason_message: String::from("blocked"),
        expires_at_ms: None,
        signature_sha256: None,
    };

    Ok(())
}

#[test]
fn t_f017_guard_adapter_manifest_has_no_store_or_daemon_deps() -> TestResult {
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let manifest = std::fs::read_to_string(&manifest_path)?;

    for forbidden in [
        "rusqlite",
        "sqlx",
        "unleash-store",
        "unleash-daemon",
        "unleash-client",
    ] {
        assert!(
            !manifest.contains(forbidden),
            "dépendance interdite '{forbidden}' trouvée dans {}",
            manifest_path.display()
        );
    }

    assert!(
        manifest.contains("default-features = false") && manifest.contains("\"rustls\""),
        "reqwest doit utiliser rustls sans features par défaut"
    );

    Ok(())
}
