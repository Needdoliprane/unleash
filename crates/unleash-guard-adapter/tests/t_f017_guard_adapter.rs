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
    ActionBroker, ActionBrokerError, ActionIntent, ActionProvenance, ActionSubject,
    ApprovalDecision, AuthorityLayer, AuthorizationOutcome, BrokerConfig, CallerIdentity,
    ConfigureGuardCommand, EffectsClass, ExecutorKind, GUARD_PORT_PROTOCOL_VERSION,
    GuardApprovalResolution, GuardConstraint, GuardDecisionRef,
    GuardEvaluateRequest as BrokerGuardEvaluateRequest, GuardEvaluationResponse, GuardHealthStatus,
    GuardMappingProfile, GuardMode, GuardPort, GuardPortError, GuardSubjectActionRequest,
    GuardSubjectSnapshot, IsolationMode, IsolationRequirements, LocalAuthorityFallbackPolicy,
    NONE_ACCEPTED_PROFILE_ID, NegotiateCapabilitiesRequest, NormalizedResourceRef, RoleVersionRef,
    ScopeKind, SkillVersionRef, SubjectKind, TypedSubjectRef, compute_effective_authority,
};
use unleash_domain::{
    ActionId, ActionState, ActorId, AgentId, AttemptId, AuthorityGeneration,
    AuthorizationEvaluationId, DaemonEpoch, DataLocality, Fence, IdGeneratorPort, InvocationId,
    LineageFence, MissionId, ModelPolicy, ProjectId, ReconcileStrategy, ReplayWorkerId, Revision,
    Sha256Digest, TimestampMs,
};
use unleash_guard_adapter::wire::{
    GUARD_EVALUATE_RESPONSE_HMAC_DOMAIN, GUARD_HEALTH_RESPONSE_HMAC_DOMAIN,
    GuardEvaluateRequest as WireEvaluateRequest, GuardEvaluateResponse, GuardHealthResponse,
    WireAuditReferenceResponse, WireCapabilitiesResponse, WireGuardDecision, WireGuardErrorDetail,
    WireGuardErrorResponse, WireHealthStatus, WirePolicySummaryResponse, WireRevocationRequest,
    WireRevocationResponse, sanitize_attributes,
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
    decision: WireGuardDecision,
    evaluation_id: &str,
    policy_version: &str,
    reason_code: &str,
    reason_message: &str,
    expires_at_ms: Option<i64>,
    constraints: Vec<GuardConstraint>,
    hmac_key: &[u8],
) -> String {
    let mut resp = GuardEvaluateResponse {
        schema_version: schema_version.to_owned(),
        request_id: request_id.to_owned(),
        decision,
        evaluation_id: evaluation_id.to_owned(),
        policy_version: policy_version.to_owned(),
        reason_code: reason_code.to_owned(),
        reason_message: reason_message.to_owned(),
        expires_at_ms,
        constraints,
        signature_sha256: None,
    };
    resp.sign_hmac(hmac_key).unwrap();
    serde_json::to_string(&resp).unwrap()
}

fn sign_capabilities_payload(
    mapping_profiles: Vec<String>,
    supports_remote_approval: bool,
    supported_obligations: Vec<String>,
    hmac_key: &[u8],
) -> String {
    let mut resp = WireCapabilitiesResponse {
        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
        protocol_version: String::from(GUARD_PORT_PROTOCOL_VERSION),
        contract_versions: vec![
            String::from(DEFAULT_CONTRACT_VERSION),
            String::from("unleash.guard.v1.1"),
        ],
        mapping_profiles,
        default_mapping_profile: String::from(NONE_ACCEPTED_PROFILE_ID),
        supports_revocation: true,
        supports_suspend_resume: false,
        supports_execute_authorized_action: false,
        supports_remote_approval,
        supports_remote_policy_write: false,
        supports_policy_summary: true,
        supports_audit_reference: true,
        supported_obligations,
        supported_effect_classes: vec![
            String::from("local_write"),
            String::from("process_exec"),
            String::from("network_egress"),
        ],
        max_timeout_ms: 60_000,
        recommended_timeout_ms: 2_000,
        checked_at_ms: 1_767_225_600_000,
        signature_sha256: None,
    };
    resp.sign_hmac(hmac_key).unwrap();
    serde_json::to_string(&resp).unwrap()
}

fn closed_error_body(code: &str, message: &str, request_id: Option<&str>) -> String {
    let err = WireGuardErrorResponse {
        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
        error: WireGuardErrorDetail {
            code: code.to_owned(),
            message: message.to_owned(),
            retryable: false,
            retry_after_s: None,
            request_id: request_id.map(str::to_owned),
            audit_ref: None,
            existing_request_hash: None,
        },
    };
    serde_json::to_string(&err).unwrap()
}

fn sign_raw_health_payload(
    schema_version: &str,
    status: WireHealthStatus,
    contract_version: &str,
    policy_version: &str,
    checked_at_ms: i64,
    hmac_key: &[u8],
) -> String {
    let mut resp = GuardHealthResponse {
        schema_version: schema_version.to_owned(),
        status,
        contract_version: contract_version.to_owned(),
        policy_version: policy_version.to_owned(),
        checked_at_ms,
        signature_sha256: None,
    };
    resp.sign_hmac(hmac_key).unwrap();
    serde_json::to_string(&resp).unwrap()
}

fn sample_broker_eval_request(seed: u128) -> BrokerGuardEvaluateRequest {
    BrokerGuardEvaluateRequest {
        evaluation_id: AuthorizationEvaluationId::from_u128(seed + 1),
        previous_evaluation_id: None,
        action_id: ActionId::from_u128(seed + 2),
        subject: GuardSubjectSnapshot {
            kind: SubjectKind::ControlPlane,
            principal_id: ActorId::new("uid:501").unwrap(),
            cause_ref: String::from("cmd:f017-test"),
            invocation_id: None,
            attempt_id: None,
            replay_worker_id: None,
            agent_id: None,
            role_version: None,
            skill_version: None,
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
        approval_resolution: None,
        data_workspace_id: None,
        data_workspace_slug: None,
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
    server.push_json(&sign_capabilities_payload(
        vec![String::from(NONE_ACCEPTED_PROFILE_ID)],
        true,
        Vec::new(),
        CANARY_HMAC_KEY.as_bytes(),
    ));
    let caps = adapter
        .negotiate_capabilities(NegotiateCapabilitiesRequest {
            supported_protocol_versions: vec![String::from(GUARD_PORT_PROTOCOL_VERSION)],
            requested_mapping_profile: GuardMappingProfile::NoneAccepted,
            requested_executor: ExecutorKind::Unleash,
        })
        .await?;
    assert_eq!(caps.protocol_version, GUARD_PORT_PROTOCOL_VERSION);
    assert!(caps.supports_revocation);
    assert!(caps.supports_policy_summary);
    assert!(caps.supports_audit_reference);
    assert!(caps.supports_remote_approval);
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
    let _caps_rid = id_cursor.new_uuid();

    // 1. Allow avec expiry + HMAC canonique RFC 8785 (séparé par domaine) + Bearer header vérifié.
    let req_allow = sample_broker_eval_request(100);
    let rid_allow = id_cursor.new_uuid().to_string();
    let body_allow = sign_raw_evaluate_payload(
        DEFAULT_CONTRACT_VERSION,
        &rid_allow,
        WireGuardDecision::Allow,
        "eval-allow-001",
        "12",
        "POLICY_ALLOW",
        "action autorisée",
        Some(1_767_225_660_000),
        Vec::new(),
        CANARY_HMAC_KEY.as_bytes(),
    );
    // Vérification indépendante non tautologique de la séparation de domaine RFC 8785.
    let parsed_allow: GuardEvaluateResponse = serde_json::from_str(&body_allow)?;
    let mut independent_input = GUARD_EVALUATE_RESPONSE_HMAC_DOMAIN.to_vec();
    independent_input.extend_from_slice(&parsed_allow.canonical_signing_bytes()?);
    assert_eq!(
        parsed_allow.signature_sha256.as_deref(),
        Some(independent_hmac_sha256_hex(CANARY_HMAC_KEY.as_bytes(), &independent_input).as_str())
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

    // 1-bis. Allow assorti de constraints signé par HMAC (E3).
    let req_constrained = sample_broker_eval_request(150);
    let rid_constrained = id_cursor.new_uuid().to_string();
    let sample_constraint = GuardConstraint {
        constraint_id: String::from("c-egress-1"),
        kind: String::from("egress_loopback_only"),
        parameters: BTreeMap::from([(String::from("port"), String::from("443"))]),
        contradiction_group: None,
        continuous: false,
    };
    let body_constrained = sign_raw_evaluate_payload(
        DEFAULT_CONTRACT_VERSION,
        &rid_constrained,
        WireGuardDecision::Allow,
        "eval-allow-constrained",
        "12",
        "POLICY_ALLOW_CONSTRAINED",
        "autorisé sous contrainte",
        Some(1_767_225_660_000),
        vec![sample_constraint.clone()],
        CANARY_HMAC_KEY.as_bytes(),
    );
    server.push_json(&body_constrained);
    let out_constrained = adapter.evaluate_action(&req_constrained).await?;
    match out_constrained {
        GuardEvaluationResponse::Allow {
            decision_ref,
            constraints,
            ..
        } => {
            assert_eq!(decision_ref.as_str(), "eval-allow-constrained");
            assert_eq!(constraints, vec![sample_constraint]);
        }
        other => panic!("Allow contraint attendu, obtenu {other:?}"),
    }

    // 2. Deny explicite.
    let req_deny = sample_broker_eval_request(200);
    let rid_deny = id_cursor.new_uuid().to_string();
    let body_deny = sign_raw_evaluate_payload(
        DEFAULT_CONTRACT_VERSION,
        &rid_deny,
        WireGuardDecision::Deny,
        "eval-deny-002",
        "12",
        "FORBIDDEN_EXEC",
        "processus refusé par AI-Guard",
        None,
        Vec::new(),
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
        WireGuardDecision::RequireApproval,
        "01941234-5678-7abc-8def-0123456789ab",
        "12",
        "HUMAN_REVIEW",
        "approbation requise",
        None,
        Vec::new(),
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

    // configure_guard appelle negotiate_capabilities (GET /v1/capabilities) puis check_health (GET /v1/health).
    server.push_json(&sign_capabilities_payload(
        vec![String::from(NONE_ACCEPTED_PROFILE_ID)],
        true,
        Vec::new(),
        CANARY_HMAC_KEY.as_bytes(),
    ));
    server.push_json(&sign_raw_health_payload(
        DEFAULT_CONTRACT_VERSION,
        WireHealthStatus::Healthy,
        DEFAULT_CONTRACT_VERSION,
        "5",
        1_767_225_600_000,
        CANARY_HMAC_KEY.as_bytes(),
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
    // configure_guard() appelle negotiate_capabilities() puis check_health(), consommant 2 request_ids.
    let _caps_rid = broker_id_cursor.new_uuid();
    let _health_rid = broker_id_cursor.new_uuid();
    let broker_rid = broker_id_cursor.new_uuid().to_string();
    server.push_json(&sign_raw_evaluate_payload(
        DEFAULT_CONTRACT_VERSION,
        &broker_rid,
        WireGuardDecision::Allow,
        "eval-broker-1",
        "5",
        "OK",
        "broker allow",
        Some(1_767_225_660_000),
        Vec::new(),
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

    // 2h. `schema_version` incompatible (avec signature HMAC valide).
    let rid_ver = id_cursor.new_uuid().to_string();
    let body_ver = sign_raw_evaluate_payload(
        "unleash.guard.v99",
        &rid_ver,
        WireGuardDecision::Allow,
        "e-ver",
        "1",
        "OK",
        "ok",
        None,
        Vec::new(),
        CANARY_HMAC_KEY.as_bytes(),
    );
    server.push_json(&body_ver);
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::IncompatibleProtocol { .. }));

    // 2h-bis. E4 : réponse forgée `schema_version` incompatible ET sans HMAC valide -> Unauthorized AVANT IncompatibleProtocol.
    let rid_forged = id_cursor.new_uuid().to_string();
    server.push_json(&format!(
        r#"{{"schema_version":"unleash.guard.v99\n\u001b[31mforged","request_id":"{rid_forged}","decision":"allow","evaluation_id":"e-forged","policy_version":"1","reason_code":"OK","reason_message":"ok"}}"#
    ));
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::Unauthorized { .. }));

    // 2i. `request_id` discordant / rejoué.
    let _rid_expected = id_cursor.new_uuid().to_string();
    let body_replay = sign_raw_evaluate_payload(
        DEFAULT_CONTRACT_VERSION,
        "wrong-replayed-request-id",
        WireGuardDecision::Allow,
        "e-replay",
        "1",
        "OK",
        "ok",
        None,
        Vec::new(),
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
        WireGuardDecision::Allow,
        "e-badsig",
        "1",
        "OK",
        "ok",
        None,
        Vec::new(),
        b"wrong-hmac-key-of-sufficient-length",
    );
    server.push_json(&body_bad_sig);
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::Unauthorized { .. }));

    // 2j-bis. E4 : rejeu cross-domaine d'un tag HMAC calculé avec le domaine health -> refusé.
    let rid_cross = id_cursor.new_uuid().to_string();
    let mut cross_resp = GuardEvaluateResponse {
        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
        request_id: rid_cross.clone(),
        decision: WireGuardDecision::Allow,
        evaluation_id: String::from("e-cross"),
        policy_version: String::from("1"),
        reason_code: String::from("OK"),
        reason_message: String::from("ok"),
        expires_at_ms: None,
        constraints: Vec::new(),
        signature_sha256: None,
    };
    let canonical = cross_resp.canonical_signing_bytes()?;
    let mut cross_input = GUARD_HEALTH_RESPONSE_HMAC_DOMAIN.to_vec();
    cross_input.extend_from_slice(&canonical);
    cross_resp.signature_sha256 = Some(independent_hmac_sha256_hex(
        CANARY_HMAC_KEY.as_bytes(),
        &cross_input,
    ));
    server.push_json(&serde_json::to_string(&cross_resp)?);
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::Unauthorized { .. }));

    // 2k. Signature HMAC absente alors que clé configurée.
    let rid_no_sig = id_cursor.new_uuid().to_string();
    server.push_json(&format!(
        r#"{{"schema_version":"{DEFAULT_CONTRACT_VERSION}","request_id":"{rid_no_sig}","decision":"allow","evaluation_id":"e-nosig","policy_version":"1","reason_code":"OK","reason_message":"ok"}}"#
    ));
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::Unauthorized { .. }));

    // 2k-bis. E5 : Allow déjà expiré selon l'horloge de l'adaptateur -> refusé (jamais Allow).
    let rid_exp = id_cursor.new_uuid().to_string();
    let body_exp = sign_raw_evaluate_payload(
        DEFAULT_CONTRACT_VERSION,
        &rid_exp,
        WireGuardDecision::Allow,
        "e-expired",
        "1",
        "OK",
        "already expired",
        Some(1_767_225_600_000),
        Vec::new(),
        CANARY_HMAC_KEY.as_bytes(),
    );
    server.push_json(&body_exp);
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::MalformedResponse { .. }));

    // 2k-ter. E5 : caractère de contrôle dans reason_message -> refusé (MalformedResponse).
    let rid_ctrl = id_cursor.new_uuid().to_string();
    let body_ctrl = sign_raw_evaluate_payload(
        DEFAULT_CONTRACT_VERSION,
        &rid_ctrl,
        WireGuardDecision::Deny,
        "e-ctrl",
        "1",
        "DENY",
        "line1\n\x1b[31mforged",
        None,
        Vec::new(),
        CANARY_HMAC_KEY.as_bytes(),
    );
    server.push_json(&body_ctrl);
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::MalformedResponse { .. }));

    // 2k-quater. E6 : 200 OK sans en-tête Content-Type -> refusé (MalformedResponse).
    let rid_no_ct = id_cursor.new_uuid().to_string();
    let body_no_ct = sign_raw_evaluate_payload(
        DEFAULT_CONTRACT_VERSION,
        &rid_no_ct,
        WireGuardDecision::Allow,
        "e-no-ct",
        "1",
        "OK",
        "ok",
        None,
        Vec::new(),
        CANARY_HMAC_KEY.as_bytes(),
    );
    server.push_reply(ScriptedHttpReply::RawBytes(http_raw_response(
        "200 OK",
        "",
        &body_no_ct,
    )));
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(matches!(err, GuardPortError::MalformedResponse { .. }));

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

    // 2. Rejet de clés/valeurs sensibles par `sanitize_attributes` (incl. camelCase, JSON imbriqué, rédaction de clé).
    for key in [
        "api_key",
        "accessToken",
        "clientSecret",
        "userPassword",
        "jwtToken",
        "oauthSecret",
        "bearerAuth",
        "bearer_CANARY_KEY_SECRET",
    ] {
        let mut bad_key = BTreeMap::new();
        bad_key.insert(String::from(key), String::from("abc"));
        let err = sanitize_attributes(&bad_key).unwrap_err();
        assert!(matches!(
            err,
            GuardAdapterError::SensitiveAttributeRejected { .. }
        ));
        assert!(
            !err.to_string().contains("CANARY_KEY_SECRET"),
            "la clé sensible brute ne doit pas fuir dans l'erreur"
        );
    }

    for val in [
        "Bearer eyJhbGciOiJIUzI1NiJ9",
        "Bearer\teyJhbGciOiJIUzI1NiJ9",
        "Basic\tdXNlcjpwYXNz",
        "-----BEGIN PRIVATE KEY-----",
        "secret_key=abc",
        "private_key=abc",
        "api-key=abc",
        "Authorization: bearer-xyz",
        "X-Api-Key: secret-123",
        "password: hunter2",
        "épassword=hunter2",
        r#"payload={"api_key":"hunter2"}"#,
        "log: {'client_secret':'xyz'}",
        r#"{"nested":[{"client_secret":"do-not-send"}]}"#,
        r#"{"nested":[{"auth":"Bearer\tsecret-jwt"}]}"#,
    ] {
        let mut bad_val = BTreeMap::new();
        bad_val.insert(String::from("note"), String::from(val));
        assert!(
            matches!(
                sanitize_attributes(&bad_val),
                Err(GuardAdapterError::SensitiveAttributeRejected { .. })
            ),
            "valeur '{val}' devait être refusée"
        );
    }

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

    // Fuite de la propre clé de l'adaptateur via GuardPort::evaluate_action -> Deny SENSITIVE_GUARD_REQUEST sans réseau.
    let mut broker_req = sample_broker_eval_request(500);
    broker_req.resource_refs = vec![format!("path:/tmp/{CANARY_BEARER_TOKEN}")];
    let resp_leak = adapter.evaluate_action(&broker_req).await?;
    assert!(matches!(
        resp_leak,
        GuardEvaluationResponse::Deny {
            ref reason_code,
            ..
        } if reason_code == "SENSITIVE_GUARD_REQUEST"
    ));

    let mut broker_req_role = sample_broker_eval_request(502);
    broker_req_role.subject.role_version = Some(RoleVersionRef {
        role_id: CANARY_HMAC_KEY.to_owned(),
        version: 1,
    });
    let resp_role = adapter.evaluate_action(&broker_req_role).await?;
    assert!(matches!(
        resp_role,
        GuardEvaluationResponse::Deny {
            ref reason_code,
            ..
        } if reason_code == "SENSITIVE_GUARD_REQUEST"
    ));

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

    // 1. Healthy (signé HMAC).
    server.push_json(&sign_raw_health_payload(
        DEFAULT_CONTRACT_VERSION,
        WireHealthStatus::Healthy,
        DEFAULT_CONTRACT_VERSION,
        "42",
        1_767_225_600_100,
        CANARY_HMAC_KEY.as_bytes(),
    ));
    let h1 = adapter.check_health().await?;
    assert_eq!(h1.status, GuardHealthStatus::Healthy);
    assert_eq!(h1.protocol_version, DEFAULT_CONTRACT_VERSION);
    assert_eq!(h1.policy_revision, Some(Revision::new(42)));
    let cap = server.last_captured();
    assert_eq!(cap.method, "GET");
    assert_eq!(cap.path, "/v1/health");

    // 2. Degraded (signé HMAC).
    server.push_json(&sign_raw_health_payload(
        DEFAULT_CONTRACT_VERSION,
        WireHealthStatus::Degraded,
        DEFAULT_CONTRACT_VERSION,
        "42",
        1_767_225_600_200,
        CANARY_HMAC_KEY.as_bytes(),
    ));
    let h2 = adapter.check_health().await?;
    assert_eq!(h2.status, GuardHealthStatus::Degraded);
    assert_eq!(h2.protocol_version, DEFAULT_CONTRACT_VERSION);

    // 3. Unavailable explicite (signé HMAC).
    server.push_json(&sign_raw_health_payload(
        DEFAULT_CONTRACT_VERSION,
        WireHealthStatus::Unavailable,
        DEFAULT_CONTRACT_VERSION,
        "42",
        1_767_225_600_300,
        CANARY_HMAC_KEY.as_bytes(),
    ));
    let h3 = adapter.check_health().await?;
    assert_eq!(h3.status, GuardHealthStatus::Unavailable);

    // 3-bis. E5 : réponse santé non signée ou signature HMAC altérée alors qu'une clé est active -> Unavailable.
    server.push_json(&format!(
        r#"{{"schema_version":"{DEFAULT_CONTRACT_VERSION}","status":"healthy","contract_version":"{DEFAULT_CONTRACT_VERSION}","policy_version":"42","checked_at_ms":1767225600350}}"#
    ));
    let h_nosig = adapter.check_health().await?;
    assert_eq!(h_nosig.status, GuardHealthStatus::Unavailable);

    server.push_json(&sign_raw_health_payload(
        DEFAULT_CONTRACT_VERSION,
        WireHealthStatus::Healthy,
        DEFAULT_CONTRACT_VERSION,
        "42",
        1_767_225_600_360,
        b"wrong-health-hmac-key-min-16-bytes",
    ));
    let h_badsig = adapter.check_health().await?;
    assert_eq!(h_badsig.status, GuardHealthStatus::Unavailable);

    // 3-ter. E6 : réponse santé 200 OK sans Content-Type -> fail-closed Unavailable.
    let health_body = sign_raw_health_payload(
        DEFAULT_CONTRACT_VERSION,
        WireHealthStatus::Healthy,
        DEFAULT_CONTRACT_VERSION,
        "42",
        1_767_225_600_375,
        CANARY_HMAC_KEY.as_bytes(),
    );
    server.push_reply(ScriptedHttpReply::RawBytes(http_raw_response(
        "200 OK",
        "",
        &health_body,
    )));
    let h_no_ct = adapter.check_health().await?;
    assert_eq!(h_no_ct.status, GuardHealthStatus::Unavailable);

    // 4. Version de contrat incompatible -> fail-closed Unavailable.
    server.push_json(&sign_raw_health_payload(
        DEFAULT_CONTRACT_VERSION,
        WireHealthStatus::Healthy,
        "unleash.guard.v99",
        "42",
        1_767_225_600_400,
        CANARY_HMAC_KEY.as_bytes(),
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
    let resp_leak = adapter.evaluate_action(&req_leak).await?;
    let resp_leak_str = format!("{resp_leak:?}");
    assert!(matches!(
        resp_leak,
        GuardEvaluationResponse::Deny {
            ref reason_code,
            ..
        } if reason_code == "SENSITIVE_GUARD_REQUEST"
    ));
    assert!(!resp_leak_str.contains(CANARY_HMAC_KEY));
    assert!(!resp_leak_str.contains(CANARY_BEARER_TOKEN));

    server.push_reply(ScriptedHttpReply::RawBytes(http_json_response(
        "500 Internal Server Error",
        "{}",
    )));
    let health = adapter.check_health().await?;
    let health_str = format!("{health:?}");
    assert!(!health_str.contains(CANARY_BEARER_TOKEN));
    assert!(!health_str.contains(CANARY_HMAC_KEY));

    // Vérifier aussi que Debug d'une réponse wire ne contient jamais les secrets d'auth.
    let wire_resp = GuardEvaluateResponse {
        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
        request_id: String::from("r1"),
        decision: WireGuardDecision::Deny,
        evaluation_id: String::from("e1"),
        policy_version: String::from("1"),
        reason_code: String::from("DENY"),
        reason_message: String::from("blocked"),
        expires_at_ms: None,
        constraints: Vec::new(),
        signature_sha256: None,
    };
    let wire_resp_dbg = format!("{wire_resp:?}");
    assert!(!wire_resp_dbg.contains(CANARY_BEARER_TOKEN));
    assert!(!wire_resp_dbg.contains(CANARY_HMAC_KEY));

    Ok(())
}

#[tokio::test]
async fn t_f017_guard_adapter_guard_optional_cannot_bypass_sensitive_or_constrained_allow()
-> TestResult {
    let server = LoopbackGuardServer::start().await?;
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let ids = Arc::new(DeterministicIdGenerator::new(33_001));
    let dir = local_test_dir("guard-optional-bypass")?;
    let root = dir.path().to_path_buf();
    let fence = LineageFence::new(
        AuthorityGeneration::from_u128(33),
        DaemonEpoch::INITIAL,
        Fence::new(1),
    );
    let project_id = ProjectId::from_u128(333);
    let authority = compute_effective_authority(
        Some(project_id),
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: String::from("project"),
            allowed_effects: Some(BTreeSet::from([EffectsClass::LocalWrite])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: None,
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

    let spy = Arc::new(BrokerExecutionSpy::new());
    let fallback = Arc::new(LocalAuthorityFallbackPolicy::with_authorized_refs([
        "policy.local.fallback.v1",
    ]));
    let broker = ActionBroker::new_for_test_memory(
        clock.clone(),
        clock.clone(),
        Arc::new(ManualClockTimer::new(clock.as_ref().clone())),
        ids.clone(),
        Arc::new(TestIsolationProbe::standard_available()),
        spy.clone(),
        fallback,
        BrokerConfig::for_test(fence),
    );

    let adapter = Arc::new(
        HttpGuardAdapter::new(
            GuardAdapterConfig::builder(server.base_url())
                .allow_loopback_http(true)
                .timeout(Duration::from_secs(2))
                .bearer_token(SecretString::from(CANARY_BEARER_TOKEN.to_owned()))
                .hmac_key(SecretString::from(CANARY_HMAC_KEY.to_owned()))
                .build()?,
        )?
        .with_clock(clock.clone())
        .with_id_generator(Arc::new(DeterministicIdGenerator::new(44_000))),
    );

    // configure_guard consomme les 2 premiers request_ids pour capabilities puis check_health.
    server.push_json(&sign_capabilities_payload(
        vec![String::from(NONE_ACCEPTED_PROFILE_ID)],
        false,
        Vec::new(),
        CANARY_HMAC_KEY.as_bytes(),
    ));
    server.push_json(&sign_raw_health_payload(
        DEFAULT_CONTRACT_VERSION,
        WireHealthStatus::Healthy,
        DEFAULT_CONTRACT_VERSION,
        "9",
        1_767_225_600_000,
        CANARY_HMAC_KEY.as_bytes(),
    ));
    let admin = CallerIdentity::admin(ActorId::new("uid:501")?);
    let _snap = broker
        .configure_guard(
            &admin,
            ConfigureGuardCommand {
                endpoint: Some(format!("https://127.0.0.1:{}", server.addr.port())),
                guard_mode: Some(GuardMode::GuardOptional {
                    fallback_policy_ref: String::from("policy.local.fallback.v1"),
                }),
                ..ConfigureGuardCommand::default()
            },
            Some(adapter),
        )
        .await?;

    let requests_after_configure = server.request_count();
    assert_eq!(requests_after_configure, 2);

    // 1. E1 : une requête porteuse d'un secret sous GuardOptional DOIT être refusée GuardDenied
    //    (JAMAIS de repli fallback_policy_ref, zéro appel réseau).
    let sensitive_intent = ActionIntent {
        action_id: ids.new_action_id(),
        subject: ActionSubject::new_replay(
            ActorId::new("replay")?,
            String::from("run:e1"),
            ReplayWorkerId::from_u128(1),
        )?,
        project_id: Some(project_id),
        verb: String::from("Bearer secret-jwt-leak"),
        resource_refs: vec![NormalizedResourceRef::Path(root.join("e1.txt"))],
        payload_digest: ActionIntent::compute_payload_digest(&serde_json::json!({"e1": 1}))?,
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
    let sensitive_id = sensitive_intent.action_id;
    let err_e1 = broker
        .authorize_action(sensitive_intent, &authority)
        .await
        .unwrap_err();
    assert!(matches!(
        err_e1,
        ActionBrokerError::GuardDenied { ref reason_code, .. } if reason_code == "SENSITIVE_GUARD_REQUEST"
    ));
    assert_eq!(
        broker.action_state(sensitive_id),
        Some(ActionState::Denied),
        "GuardOptional ne doit jamais contourner un rejet de secret"
    );
    assert_eq!(
        server.request_count(),
        requests_after_configure,
        "zéro appel réseau pour la requête porteuse de secret"
    );

    // 2. E3 : un Allow contraint sous profil NoneAccepted et mode GuardOptional DOIT être refusé
    //    GuardObligationUnsatisfied (JAMAIS autorisé et JAMAIS replié).
    let broker_id_cursor = DeterministicIdGenerator::new(44_000);
    let _caps_rid = broker_id_cursor.new_uuid();
    let _health_rid = broker_id_cursor.new_uuid();
    let eval_rid = broker_id_cursor.new_uuid().to_string();
    server.push_json(&sign_raw_evaluate_payload(
        DEFAULT_CONTRACT_VERSION,
        &eval_rid,
        WireGuardDecision::Allow,
        "eval-e3-constrained",
        "9",
        "ALLOW_WITH_OBLIGATION",
        "contrainte imposée",
        Some(1_767_225_660_000),
        vec![GuardConstraint {
            constraint_id: String::from("c-strict-1"),
            kind: String::from("strict_fs"),
            parameters: BTreeMap::new(),
            contradiction_group: None,
            continuous: false,
        }],
        CANARY_HMAC_KEY.as_bytes(),
    ));
    let constrained_intent = ActionIntent {
        action_id: ids.new_action_id(),
        subject: ActionSubject::new_replay(
            ActorId::new("replay")?,
            String::from("run:e3"),
            ReplayWorkerId::from_u128(2),
        )?,
        project_id: Some(project_id),
        verb: String::from("fs.write"),
        resource_refs: vec![NormalizedResourceRef::Path(root.join("e3.txt"))],
        payload_digest: ActionIntent::compute_payload_digest(&serde_json::json!({"e3": 1}))?,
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
    let constrained_id = constrained_intent.action_id;
    let err_e3 = broker
        .authorize_action(constrained_intent, &authority)
        .await
        .unwrap_err();
    assert!(matches!(
        err_e3,
        ActionBrokerError::GuardObligationUnsatisfied { .. }
    ));
    assert_eq!(
        broker.action_state(constrained_id),
        Some(ActionState::Denied)
    );
    spy.assert_zero_dispatches();

    Ok(())
}

#[tokio::test]
async fn t_guard_optional_http_never_falls_back_on_401_403_bad_hmac_or_malformed() -> TestResult {
    let server = LoopbackGuardServer::start().await?;
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let ids = Arc::new(DeterministicIdGenerator::new(33_901));
    let dir = local_test_dir("guard-opt-http-401")?;
    let root = dir.path().to_path_buf();
    let fence = LineageFence::new(
        AuthorityGeneration::from_u128(34),
        DaemonEpoch::INITIAL,
        Fence::new(1),
    );
    let project_id = ProjectId::from_u128(334);
    let authority = compute_effective_authority(
        Some(project_id),
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: String::from("project"),
            allowed_effects: Some(BTreeSet::from([EffectsClass::LocalWrite])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: None,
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

    let spy = Arc::new(BrokerExecutionSpy::new());
    let fallback = Arc::new(LocalAuthorityFallbackPolicy::with_authorized_refs([
        "policy.local.fallback.v1",
    ]));
    let broker = ActionBroker::new_for_test_memory(
        clock.clone(),
        clock.clone(),
        Arc::new(ManualClockTimer::new(clock.as_ref().clone())),
        ids.clone(),
        Arc::new(TestIsolationProbe::standard_available()),
        spy.clone(),
        fallback,
        BrokerConfig::for_test(fence),
    );

    let adapter = Arc::new(
        HttpGuardAdapter::new(
            GuardAdapterConfig::builder(server.base_url())
                .allow_loopback_http(true)
                .timeout(Duration::from_secs(2))
                .bearer_token(SecretString::from(CANARY_BEARER_TOKEN.to_owned()))
                .hmac_key(SecretString::from(CANARY_HMAC_KEY.to_owned()))
                .build()?,
        )?
        .with_clock(clock.clone())
        .with_id_generator(Arc::new(DeterministicIdGenerator::new(45_000))),
    );

    server.push_json(&sign_capabilities_payload(
        vec![String::from(NONE_ACCEPTED_PROFILE_ID)],
        false,
        Vec::new(),
        CANARY_HMAC_KEY.as_bytes(),
    ));
    server.push_json(&sign_raw_health_payload(
        DEFAULT_CONTRACT_VERSION,
        WireHealthStatus::Healthy,
        DEFAULT_CONTRACT_VERSION,
        "9",
        1_767_225_600_000,
        CANARY_HMAC_KEY.as_bytes(),
    ));
    let admin = CallerIdentity::admin(ActorId::new("uid:501")?);
    broker
        .configure_guard(
            &admin,
            ConfigureGuardCommand {
                endpoint: Some(format!("https://127.0.0.1:{}", server.addr.port())),
                guard_mode: Some(GuardMode::GuardOptional {
                    fallback_policy_ref: String::from("policy.local.fallback.v1"),
                }),
                ..ConfigureGuardCommand::default()
            },
            Some(adapter),
        )
        .await?;

    let broker_id_cursor = DeterministicIdGenerator::new(45_000);
    let _caps_rid = broker_id_cursor.new_uuid();
    let _health_rid = broker_id_cursor.new_uuid();

    // 401 Unauthorized, 403 Forbidden, mauvais HMAC, JSON malformé : tous refusés GuardDenied.
    server.push_reply(ScriptedHttpReply::RawBytes(http_json_response(
        "401 Unauthorized",
        r#"{"error":{"code":"UNAUTHORIZED","message":"invalid bearer token"}}"#,
    )));
    server.push_reply(ScriptedHttpReply::RawBytes(http_json_response(
        "403 Forbidden",
        r#"{"error":{"code":"FORBIDDEN","message":"policy token forbidden"}}"#,
    )));
    let _rid_401 = broker_id_cursor.new_uuid();
    let _rid_403 = broker_id_cursor.new_uuid();
    let bad_hmac_rid = broker_id_cursor.new_uuid().to_string();
    server.push_json(&sign_raw_evaluate_payload(
        DEFAULT_CONTRACT_VERSION,
        &bad_hmac_rid,
        WireGuardDecision::Allow,
        "eval-bad-hmac",
        "9",
        "OK",
        "tampered allow",
        Some(1_767_225_660_000),
        Vec::new(),
        b"wrong-hmac-key-0123456789abcdef01",
    ));
    server.push_json("{invalid-json");

    for (idx, label) in ["http_401", "http_403", "bad_hmac", "malformed_json"]
        .into_iter()
        .enumerate()
    {
        let intent = ActionIntent {
            action_id: ids.new_action_id(),
            subject: ActionSubject::new_control_plane(
                ActorId::new("uid:501")?,
                format!("cmd:auth:{idx}"),
            )?,
            project_id: Some(project_id),
            verb: String::from("fs.write"),
            resource_refs: vec![NormalizedResourceRef::Path(
                root.join(format!("{label}.txt")),
            )],
            payload_digest: ActionIntent::compute_payload_digest(
                &serde_json::json!({ "case": label }),
            )?,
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
        let aid = intent.action_id;
        let err = broker
            .authorize_action(intent, &authority)
            .await
            .unwrap_err();
        assert!(
            matches!(err, ActionBrokerError::GuardDenied { .. }),
            "cas `{label}` sous GuardOptional doit retourner GuardDenied, obtenu {err:?}"
        );
        assert_eq!(broker.action_state(aid), Some(ActionState::Denied));
    }

    spy.assert_zero_dispatches();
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

// Native AI-Guard 0.1.0 healthz body, cf. agentsandbox c4c4d2a, src/api.rs.
// A generic health indicator cannot establish an Unleash GuardPort policy revision.
#[tokio::test]
async fn native_gateway_liveness_alone_does_not_qualify_the_guard_mapping() -> TestResult {
    let server = LoopbackGuardServer::start().await?;
    let config = GuardAdapterConfig::builder(server.base_url())
        .allow_loopback_http(true)
        .timeout(Duration::from_secs(2))
        .build()?;
    let adapter = HttpGuardAdapter::new(config)?;
    server.push_reply(ScriptedHttpReply::RawBytes(http_json_response(
        "200 OK",
        r#"{"status":"ok","service":"gateway","version":"0.1.0"}"#,
    )));
    let health = adapter.check_health().await?;
    assert_eq!(server.request_count(), 1);
    assert_eq!(health.status, GuardHealthStatus::Unavailable);
    assert_eq!(health.policy_revision, None);
    Ok(())
}

#[tokio::test]
async fn throttled_guard_does_not_repeat_the_same_evaluation() -> TestResult {
    let server = LoopbackGuardServer::start().await?;
    let adapter = build_loopback_adapter(&server.base_url(), Duration::from_secs(2), 4096);
    server.push_reply(ScriptedHttpReply::RawBytes(http_raw_response(
        "429 Too Many Requests",
        "Retry-After: 0\r\nContent-Type: application/json\r\n",
        r#"{"error":"rate_limited"}"#,
    )));
    let result = adapter
        .evaluate_action(&sample_broker_eval_request(420))
        .await;
    assert!(matches!(result, Err(GuardPortError::Unavailable { .. })));
    assert_eq!(server.request_count(), 1);
    Ok(())
}

#[tokio::test]
async fn t_lot1_wire_evaluate_request_projects_all_revocable_identities_and_enforces_exclusions()
-> TestResult {
    let server = LoopbackGuardServer::start().await?;
    let adapter = build_loopback_adapter(&server.base_url(), Duration::from_secs(2), 65_536);

    // 1. Invocation complète : agent_id, invocation_id, attempt_id, mission_id, role, skill, principal_id.
    let inv_id = InvocationId::from_u128(11_001);
    let att_id = AttemptId::from_u128(11_002);
    let agent_id = AgentId::from_u128(11_003);
    let mission_id = MissionId::from_u128(11_004);
    let mut inv_req = sample_broker_eval_request(11_000);
    inv_req.subject = GuardSubjectSnapshot {
        kind: SubjectKind::Invocation,
        principal_id: ActorId::new("user-inv-1").unwrap(),
        cause_ref: String::from("mission:run-42"),
        invocation_id: Some(inv_id),
        attempt_id: Some(att_id),
        replay_worker_id: None,
        agent_id: Some(agent_id),
        role_version: Some(RoleVersionRef {
            role_id: String::from("coder"),
            version: 5,
        }),
        skill_version: Some(SkillVersionRef {
            skill_id: String::from("rust-refactor"),
            version: 12,
        }),
        mission_id: Some(mission_id),
    };
    let wire_inv = WireEvaluateRequest::from_broker_request(
        &inv_req,
        DEFAULT_CONTRACT_VERSION,
        String::from("req-inv-1"),
        "unleash.guard_mapping.none_accepted.v1",
    )?;
    assert_eq!(
        wire_inv.attributes.get("subject_kind").map(String::as_str),
        Some("invocation")
    );
    assert_eq!(
        wire_inv.attributes.get("invocation_id").map(String::as_str),
        Some(inv_id.to_string().as_str())
    );
    assert_eq!(
        wire_inv.attributes.get("attempt_id").map(String::as_str),
        Some(att_id.to_string().as_str())
    );
    assert_eq!(
        wire_inv.attributes.get("agent_id").map(String::as_str),
        Some(agent_id.to_string().as_str())
    );
    assert_eq!(
        wire_inv.attributes.get("mission_id").map(String::as_str),
        Some(mission_id.to_string().as_str())
    );
    assert_eq!(
        wire_inv.attributes.get("role_id").map(String::as_str),
        Some("coder")
    );
    assert_eq!(
        wire_inv.attributes.get("role_version").map(String::as_str),
        Some("5")
    );
    assert_eq!(
        wire_inv.attributes.get("skill_id").map(String::as_str),
        Some("rust-refactor")
    );
    assert_eq!(
        wire_inv.attributes.get("skill_version").map(String::as_str),
        Some("12")
    );
    assert!(!wire_inv.attributes.contains_key("replay_worker_id"));

    // 2. Replay : replay_worker_id émis, aucune identité invocation/agent.
    let rw_id = ReplayWorkerId::from_u128(11_005);
    let mut rw_req = sample_broker_eval_request(11_100);
    rw_req.subject = GuardSubjectSnapshot {
        kind: SubjectKind::Replay,
        principal_id: ActorId::new("replay-actor").unwrap(),
        cause_ref: format!("replay_worker:{rw_id}"),
        invocation_id: None,
        attempt_id: None,
        replay_worker_id: Some(rw_id),
        agent_id: None,
        role_version: None,
        skill_version: None,
        mission_id: None,
    };
    let wire_rw = WireEvaluateRequest::from_broker_request(
        &rw_req,
        DEFAULT_CONTRACT_VERSION,
        String::from("req-rw-1"),
        "unleash.guard_mapping.none_accepted.v1",
    )?;
    assert_eq!(
        wire_rw.attributes.get("subject_kind").map(String::as_str),
        Some("replay")
    );
    assert_eq!(
        wire_rw
            .attributes
            .get("replay_worker_id")
            .map(String::as_str),
        Some(rw_id.to_string().as_str())
    );
    assert!(!wire_rw.attributes.contains_key("agent_id"));
    assert!(!wire_rw.attributes.contains_key("invocation_id"));
    assert!(!wire_rw.attributes.contains_key("attempt_id"));

    // 3. ControlPlane : cause_ref `control_plane:<id>` préservée, zéro champ invocation/replay.
    let mut cp_req = sample_broker_eval_request(11_200);
    cp_req.subject.cause_ref = String::from("control_plane:scheduler");
    let wire_cp = WireEvaluateRequest::from_broker_request(
        &cp_req,
        DEFAULT_CONTRACT_VERSION,
        String::from("req-cp-1"),
        "unleash.guard_mapping.none_accepted.v1",
    )?;
    assert_eq!(
        wire_cp.attributes.get("subject_kind").map(String::as_str),
        Some("control_plane")
    );
    assert_eq!(
        wire_cp.attributes.get("cause_ref").map(String::as_str),
        Some("control_plane:scheduler")
    );
    assert!(!wire_cp.attributes.contains_key("agent_id"));
    assert!(!wire_cp.attributes.contains_key("invocation_id"));
    assert!(!wire_cp.attributes.contains_key("attempt_id"));
    assert!(!wire_cp.attributes.contains_key("replay_worker_id"));

    // 4. Règles d'exclusion strictes : Replay portant agent_id ou Invocation portant replay_worker_id refusés.
    let mut invalid_rw = rw_req.clone();
    invalid_rw.subject.agent_id = Some(agent_id);
    assert!(matches!(
        WireEvaluateRequest::from_broker_request(
            &invalid_rw,
            DEFAULT_CONTRACT_VERSION,
            String::from("req-bad-1"),
            "unleash.guard_mapping.none_accepted.v1",
        ),
        Err(GuardAdapterError::InvalidRequest { .. })
    ));

    let mut invalid_inv = inv_req.clone();
    invalid_inv.subject.replay_worker_id = Some(rw_id);
    assert!(matches!(
        WireEvaluateRequest::from_broker_request(
            &invalid_inv,
            DEFAULT_CONTRACT_VERSION,
            String::from("req-bad-2"),
            "unleash.guard_mapping.none_accepted.v1",
        ),
        Err(GuardAdapterError::InvalidRequest { .. })
    ));

    // 5. Limite 64 attributs : 80 ressources ne doivent jamais évincer les identités révocables.
    let mut many_res = inv_req.clone();
    many_res.resource_refs = (0..80)
        .map(|i| format!("path:/workspace/f{i}.txt"))
        .collect();
    let wire_many = WireEvaluateRequest::from_broker_request(
        &many_res,
        DEFAULT_CONTRACT_VERSION,
        String::from("req-many-res"),
        "unleash.guard_mapping.none_accepted.v1",
    )?;
    assert_eq!(wire_many.attributes.len(), 64);
    assert_eq!(
        wire_many
            .attributes
            .get("resource_count")
            .map(String::as_str),
        Some("80")
    );
    assert!(wire_many.attributes.contains_key("skill_id"));
    assert!(wire_many.attributes.contains_key("skill_version"));
    assert!(wire_many.attributes.contains_key("invocation_id"));
    assert!(wire_many.attributes.contains_key("agent_id"));

    // 6. Fuite secret dans skill_id bloquée zéro-réseau avant envoi HTTP.
    let mut leak_skill = inv_req;
    leak_skill.subject.skill_version = Some(SkillVersionRef {
        skill_id: format!("skill-{CANARY_HMAC_KEY}"),
        version: 1,
    });
    let resp_leak = adapter.evaluate_action(&leak_skill).await?;
    assert!(matches!(
        resp_leak,
        GuardEvaluationResponse::Deny {
            ref reason_code,
            ..
        } if reason_code == "SENSITIVE_GUARD_REQUEST"
    ));
    assert_eq!(server.request_count(), 0);

    Ok(())
}

#[tokio::test]
async fn t_lot2_negotiate_capabilities_real_endpoint_hmac_caching_and_strict_404() -> TestResult {
    let server = LoopbackGuardServer::start().await?;
    let adapter = build_loopback_adapter(&server.base_url(), Duration::from_secs(2), 65_536);

    // 1. 200 OK signé HMAC -> met en cache les capacités réelles et expose tous les drapeaux.
    assert!(adapter.cached_capabilities().is_none());
    server.push_json(&sign_capabilities_payload(
        vec![
            String::from(NONE_ACCEPTED_PROFILE_ID),
            String::from("unleash.guard_mapping.approval_v1"),
        ],
        true,
        Vec::new(),
        CANARY_HMAC_KEY.as_bytes(),
    ));
    let caps = adapter
        .negotiate_capabilities(NegotiateCapabilitiesRequest {
            supported_protocol_versions: vec![String::from(GUARD_PORT_PROTOCOL_VERSION)],
            requested_mapping_profile: GuardMappingProfile::NoneAccepted,
            requested_executor: ExecutorKind::Unleash,
        })
        .await?;
    let cap_req = server.last_captured();
    assert_eq!(cap_req.method, "GET");
    assert_eq!(cap_req.path, "/v1/capabilities");
    assert!(caps.supports_revocation);
    assert!(caps.supports_remote_approval);
    assert!(caps.supports_policy_summary);
    assert!(caps.supports_audit_reference);
    assert_eq!(adapter.cached_capabilities(), Some(caps));

    // 2. Signature HMAC altérée -> Unauthorized fail-closed.
    server.push_json(&sign_capabilities_payload(
        vec![String::from(NONE_ACCEPTED_PROFILE_ID)],
        false,
        Vec::new(),
        b"wrong-hmac-key-of-sufficient-length",
    ));
    let bad_sig = adapter
        .negotiate_capabilities(NegotiateCapabilitiesRequest {
            supported_protocol_versions: vec![String::from(GUARD_PORT_PROTOCOL_VERSION)],
            requested_mapping_profile: GuardMappingProfile::NoneAccepted,
            requested_executor: ExecutorKind::Unleash,
        })
        .await
        .unwrap_err();
    assert!(matches!(bad_sig, GuardPortError::Unauthorized { .. }));

    // 3. Repli 404 toléré uniquement pour NoneAccepted + Unleash.
    server.push_reply(ScriptedHttpReply::RawBytes(http_json_response(
        "404 Not Found",
        &closed_error_body("NOT_FOUND", "not implemented", None),
    )));
    let fallback_caps = adapter
        .negotiate_capabilities(NegotiateCapabilitiesRequest {
            supported_protocol_versions: vec![String::from(GUARD_PORT_PROTOCOL_VERSION)],
            requested_mapping_profile: GuardMappingProfile::NoneAccepted,
            requested_executor: ExecutorKind::Unleash,
        })
        .await?;
    assert!(!fallback_caps.supports_revocation);
    assert!(!fallback_caps.supports_remote_approval);
    assert!(!fallback_caps.supports_policy_summary);
    assert!(!fallback_caps.supports_audit_reference);

    // 4. Repli 404 strictement REFUSÉ pour profil Qualified.
    let qualified_profile = GuardMappingProfile::Qualified {
        profile_id: String::from("unleash.guard_mapping.approval_v1"),
        version: 1,
        supported_obligations: BTreeSet::new(),
        supports_remote_approval: true,
    };
    let q_cfg = GuardAdapterConfig::builder(server.base_url())
        .allow_loopback_http(true)
        .timeout(Duration::from_secs(2))
        .mapping_profile(qualified_profile.clone())
        .hmac_key(SecretString::from(CANARY_HMAC_KEY.to_owned()))
        .build()?;
    let q_adapter = HttpGuardAdapter::new(q_cfg)?;
    server.push_reply(ScriptedHttpReply::RawBytes(http_json_response(
        "404 Not Found",
        &closed_error_body("NOT_FOUND", "not implemented", None),
    )));
    let err_404_q = q_adapter
        .negotiate_capabilities(NegotiateCapabilitiesRequest {
            supported_protocol_versions: vec![String::from(GUARD_PORT_PROTOCOL_VERSION)],
            requested_mapping_profile: qualified_profile.clone(),
            requested_executor: ExecutorKind::Unleash,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err_404_q,
        GuardPortError::UnsupportedCapability { .. }
    ));

    // 5. Qualified acceptant supports_remote_approval=true échoue si serveur annonce false.
    server.push_json(&sign_capabilities_payload(
        vec![String::from("unleash.guard_mapping.approval_v1")],
        false,
        Vec::new(),
        CANARY_HMAC_KEY.as_bytes(),
    ));
    let err_no_app = q_adapter
        .negotiate_capabilities(NegotiateCapabilitiesRequest {
            supported_protocol_versions: vec![String::from(GUARD_PORT_PROTOCOL_VERSION)],
            requested_mapping_profile: qualified_profile,
            requested_executor: ExecutorKind::Unleash,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err_no_app,
        GuardPortError::UnsupportedCapability { .. }
    ));

    Ok(())
}

#[tokio::test]
async fn t_lot2_revoke_subject_and_read_revocation_all_seven_kinds_and_errors() -> TestResult {
    let server = LoopbackGuardServer::start().await?;
    let adapter = build_loopback_adapter(&server.base_url(), Duration::from_secs(2), 65_536);
    let id_cursor = DeterministicIdGenerator::new(17_001);

    let project_id = ProjectId::from_u128(505);
    let cases = [
        (TypedSubjectRef::Agent(AgentId::from_u128(1)), "agent", None),
        (
            TypedSubjectRef::Invocation(InvocationId::from_u128(2)),
            "invocation",
            None,
        ),
        (
            TypedSubjectRef::ReplayWorker(ReplayWorkerId::from_u128(3)),
            "replay_worker",
            Some(project_id),
        ),
        (
            TypedSubjectRef::Principal(ActorId::new("alice")?),
            "principal",
            None,
        ),
        (
            TypedSubjectRef::RoleVersion(RoleVersionRef {
                role_id: String::from("ops"),
                version: 3,
            }),
            "role_version",
            None,
        ),
        (
            TypedSubjectRef::SkillVersion(SkillVersionRef {
                skill_id: String::from("db-migrate"),
                version: 2,
            }),
            "skill_version",
            Some(project_id),
        ),
        (
            TypedSubjectRef::ControlPlane(String::from("scheduler")),
            "control_plane",
            None,
        ),
    ];

    for (idx, (subject, expected_kind, proj)) in cases.iter().enumerate() {
        let req_id = id_cursor.new_uuid().to_string();
        let revocation_id = format!("rev-lot2-{idx}");
        let scope = if proj.is_some() { "project" } else { "global" };
        let mut signed_resp = WireRevocationResponse {
            schema_version: String::from(DEFAULT_CONTRACT_VERSION),
            request_id: req_id.clone(),
            revocation_id: revocation_id.clone(),
            remote_ref: format!("aig-rev-{revocation_id}"),
            status: String::from("revoked"),
            subject_kind: (*expected_kind).to_owned(),
            subject_key: subject.canonical_key(),
            scope: scope.to_owned(),
            project_id: proj.map(|p| p.to_string()),
            reason: String::from("revocation mandated"),
            revision: u64::try_from(idx + 1).unwrap(),
            revoked_at_ms: 1_767_225_601_000,
            audit_ref: format!("audit:default:seq:{}", idx + 1),
            audit: None,
            signature_sha256: None,
        };
        signed_resp.sign_hmac(CANARY_HMAC_KEY.as_bytes())?;
        server.push_json(&serde_json::to_string(&signed_resp)?);

        let broker_req = GuardSubjectActionRequest {
            subject_key: subject.canonical_key(),
            project_id: *proj,
            reason: String::from("revocation mandated"),
            revision: Revision::new(u64::try_from(idx + 1).unwrap()),
            actor_id: Some(String::from("admin:sec")),
            revocation_id: Some(revocation_id.clone()),
        };
        let receipt = adapter.revoke_subject(&broker_req).await?;
        assert_eq!(receipt.remote_ref, format!("aig-rev-{revocation_id}"));

        let cap = server.last_captured();
        assert_eq!(cap.method, "POST");
        assert_eq!(cap.path, "/v1/revocations");
        let sent: WireRevocationRequest = serde_json::from_slice(&cap.body)?;
        assert_eq!(sent.subject_kind, *expected_kind);
        assert_eq!(sent.subject_key, subject.canonical_key());
        assert_eq!(sent.scope, scope);
        assert_eq!(sent.actor_id, "admin:sec");
    }

    // Relecture idempotente GET /v1/revocations/{revocation_id}.
    let _read_req_id = id_cursor.new_uuid();
    let mut read_resp = WireRevocationResponse {
        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
        request_id: String::from("orig-req-1"),
        revocation_id: String::from("rev-lot2-0"),
        remote_ref: String::from("aig-rev-rev-lot2-0"),
        status: String::from("revoked"),
        subject_kind: String::from("agent"),
        subject_key: TypedSubjectRef::Agent(AgentId::from_u128(1)).canonical_key(),
        scope: String::from("global"),
        project_id: None,
        reason: String::from("revocation mandated"),
        revision: 1,
        revoked_at_ms: 1_767_225_601_000,
        audit_ref: String::from("audit:default:seq:1"),
        audit: None,
        signature_sha256: None,
    };
    read_resp.sign_hmac(CANARY_HMAC_KEY.as_bytes())?;
    server.push_json(&serde_json::to_string(&read_resp)?);
    let read_receipt = adapter.read_revocation("rev-lot2-0").await?;
    assert_eq!(read_receipt.remote_ref, "aig-rev-rev-lot2-0");
    assert_eq!(server.last_captured().path, "/v1/revocations/rev-lot2-0");

    // 409 IDEMPOTENCY_CONFLICT -> GuardPortError::Conflict sans retry.
    let _c_id = id_cursor.new_uuid();
    let before = server.request_count();
    server.push_reply(ScriptedHttpReply::RawBytes(http_json_response(
        "409 Conflict",
        &closed_error_body("IDEMPOTENCY_CONFLICT", "payload mismatch", None),
    )));
    let req_conflict = GuardSubjectActionRequest {
        subject_key: String::from("principal:alice"),
        project_id: None,
        reason: String::from("conflict"),
        revision: Revision::new(1),
        actor_id: Some(String::from("admin")),
        revocation_id: Some(String::from("rev-lot2-0")),
    };
    let err_conflict = adapter.revoke_subject(&req_conflict).await.unwrap_err();
    assert!(matches!(
        err_conflict,
        GuardPortError::Conflict { ref code, .. } if code == "IDEMPOTENCY_CONFLICT"
    ));
    assert_eq!(server.request_count() - before, 1);

    // 401 & 429 fail-closed, et secret bloqué avant réseau.
    let _u_id = id_cursor.new_uuid();
    server.push_reply(ScriptedHttpReply::RawBytes(http_json_response(
        "401 Unauthorized",
        &closed_error_body("UNAUTHORIZED", "bad token", None),
    )));
    assert!(matches!(
        adapter.revoke_subject(&req_conflict).await,
        Err(GuardPortError::Unauthorized { .. })
    ));

    let _rl_id = id_cursor.new_uuid();
    server.push_reply(ScriptedHttpReply::RawBytes(http_json_response(
        "429 Too Many Requests",
        &closed_error_body("RATE_LIMITED", "slow down", None),
    )));
    assert!(matches!(
        adapter.revoke_subject(&req_conflict).await,
        Err(GuardPortError::Unavailable { .. })
    ));

    let count_before_secret = server.request_count();
    let mut secret_req = req_conflict;
    secret_req.reason = format!("leak {CANARY_BEARER_TOKEN}");
    assert!(matches!(
        adapter.revoke_subject(&secret_req).await,
        Err(GuardPortError::Unauthorized { .. })
    ));
    assert_eq!(server.request_count(), count_before_secret);

    Ok(())
}

#[tokio::test]
async fn t_lot2_read_policy_summary_zero_query_and_hmac() -> TestResult {
    let server = LoopbackGuardServer::start().await?;
    let adapter = build_loopback_adapter(&server.base_url(), Duration::from_secs(2), 65_536);

    let mut summary_resp = WirePolicySummaryResponse {
        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
        policy_version: String::from("15"),
        policy_revision: 15,
        policy_digest: format!("sha256:{}", "d".repeat(64)),
        profile: String::from("strict"),
        remote_write_supported: false,
        external_admin_url: None,
        summary: String::from("Strict policy active."),
        jev_enabled: false,
        active_revocations_count: 2,
        checked_at_ms: 1_767_225_605_000,
        signature_sha256: None,
    };
    summary_resp.sign_hmac(CANARY_HMAC_KEY.as_bytes())?;
    server.push_json(&serde_json::to_string(&summary_resp)?);

    let out = adapter
        .read_policy_summary(Some(ProjectId::from_u128(999)))
        .await?;
    assert_eq!(out.policy_revision, Revision::new(15));
    assert!(!out.remote_write_supported);
    assert_eq!(out.external_admin_url, None);
    assert_eq!(out.summary, "Strict policy active.");
    let cap = server.last_captured();
    assert_eq!(cap.method, "GET");
    assert_eq!(cap.path, "/v1/policy/summary");

    // Signature HMAC invalide refusée fail-closed.
    summary_resp.sign_hmac(b"wrong-key-of-sufficient-length-000")?;
    server.push_json(&serde_json::to_string(&summary_resp)?);
    let err = adapter.read_policy_summary(None).await.unwrap_err();
    assert!(matches!(err, GuardPortError::Unauthorized { .. }));

    Ok(())
}

#[tokio::test]
async fn t_lot2_read_audit_reference_prefixes_percent_encoding_and_hmac() -> TestResult {
    let server = LoopbackGuardServer::start().await?;
    let adapter = build_loopback_adapter(&server.base_url(), Duration::from_secs(2), 65_536);
    let aid = ActionId::from_u128(88_001);

    // 1. Identifiant brut sans préfixe -> préfixé automatiquement par `eval:` et encodé `%3A`.
    let mut audit_eval = WireAuditReferenceResponse {
        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
        audit_id: String::from("audit:default:seq:7"),
        kind: String::from("evaluate"),
        status: String::from("committed"),
        observed_at_ms: 1_767_225_610_000,
        audit_seq: 7,
        audit_hash: format!("sha256:{}", "e".repeat(64)),
        request_id: String::from("req-1"),
        evaluation_id: Some(String::from("eval-raw-uuid")),
        revocation_id: None,
        request_hash: format!("sha256:{}", "f".repeat(64)),
        decision: Some(WireGuardDecision::Allow),
        reason_code: Some(String::from("POLICY_ALLOW")),
        policy_version: Some(String::from("1")),
        expires_at_ms: Some(1_767_225_670_000),
        signature_sha256: None,
    };
    audit_eval.sign_hmac(CANARY_HMAC_KEY.as_bytes())?;
    server.push_json(&serde_json::to_string(&audit_eval)?);

    let dref_raw = GuardDecisionRef::new("eval-raw-uuid")?;
    let got_eval = adapter.read_audit_reference(aid, Some(&dref_raw)).await?;
    assert_eq!(got_eval.audit_id, "audit:default:seq:7");
    assert_eq!(got_eval.status, "committed");
    assert_eq!(server.last_captured().path, "/v1/audit/eval:eval-raw-uuid");

    // 2. Préfixes connus conservés et caractères spéciaux percent-encodés sur un seul segment.
    let mut audit_rev = WireAuditReferenceResponse {
        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
        audit_id: String::from("audit:café crème:seq:9"),
        kind: String::from("revocation"),
        status: String::from("committed"),
        observed_at_ms: 1_767_225_612_000,
        audit_seq: 9,
        audit_hash: format!("sha256:{}", "1".repeat(64)),
        request_id: String::from("req-2"),
        evaluation_id: None,
        revocation_id: Some(String::from("rev-9")),
        request_hash: format!("sha256:{}", "2".repeat(64)),
        decision: None,
        reason_code: None,
        policy_version: None,
        expires_at_ms: None,
        signature_sha256: None,
    };
    audit_rev.sign_hmac(CANARY_HMAC_KEY.as_bytes())?;
    server.push_json(&serde_json::to_string(&audit_rev)?);

    let dref_accent = GuardDecisionRef::new("audit:café crème/seq:9")?;
    let got_rev = adapter
        .read_audit_reference(aid, Some(&dref_accent))
        .await?;
    assert_eq!(got_rev.audit_id, "audit:café crème:seq:9");
    assert_eq!(
        server.last_captured().path,
        "/v1/audit/audit:caf%C3%A9%20cr%C3%A8me%2Fseq:9"
    );

    // 3. Absence de decision_ref -> Unavailable sans appel réseau.
    let before_none = server.request_count();
    assert!(matches!(
        adapter.read_audit_reference(aid, None).await,
        Err(GuardPortError::Unavailable { .. })
    ));
    assert_eq!(server.request_count(), before_none);

    Ok(())
}

#[tokio::test]
async fn t_lot3_phase2_approval_resolution_projection_priority_secret_and_conflict() -> TestResult {
    let server = LoopbackGuardServer::start().await?;
    let adapter = build_loopback_adapter(&server.base_url(), Duration::from_secs(2), 65_536);
    let approval_digest = Sha256Digest::from_bytes(b"approval-decision-canonical");

    // 1. Avec 60 ressources, les 7 attributs Phase 2 sont projetés AVANT `resource_ref_*`
    //    et ne sont jamais tronqués par `MAX_ATTRIBUTE_COUNT = 64`.
    let mut req = sample_broker_eval_request(700);
    req.resource_refs = (0..60)
        .map(|i| format!("path:/workspace/file-{i}.txt"))
        .collect();
    req.previous_evaluation_id = Some(String::from("eval-phase1-001"));
    req.approval_resolution = Some(GuardApprovalResolution {
        previous_evaluation_id: String::from("eval-phase1-001"),
        approval_id: String::from("receipt-999"),
        decision: ApprovalDecision::Approve,
        actor_id: ActorId::new("human:ops")?,
        decided_at_ms: TimestampMs::new(1_767_225_650_000),
        note: Some(String::from("approuvé pour build")),
        approval_digest,
    });

    let wire = WireEvaluateRequest::from_broker_request(
        &req,
        DEFAULT_CONTRACT_VERSION,
        String::from("req-phase2-1"),
        NONE_ACCEPTED_PROFILE_ID,
    )?;
    assert_eq!(wire.attributes.len(), 64);
    assert_eq!(
        wire.attributes
            .get("previous_evaluation_id")
            .map(String::as_str),
        Some("eval-phase1-001")
    );
    assert_eq!(
        wire.attributes.get("approval_id").map(String::as_str),
        Some("receipt-999")
    );
    assert_eq!(
        wire.attributes.get("approval_decision").map(String::as_str),
        Some("approved")
    );
    assert_eq!(
        wire.attributes.get("approval_actor_id").map(String::as_str),
        Some("human:ops")
    );
    assert_eq!(
        wire.attributes.get("approval_digest").map(String::as_str),
        Some(approval_digest.as_prefixed_str().as_str())
    );
    assert_eq!(
        wire.attributes
            .get("approval_decided_at_ms")
            .map(String::as_str),
        Some("1767225650000")
    );
    assert_eq!(
        wire.attributes.get("approval_note").map(String::as_str),
        Some("approuvé pour build")
    );

    // 2. Décision Deny -> `"denied"` et note blanche/None -> clé `approval_note` omise.
    req.approval_resolution = Some(GuardApprovalResolution {
        previous_evaluation_id: String::from("eval-phase1-001"),
        approval_id: String::from("receipt-999"),
        decision: ApprovalDecision::Deny,
        actor_id: ActorId::new("human:ops")?,
        decided_at_ms: TimestampMs::new(1_767_225_650_000),
        note: Some(String::from("   ")),
        approval_digest,
    });
    let wire_deny = WireEvaluateRequest::from_broker_request(
        &req,
        DEFAULT_CONTRACT_VERSION,
        String::from("req-phase2-2"),
        NONE_ACCEPTED_PROFILE_ID,
    )?;
    assert_eq!(
        wire_deny
            .attributes
            .get("approval_decision")
            .map(String::as_str),
        Some("denied")
    );
    assert!(!wire_deny.attributes.contains_key("approval_note"));

    // 3. Canari secret dans approval_note refusé AVANT tout appel réseau.
    let mut req_secret = sample_broker_eval_request(701);
    req_secret.previous_evaluation_id = Some(String::from("eval-phase1-001"));
    req_secret.approval_resolution = Some(GuardApprovalResolution {
        previous_evaluation_id: String::from("eval-phase1-001"),
        approval_id: String::from("receipt-999"),
        decision: ApprovalDecision::Approve,
        actor_id: ActorId::new("human:ops")?,
        decided_at_ms: TimestampMs::new(1_767_225_650_000),
        note: Some(format!("leak {CANARY_BEARER_TOKEN}")),
        approval_digest,
    });
    let count_before_secret = server.request_count();
    let secret_out = adapter.evaluate_action(&req_secret).await?;
    assert!(matches!(
        secret_out,
        GuardEvaluationResponse::Deny { ref reason_code, .. } if reason_code == "SENSITIVE_GUARD_REQUEST"
    ));
    assert_eq!(server.request_count(), count_before_secret);

    // 4. Réponse HTTP 409 APPROVAL_STATE_CONFLICT -> GuardPortError::Conflict sans retry.
    req_secret.approval_resolution = Some(GuardApprovalResolution {
        previous_evaluation_id: String::from("eval-phase1-001"),
        approval_id: String::from("receipt-999"),
        decision: ApprovalDecision::Approve,
        actor_id: ActorId::new("human:ops")?,
        decided_at_ms: TimestampMs::new(1_767_225_650_000),
        note: Some(String::from("divergence contexte")),
        approval_digest,
    });
    let before_409 = server.request_count();
    server.push_reply(ScriptedHttpReply::RawBytes(http_json_response(
        "409 Conflict",
        &closed_error_body(
            "APPROVAL_STATE_CONFLICT",
            "context hash mismatch between phase 1 and phase 2",
            None,
        ),
    )));
    let err_409 = adapter.evaluate_action(&req_secret).await.unwrap_err();
    assert!(matches!(
        err_409,
        GuardPortError::Conflict { ref code, .. } if code == "APPROVAL_STATE_CONFLICT"
    ));
    assert_eq!(server.request_count() - before_409, 1);

    Ok(())
}

#[tokio::test]
async fn t_lot4_x_unleash_timeout_ms_header_emitted_in_bounds_and_omitted_below_100ms() -> TestResult
{
    let server = LoopbackGuardServer::start().await?;

    // 1. Nominal (2 000 ms) : tous les endpoints émettent `x-unleash-timeout-ms: 2000`.
    let adapter_2s = build_loopback_adapter(&server.base_url(), Duration::from_secs(2), 65_536);
    let id_cursor = DeterministicIdGenerator::new(17_001);

    let _rid_caps = id_cursor.new_uuid();
    server.push_json(&sign_capabilities_payload(
        vec![String::from(NONE_ACCEPTED_PROFILE_ID)],
        false,
        Vec::new(),
        CANARY_HMAC_KEY.as_bytes(),
    ));
    let _ = adapter_2s
        .negotiate_capabilities(NegotiateCapabilitiesRequest {
            supported_protocol_versions: vec![String::from(GUARD_PORT_PROTOCOL_VERSION)],
            requested_mapping_profile: GuardMappingProfile::NoneAccepted,
            requested_executor: ExecutorKind::Unleash,
        })
        .await?;
    assert_eq!(
        server
            .last_captured()
            .headers
            .get("x-unleash-timeout-ms")
            .map(String::as_str),
        Some("2000")
    );

    let _rid_health = id_cursor.new_uuid();
    server.push_json(&sign_raw_health_payload(
        DEFAULT_CONTRACT_VERSION,
        WireHealthStatus::Healthy,
        GUARD_PORT_PROTOCOL_VERSION,
        "1",
        1_767_225_600_000,
        CANARY_HMAC_KEY.as_bytes(),
    ));
    let _ = adapter_2s.check_health().await?;
    assert_eq!(
        server
            .last_captured()
            .headers
            .get("x-unleash-timeout-ms")
            .map(String::as_str),
        Some("2000")
    );

    let rid_eval = id_cursor.new_uuid().to_string();
    server.push_json(&sign_raw_evaluate_payload(
        DEFAULT_CONTRACT_VERSION,
        &rid_eval,
        WireGuardDecision::Allow,
        "eval-lot4-hdr",
        "1",
        "POLICY_ALLOW",
        "ok",
        None,
        Vec::new(),
        CANARY_HMAC_KEY.as_bytes(),
    ));
    let _ = adapter_2s
        .evaluate_action(&sample_broker_eval_request(800))
        .await?;
    assert_eq!(
        server
            .last_captured()
            .headers
            .get("x-unleash-timeout-ms")
            .map(String::as_str),
        Some("2000")
    );

    let rid_rev = id_cursor.new_uuid().to_string();
    let mut rev_resp = WireRevocationResponse {
        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
        request_id: rid_rev,
        revocation_id: String::from("rev-lot4-hdr"),
        remote_ref: String::from("aig-rev-lot4-hdr"),
        status: String::from("revoked"),
        subject_kind: String::from("agent"),
        subject_key: TypedSubjectRef::Agent(AgentId::from_u128(1)).canonical_key(),
        scope: String::from("global"),
        project_id: None,
        reason: String::from("hdr test"),
        revision: 1,
        revoked_at_ms: 1_767_225_601_000,
        audit_ref: String::from("audit:default:seq:10"),
        audit: None,
        signature_sha256: None,
    };
    rev_resp.sign_hmac(CANARY_HMAC_KEY.as_bytes())?;
    server.push_json(&serde_json::to_string(&rev_resp)?);
    let _ = adapter_2s
        .revoke_subject(&GuardSubjectActionRequest {
            subject_key: TypedSubjectRef::Agent(AgentId::from_u128(1)).canonical_key(),
            project_id: None,
            reason: String::from("hdr test"),
            revision: Revision::new(1),
            actor_id: Some(String::from("admin")),
            revocation_id: Some(String::from("rev-lot4-hdr")),
        })
        .await?;
    assert_eq!(
        server
            .last_captured()
            .headers
            .get("x-unleash-timeout-ms")
            .map(String::as_str),
        Some("2000")
    );

    let _rid_sum = id_cursor.new_uuid();
    let mut sum_resp = WirePolicySummaryResponse {
        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
        policy_version: String::from("1"),
        policy_revision: 1,
        policy_digest: format!("sha256:{}", "a".repeat(64)),
        profile: String::from("strict"),
        remote_write_supported: false,
        external_admin_url: None,
        summary: String::from("ok"),
        jev_enabled: false,
        active_revocations_count: 0,
        checked_at_ms: 1_767_225_602_000,
        signature_sha256: None,
    };
    sum_resp.sign_hmac(CANARY_HMAC_KEY.as_bytes())?;
    server.push_json(&serde_json::to_string(&sum_resp)?);
    let _ = adapter_2s.read_policy_summary(None).await?;
    assert_eq!(
        server
            .last_captured()
            .headers
            .get("x-unleash-timeout-ms")
            .map(String::as_str),
        Some("2000")
    );

    let _rid_audit = id_cursor.new_uuid();
    let mut audit_resp = WireAuditReferenceResponse {
        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
        audit_id: String::from("audit:default:seq:10"),
        kind: String::from("revocation"),
        status: String::from("committed"),
        observed_at_ms: 1_767_225_603_000,
        audit_seq: 10,
        audit_hash: format!("sha256:{}", "b".repeat(64)),
        request_id: String::from("req-10"),
        evaluation_id: None,
        revocation_id: Some(String::from("rev-lot4-hdr")),
        request_hash: format!("sha256:{}", "c".repeat(64)),
        decision: None,
        reason_code: None,
        policy_version: None,
        expires_at_ms: None,
        signature_sha256: None,
    };
    audit_resp.sign_hmac(CANARY_HMAC_KEY.as_bytes())?;
    server.push_json(&serde_json::to_string(&audit_resp)?);
    let dref = GuardDecisionRef::new("audit:default:seq:10")?;
    let _ = adapter_2s
        .read_audit_reference(ActionId::from_u128(801), Some(&dref))
        .await?;
    assert_eq!(
        server
            .last_captured()
            .headers
            .get("x-unleash-timeout-ms")
            .map(String::as_str),
        Some("2000")
    );

    // 2. Bornes exactes 100 ms et 60 000 ms émises telles quelles.
    for (ms, expected) in [(100_u64, "100"), (60_000_u64, "60000")] {
        let adapter_bound =
            build_loopback_adapter(&server.base_url(), Duration::from_millis(ms), 65_536);
        server.push_json(&sign_raw_health_payload(
            DEFAULT_CONTRACT_VERSION,
            WireHealthStatus::Healthy,
            GUARD_PORT_PROTOCOL_VERSION,
            "1",
            1_767_225_600_000,
            CANARY_HMAC_KEY.as_bytes(),
        ));
        let _ = adapter_bound.check_health().await?;
        assert_eq!(
            server
                .last_captured()
                .headers
                .get("x-unleash-timeout-ms")
                .map(String::as_str),
            Some(expected)
        );
    }

    // 3. Sous la borne 100 ms (50 ms) : en-tête omis pour ne pas déclencher 400 INVALID_DEADLINE.
    let adapter_50ms =
        build_loopback_adapter(&server.base_url(), Duration::from_millis(50), 65_536);
    server.push_json(&sign_raw_health_payload(
        DEFAULT_CONTRACT_VERSION,
        WireHealthStatus::Healthy,
        GUARD_PORT_PROTOCOL_VERSION,
        "1",
        1_767_225_600_000,
        CANARY_HMAC_KEY.as_bytes(),
    ));
    let _ = adapter_50ms.check_health().await?;
    assert!(
        !server
            .last_captured()
            .headers
            .contains_key("x-unleash-timeout-ms")
    );

    Ok(())
}
