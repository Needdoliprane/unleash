// SPDX-License-Identifier: Apache-2.0
//! ADR-25 Lot 2 — Contract tests for `GuardPort v1.1 (approval_v1)` wire alignment
//! and Pod 1 -> Checkpoint -> Pod 2 replay with `ApprovalResolutionV1_1`.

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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use secrecy::SecretString;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use unleash_action_broker::{
    ActionBroker, ActionBrokerError, ActionIntent, ActionProvenance, ActionSubject,
    ApprovalDecision, AuthorityLayer, BrokerConfig, CallerIdentity, ConfigureGuardCommand,
    EffectsClass, ExecutorKind, GUARD_PORT_PROTOCOL_VERSION, GuardApprovalResolution,
    GuardEvaluateRequest as BrokerGuardEvaluateRequest, GuardEvaluationResponse,
    GuardMappingProfile, GuardMode, GuardPort, GuardPortError, GuardSubjectSnapshot,
    IsolationCapability, IsolationMode, IsolationRequirements, LocalAuthorityFallbackPolicy,
    NONE_ACCEPTED_PROFILE_ID, NegotiateCapabilitiesRequest, NormalizedResourceRef, RoleVersionRef,
    ScopeKind, SkillVersionRef, SubjectKind, compute_effective_authority,
};
use unleash_domain::{
    ActionId, ActorId, AgentId, AttemptId, AuthorityGeneration, AuthorizationEvaluationId,
    DaemonEpoch, DataLocality, Fence, IdGeneratorPort as _, InvocationId, LineageFence, MissionId,
    ModelPolicy, ProjectId, ReconcileStrategy, Revision, Sha256Digest, TimestampMs,
};
use unleash_guard_adapter::wire::{
    GUARD_EVALUATE_RESPONSE_HMAC_DOMAIN, GUARD_EVALUATE_RESPONSE_V1_1_HMAC_DOMAIN,
    GuardEvaluateRequestV1_1, GuardEvaluateResponse, GuardEvaluateResponseV1_1,
    GuardHealthResponse, ReasonEntryV1_1, WireCapabilitiesResponse, WireGuardDecision,
    WireGuardErrorDetail, WireGuardErrorResponse, WireHealthStatus,
};
use unleash_guard_adapter::{
    APPROVAL_V1_PROFILE_ID, CONTRACT_VERSION_V1_1, DEFAULT_CONTRACT_VERSION, GuardAdapterConfig,
    HttpGuardAdapter,
};
use unleash_testkit::{
    BrokerExecutionSpy, DeterministicIdGenerator, ManualClock, ManualClockTimer,
    TestIsolationProbe, local_test_dir,
};

type TestResult = Result<(), Box<dyn Error>>;

const TEST_HMAC_KEY: &str = "adr25-guard-v1-1-hmac-key-0123456789abcdef";
const TEST_BEARER_TOKEN: &str = "adr25-guard-v1-1-runner-bearer-token";

#[derive(Debug, Clone)]
struct CapturedRequest {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

struct LoopbackGuardV11Server {
    addr: SocketAddr,
    captured: Arc<Mutex<Vec<CapturedRequest>>>,
    queue: Arc<Mutex<VecDeque<(String, String)>>>,
    request_count: Arc<AtomicUsize>,
    shutdown: Arc<Notify>,
}

impl LoopbackGuardV11Server {
    async fn start() -> Result<Self, Box<dyn Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let captured = Arc::new(Mutex::new(Vec::new()));
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let request_count = Arc::new(AtomicUsize::new(0));
        let shutdown = Arc::new(Notify::new());

        let cap_c = Arc::clone(&captured);
        let q_c = Arc::clone(&queue);
        let cnt_c = Arc::clone(&request_count);
        let shut_c = Arc::clone(&shutdown);

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = shut_c.notified() => break,
                    accepted = listener.accept() => {
                        let Ok((mut stream, _)) = accepted else {
                            break;
                        };
                        cnt_c.fetch_add(1, Ordering::SeqCst);
                        let cap_r = Arc::clone(&cap_c);
                        let q_r = Arc::clone(&q_c);
                        tokio::spawn(async move {
                            let mut raw = Vec::new();
                            let mut buf = [0_u8; 4096];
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
                                let req_line = lines.next().unwrap_or("");
                                let mut parts = req_line.split_whitespace();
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
                                cap_r.lock().unwrap().push(CapturedRequest {
                                    method,
                                    path,
                                    headers,
                                    body,
                                });
                            }

                            let (status, body) = q_r
                                .lock()
                                .unwrap()
                                .pop_front()
                                .unwrap_or_else(|| {
                                    (String::from("500 Internal Server Error"), String::from(r#"{"error":"empty"}"#))
                                });
                            let resp = format!(
                                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                            let _ = stream.shutdown().await;
                        });
                    }
                }
            }
        });

        Ok(Self {
            addr,
            captured,
            queue,
            request_count,
            shutdown,
        })
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn push_ok(&self, body: String) {
        self.queue
            .lock()
            .unwrap()
            .push_back((String::from("200 OK"), body));
    }

    fn push_status(&self, status: &str, body: String) {
        self.queue
            .lock()
            .unwrap()
            .push_back((status.to_owned(), body));
    }

    fn last_captured(&self) -> CapturedRequest {
        self.captured.lock().unwrap().last().cloned().unwrap()
    }

    fn count(&self) -> usize {
        self.request_count.load(Ordering::SeqCst)
    }
}

impl Drop for LoopbackGuardV11Server {
    fn drop(&mut self) {
        self.shutdown.notify_waiters();
    }
}

fn signed_capabilities_v1_1(supports_remote_approval: bool) -> String {
    let mut caps = WireCapabilitiesResponse {
        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
        protocol_version: String::from(GUARD_PORT_PROTOCOL_VERSION),
        contract_versions: vec![
            String::from(DEFAULT_CONTRACT_VERSION),
            String::from(CONTRACT_VERSION_V1_1),
        ],
        mapping_profiles: vec![
            String::from(NONE_ACCEPTED_PROFILE_ID),
            String::from(APPROVAL_V1_PROFILE_ID),
        ],
        default_mapping_profile: String::from(NONE_ACCEPTED_PROFILE_ID),
        supports_revocation: true,
        supports_suspend_resume: false,
        supports_execute_authorized_action: false,
        supports_remote_approval,
        supports_remote_policy_write: false,
        supports_policy_summary: true,
        supports_audit_reference: true,
        supported_obligations: Vec::new(),
        supported_effect_classes: vec![
            String::from("local_write"),
            String::from("process_exec"),
            String::from("network_egress"),
        ],
        max_timeout_ms: 60_000,
        recommended_timeout_ms: 5_000,
        checked_at_ms: 1_767_225_600_000,
        signature_sha256: None,
    };
    caps.sign_hmac(TEST_HMAC_KEY.as_bytes()).unwrap();
    serde_json::to_string(&caps).unwrap()
}

fn signed_health_v1() -> String {
    let mut health = GuardHealthResponse {
        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
        status: WireHealthStatus::Healthy,
        contract_version: String::from(DEFAULT_CONTRACT_VERSION),
        policy_version: String::from("12"),
        checked_at_ms: 1_767_225_600_000,
        signature_sha256: None,
    };
    health.sign_hmac(TEST_HMAC_KEY.as_bytes()).unwrap();
    serde_json::to_string(&health).unwrap()
}

fn signed_eval_v1_require_approval(request_id: &str, eval_id: &str) -> String {
    let mut resp = GuardEvaluateResponse {
        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
        request_id: request_id.to_owned(),
        decision: WireGuardDecision::RequireApproval,
        evaluation_id: eval_id.to_owned(),
        policy_version: String::from("12"),
        reason_code: String::from("POLICY_APPROVAL_REQUIRED"),
        reason_message: String::from("Approbation requise"),
        expires_at_ms: Some(1_767_225_900_000),
        constraints: Vec::new(),
        signature_sha256: None,
    };
    resp.sign_hmac(TEST_HMAC_KEY.as_bytes()).unwrap();
    serde_json::to_string(&resp).unwrap()
}

#[expect(
    clippy::too_many_arguments,
    reason = "Test helper constructing signed v1.1 evaluate responses"
)]
fn signed_eval_v1_1(
    request_id: &str,
    auth_eval_id: &str,
    decision: WireGuardDecision,
    guard_evaluation_id: &str,
    reason_code: &str,
    reason_message: &str,
    audit_ref: &str,
    expires_at_ms: Option<i64>,
) -> String {
    let mut resp = GuardEvaluateResponseV1_1 {
        schema_version: String::from(CONTRACT_VERSION_V1_1),
        request_id: request_id.to_owned(),
        authorization_evaluation_id: auth_eval_id.to_owned(),
        decision,
        evaluation_id: guard_evaluation_id.to_owned(),
        policy_version: String::from("12"),
        policy_revision: 12,
        reason_code: reason_code.to_owned(),
        reason_message: reason_message.to_owned(),
        reasons: vec![ReasonEntryV1_1 {
            code: reason_code.to_owned(),
            message: reason_message.to_owned(),
            source: String::from("policy"),
        }],
        expires_at_ms,
        constraints: Vec::new(),
        audit_ref: audit_ref.to_owned(),
        request_hash: format!("sha256:{}", "a".repeat(64)),
        signature_sha256: None,
    };
    resp.sign_hmac(TEST_HMAC_KEY.as_bytes()).unwrap();
    serde_json::to_string(&resp).unwrap()
}

fn sample_invocation_broker_request(seed: u128) -> BrokerGuardEvaluateRequest {
    BrokerGuardEvaluateRequest {
        evaluation_id: AuthorizationEvaluationId::from_u128(seed + 1),
        previous_evaluation_id: None,
        action_id: ActionId::from_u128(seed + 2),
        subject: GuardSubjectSnapshot {
            kind: SubjectKind::Invocation,
            principal_id: ActorId::new("alice").unwrap(),
            cause_ref: String::from("invocation:0193a8c0-0001-7000-8000-000000000010"),
            invocation_id: Some(InvocationId::from_u128(seed + 10)),
            attempt_id: Some(AttemptId::from_u128(seed + 11)),
            replay_worker_id: None,
            agent_id: Some(AgentId::from_u128(seed + 12)),
            role_version: Some(RoleVersionRef {
                role_id: String::from("reviewer"),
                version: 2,
            }),
            skill_version: Some(SkillVersionRef {
                skill_id: String::from("git-diff"),
                version: 1,
            }),
            mission_id: Some(MissionId::from_u128(seed + 13)),
        },
        project_id: Some(ProjectId::from_u128(seed + 20)),
        scope_revision: Revision::new(3),
        verb: String::from("network.egress"),
        resource_refs: vec![String::from("net:api.external.example:443")],
        payload_digest: Sha256Digest::from_bytes(b"{\"url\":\"https://api.external.example/v1\"}"),
        effects_class: EffectsClass::NetworkEgress,
        policy_revision: Revision::new(12),
        action_deadline: TimestampMs::new(1_767_225_900_000),
        isolation_requirements: IsolationRequirements {
            mode: IsolationMode::Strict,
            require_process_confinement: true,
            required_capabilities: BTreeSet::from([
                IsolationCapability::CleanEnvironment,
                IsolationCapability::NetworkEgressProxyOnly,
            ]),
        },
        approval_resolution: None,
        data_workspace_id: None,
        data_workspace_slug: None,
    }
}

fn approval_v1_profile() -> GuardMappingProfile {
    GuardMappingProfile::Qualified {
        profile_id: String::from(APPROVAL_V1_PROFILE_ID),
        version: 1,
        supported_obligations: BTreeSet::new(),
        supports_remote_approval: true,
    }
}

#[tokio::test]
async fn t_adr25_lot2_1_default_none_accepted_refuses_require_approval_fail_closed() -> TestResult {
    let server = LoopbackGuardV11Server::start().await?;
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let ids = Arc::new(DeterministicIdGenerator::new(10_001));
    let dir = local_test_dir("adr25-guard-default")?;
    let fence = LineageFence::new(
        AuthorityGeneration::from_u128(1),
        DaemonEpoch::INITIAL,
        Fence::new(1),
    );
    let project_id = ProjectId::from_u128(99);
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
            allowed_roots: Some(vec![dir.path().to_path_buf()]),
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

    // Default config: NO preferred_contract_version, NO allow_approval_v1, NoneAccepted.
    let adapter_ids = Arc::new(DeterministicIdGenerator::new(20_001));
    let adapter = Arc::new(
        HttpGuardAdapter::new(
            GuardAdapterConfig::builder(server.base_url())
                .allow_loopback_http(true)
                .bearer_token(SecretString::from(TEST_BEARER_TOKEN.to_owned()))
                .hmac_key(SecretString::from(TEST_HMAC_KEY.to_owned()))
                .build()?,
        )?
        .with_clock(clock.clone())
        .with_id_generator(adapter_ids),
    );
    assert_eq!(
        adapter.active_eval_contract_version(),
        DEFAULT_CONTRACT_VERSION
    );

    let id_probe = DeterministicIdGenerator::new(20_001);
    let _caps_rid = id_probe.new_uuid();
    let _health_rid = id_probe.new_uuid();
    let eval_rid = id_probe.new_uuid().to_string();

    // Even when server advertises v1.1 + approval_v1, default config stays on v1 + none_accepted.
    server.push_ok(signed_capabilities_v1_1(true));
    server.push_ok(signed_health_v1());
    server.push_ok(signed_eval_v1_require_approval(&eval_rid, "eval-p1-v1"));

    let admin = CallerIdentity::admin(ActorId::new("admin")?);
    broker
        .configure_guard(
            &admin,
            ConfigureGuardCommand {
                endpoint: Some(format!("https://127.0.0.1:{}", server.addr.port())),
                guard_mode: Some(GuardMode::GuardRequired),
                mapping_profile: None,
                ..ConfigureGuardCommand::default()
            },
            Some(adapter.clone()),
        )
        .await?;

    assert_eq!(
        adapter.active_eval_contract_version(),
        DEFAULT_CONTRACT_VERSION
    );

    let intent = ActionIntent {
        action_id: ids.new_action_id(),
        subject: ActionSubject::new_control_plane(ActorId::new("alice")?, String::from("cmd:1"))?,
        project_id: Some(project_id),
        verb: String::from("fs.write"),
        resource_refs: vec![NormalizedResourceRef::Path(dir.path().join("a.txt"))],
        payload_digest: ActionIntent::compute_payload_digest(&serde_json::json!({"p": "a.txt"}))?,
        reconcile_strategy: ReconcileStrategy::LocalCompareAndSet,
        effects_class: EffectsClass::LocalWrite,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: fence,
        action_deadline: TimestampMs::new(1_767_225_900_000),
        isolation_requirements: IsolationRequirements::standard_unconfined(),
        secret_refs: Vec::new(),
        provenance: ActionProvenance::EngineInternal,
    };

    let err = broker
        .authorize_action(intent, &authority)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ActionBrokerError::GuardApprovalUnsupported { .. }
    ));
    let captured = server.last_captured();
    assert_eq!(captured.method, "POST");
    assert_eq!(captured.path, "/v1/evaluate");
    assert_eq!(
        captured
            .headers
            .get("x-unleash-guard-contract")
            .map(String::as_str),
        Some(DEFAULT_CONTRACT_VERSION)
    );
    let body_val: serde_json::Value = serde_json::from_slice(&captured.body)?;
    assert_eq!(
        body_val
            .get("schema_version")
            .and_then(serde_json::Value::as_str),
        Some(DEFAULT_CONTRACT_VERSION)
    );

    Ok(())
}

#[tokio::test]
async fn t_adr25_lot2_2_3_negotiated_v1_1_pod1_require_approval_then_fresh_pod2_replay_allow()
-> TestResult {
    let server = LoopbackGuardV11Server::start().await?;
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));

    // --- POD 1 ---
    let pod1_ids = Arc::new(DeterministicIdGenerator::new(30_001));
    let pod1_cfg = GuardAdapterConfig::builder(server.base_url())
        .allow_loopback_http(true)
        .preferred_contract_version(CONTRACT_VERSION_V1_1)
        .allow_approval_v1(true)
        .mapping_profile(approval_v1_profile())
        .bearer_token(SecretString::from(TEST_BEARER_TOKEN.to_owned()))
        .hmac_key(SecretString::from(TEST_HMAC_KEY.to_owned()))
        .build()?;
    let pod1_adapter = HttpGuardAdapter::new(pod1_cfg)?
        .with_clock(clock.clone())
        .with_id_generator(pod1_ids);

    let pod1_probe = DeterministicIdGenerator::new(30_001);
    let _p1_caps_rid = pod1_probe.new_uuid();
    let p1_eval_rid = pod1_probe.new_uuid().to_string();

    server.push_ok(signed_capabilities_v1_1(true));
    let caps = pod1_adapter
        .negotiate_capabilities(NegotiateCapabilitiesRequest {
            supported_protocol_versions: vec![String::from(GUARD_PORT_PROTOCOL_VERSION)],
            requested_mapping_profile: approval_v1_profile(),
            requested_executor: ExecutorKind::Unleash,
        })
        .await?;
    assert!(caps.supports_remote_approval);
    assert_eq!(
        pod1_adapter.active_eval_contract_version(),
        CONTRACT_VERSION_V1_1
    );

    // Phase 1 evaluate on Pod 1 -> RequireApproval with verbatim AI-Guard evaluation_id + audit_ref
    let phase1_req = sample_invocation_broker_request(500);
    let aig_phase1_eval_id = "aig-eval-phase1-verbatim-0001";
    let expected_audit_ref = "audit:tenant-demo:seq:42";
    server.push_ok(signed_eval_v1_1(
        &p1_eval_rid,
        &phase1_req.evaluation_id.to_string(),
        WireGuardDecision::RequireApproval,
        aig_phase1_eval_id,
        "POLICY_APPROVAL_REQUIRED",
        "External network egress requires operator approval",
        expected_audit_ref,
        Some(1_767_225_900_000),
    ));

    let phase1_outcome = pod1_adapter.evaluate_action(&phase1_req).await?;
    let GuardEvaluationResponse::RequireApproval {
        decision_ref,
        reason,
        ..
    } = phase1_outcome
    else {
        panic!("expected RequireApproval");
    };
    assert_eq!(decision_ref.as_str(), aig_phase1_eval_id);
    assert_eq!(reason, "External network egress requires operator approval");
    assert_eq!(
        pod1_adapter
            .latest_audit_ref_for_evaluation(aig_phase1_eval_id)
            .as_deref(),
        Some(expected_audit_ref)
    );

    // Inspect exact wire request emitted on Pod 1: v1.1 header + structured GuardEvaluateRequestV1_1
    let p1_wire_captured = server.last_captured();
    assert_eq!(
        p1_wire_captured
            .headers
            .get("x-unleash-guard-contract")
            .map(String::as_str),
        Some(CONTRACT_VERSION_V1_1)
    );
    let parsed_p1_wire: GuardEvaluateRequestV1_1 =
        unleash_protocol::from_json_str_strict(std::str::from_utf8(&p1_wire_captured.body)?)?;
    assert_eq!(parsed_p1_wire.schema_version, CONTRACT_VERSION_V1_1);
    assert_eq!(
        parsed_p1_wire.authorization_evaluation_id,
        phase1_req.evaluation_id.to_string()
    );
    assert_eq!(parsed_p1_wire.verb, "network.egress");
    assert_eq!(parsed_p1_wire.resource_count, 1);
    assert_eq!(
        parsed_p1_wire.resources,
        vec![String::from("net:api.external.example:443")]
    );
    assert_eq!(parsed_p1_wire.subject.kind, "invocation");
    assert_eq!(parsed_p1_wire.subject.principal_id, "alice");
    assert_eq!(parsed_p1_wire.subject.role_id.as_deref(), Some("reviewer"));
    assert_eq!(parsed_p1_wire.subject.role_version, Some(2));
    // Subject keys MUST NOT be duplicated in attributes
    for forbidden_attr in [
        "subject",
        "subject_kind",
        "canonical_key",
        "principal_id",
        "cause_ref",
        "invocation_id",
        "attempt_id",
        "replay_worker_id",
        "agent_id",
        "mission_id",
        "role_id",
        "role_version",
    ] {
        assert!(
            !parsed_p1_wire.attributes.contains_key(forbidden_attr),
            "subject key {forbidden_attr} must not be duplicated in v1.1 attributes"
        );
    }
    // skill_id/skill_version stay in attributes
    assert_eq!(
        parsed_p1_wire
            .attributes
            .get("skill_id")
            .map(String::as_str),
        Some("git-diff")
    );
    assert_eq!(
        parsed_p1_wire
            .attributes
            .get("skill_version")
            .map(String::as_str),
        Some("1")
    );
    assert!(parsed_p1_wire.approval_resolution.is_none());

    // Simulate Pod 1 terminating and releasing all resources!
    drop(pod1_adapter);

    // --- POD 2 (brand-new HttpGuardAdapter instance!) ---
    let pod2_ids = Arc::new(DeterministicIdGenerator::new(40_001));
    let pod2_cfg = GuardAdapterConfig::builder(server.base_url())
        .allow_loopback_http(true)
        .preferred_contract_version(CONTRACT_VERSION_V1_1)
        .allow_approval_v1(true)
        .mapping_profile(approval_v1_profile())
        .bearer_token(SecretString::from(TEST_BEARER_TOKEN.to_owned()))
        .hmac_key(SecretString::from(TEST_HMAC_KEY.to_owned()))
        .build()?;
    let pod2_adapter = HttpGuardAdapter::new(pod2_cfg)?
        .with_clock(clock.clone())
        .with_id_generator(pod2_ids);

    let pod2_probe = DeterministicIdGenerator::new(40_001);
    let _p2_caps_rid = pod2_probe.new_uuid();
    let p2_eval_rid = pod2_probe.new_uuid().to_string();

    server.push_ok(signed_capabilities_v1_1(true));
    let _ = pod2_adapter
        .negotiate_capabilities(NegotiateCapabilitiesRequest {
            supported_protocol_versions: vec![String::from(GUARD_PORT_PROTOCOL_VERSION)],
            requested_mapping_profile: approval_v1_profile(),
            requested_executor: ExecutorKind::Unleash,
        })
        .await?;
    assert_eq!(
        pod2_adapter.active_eval_contract_version(),
        CONTRACT_VERSION_V1_1
    );

    let mut phase2_req = sample_invocation_broker_request(500);
    // Pod 2 gets a new evaluation_id for the Phase 2 evaluation attempt, while referencing Phase 1!
    phase2_req.evaluation_id = AuthorizationEvaluationId::from_u128(9_999);
    phase2_req.previous_evaluation_id = Some(decision_ref.as_str().to_owned());
    phase2_req.approval_resolution = Some(GuardApprovalResolution {
        previous_evaluation_id: decision_ref.as_str().to_owned(),
        approval_id: String::from("c15-approval-receipt-777"),
        decision: ApprovalDecision::Approve,
        actor_id: ActorId::new("operator:louis")?,
        decided_at_ms: TimestampMs::new(1_767_225_610_000),
        note: Some(String::from("Approved in Hector console")),
        approval_digest: Sha256Digest::from_bytes(b"canonical-approval-receipt-777"),
    });

    server.push_ok(signed_eval_v1_1(
        &p2_eval_rid,
        &phase2_req.evaluation_id.to_string(),
        WireGuardDecision::Allow,
        "aig-eval-phase2-allow-0002",
        "APPROVAL_GRANTED",
        "Approbation opérateur validée",
        "audit:tenant-demo:seq:43",
        Some(1_767_225_700_000),
    ));

    let phase2_outcome = pod2_adapter.evaluate_action(&phase2_req).await?;
    match phase2_outcome {
        GuardEvaluationResponse::Allow {
            decision_ref: dref,
            constraints,
            expiry,
        } => {
            assert_eq!(dref.as_str(), "aig-eval-phase2-allow-0002");
            assert!(constraints.is_empty());
            assert_eq!(expiry, Some(TimestampMs::new(1_767_225_700_000)));
        }
        other => panic!("expected Allow on Pod 2 Phase 2 replay, got {other:?}"),
    }

    let p2_wire_captured = server.last_captured();
    assert_eq!(
        p2_wire_captured
            .headers
            .get("x-unleash-guard-contract")
            .map(String::as_str),
        Some(CONTRACT_VERSION_V1_1)
    );
    let parsed_p2_wire: GuardEvaluateRequestV1_1 =
        unleash_protocol::from_json_str_strict(std::str::from_utf8(&p2_wire_captured.body)?)?;
    let res = parsed_p2_wire
        .approval_resolution
        .expect("approval_resolution required");
    assert_eq!(res.previous_evaluation_id, aig_phase1_eval_id);
    assert_eq!(res.approval_id, "c15-approval-receipt-777");
    assert_eq!(res.decision, "approved");
    assert_eq!(res.actor_id, "operator:louis");
    assert_eq!(res.decided_at_ms, 1_767_225_610_000);
    assert_eq!(res.note.as_deref(), Some("Approved in Hector console"));
    assert_eq!(parsed_p2_wire.intent_digest, parsed_p1_wire.intent_digest);
    assert_eq!(parsed_p2_wire.policy_digest, parsed_p1_wire.policy_digest);
    assert_eq!(parsed_p2_wire.subject, parsed_p1_wire.subject);
    assert_eq!(
        parsed_p2_wire.isolation_requirements,
        parsed_p1_wire.isolation_requirements
    );

    Ok(())
}

#[tokio::test]
async fn t_adr25_lot2_4_5_6_conflict_409_revoked_and_bad_hmac_or_schema_rejected_fail_closed()
-> TestResult {
    let server = LoopbackGuardV11Server::start().await?;
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let ids = Arc::new(DeterministicIdGenerator::new(50_001));
    let cfg = GuardAdapterConfig::builder(server.base_url())
        .allow_loopback_http(true)
        .preferred_contract_version(CONTRACT_VERSION_V1_1)
        .allow_approval_v1(true)
        .mapping_profile(approval_v1_profile())
        .bearer_token(SecretString::from(TEST_BEARER_TOKEN.to_owned()))
        .hmac_key(SecretString::from(TEST_HMAC_KEY.to_owned()))
        .build()?;
    let adapter = HttpGuardAdapter::new(cfg)?
        .with_clock(clock.clone())
        .with_id_generator(ids);

    let probe = DeterministicIdGenerator::new(50_001);
    let _caps_rid = probe.new_uuid();
    server.push_ok(signed_capabilities_v1_1(true));
    let _ = adapter
        .negotiate_capabilities(NegotiateCapabilitiesRequest {
            supported_protocol_versions: vec![String::from(GUARD_PORT_PROTOCOL_VERSION)],
            requested_mapping_profile: approval_v1_profile(),
            requested_executor: ExecutorKind::Unleash,
        })
        .await?;

    // Test 4: Tampered intent_digest / 409 APPROVAL_STATE_CONFLICT -> Conflict (0 retries)
    let _rid_conflict = probe.new_uuid().to_string();
    let mut req_conflict = sample_invocation_broker_request(600);
    req_conflict.previous_evaluation_id = Some(String::from("aig-phase1-999"));
    req_conflict.approval_resolution = Some(GuardApprovalResolution {
        previous_evaluation_id: String::from("aig-phase1-999"),
        approval_id: String::from("app-999"),
        decision: ApprovalDecision::Approve,
        actor_id: ActorId::new("operator:louis")?,
        decided_at_ms: TimestampMs::new(1_767_225_610_000),
        note: None,
        approval_digest: Sha256Digest::from_bytes(b"app-999"),
    });
    let err_409_body = serde_json::to_string(&WireGuardErrorResponse {
        schema_version: String::from(CONTRACT_VERSION_V1_1),
        error: WireGuardErrorDetail {
            code: String::from("APPROVAL_STATE_CONFLICT"),
            message: String::from("Dérive détectée entre phase 1 et phase 2"),
            retryable: false,
            retry_after_s: None,
            request_id: None,
            audit_ref: Some(String::from("audit:tenant-demo:seq:44")),
            existing_request_hash: None,
        },
    })?;
    let count_before_409 = server.count();
    server.push_status("409 Conflict", err_409_body);
    let err_409 = adapter.evaluate_action(&req_conflict).await.unwrap_err();
    assert!(matches!(
        err_409,
        GuardPortError::Conflict { ref code, .. } if code == "APPROVAL_STATE_CONFLICT"
    ));
    assert_eq!(server.count() - count_before_409, 1);

    // Test 5a: Active revocation via 200 Deny(SUBJECT_REVOKED)
    let rid_rev = probe.new_uuid().to_string();
    let req_rev = sample_invocation_broker_request(601);
    server.push_ok(signed_eval_v1_1(
        &rid_rev,
        &req_rev.evaluation_id.to_string(),
        WireGuardDecision::Deny,
        "aig-eval-revoked-1",
        "SUBJECT_REVOKED",
        "Subject revoked durably.",
        "audit:tenant-demo:seq:45",
        None,
    ));
    let out_rev = adapter.evaluate_action(&req_rev).await?;
    assert!(matches!(
        out_rev,
        GuardEvaluationResponse::Deny { ref reason_code, .. } if reason_code == "SUBJECT_REVOKED"
    ));

    // Test 5b: Active revocation via error response SUBJECT_REVOKED -> non-retryable Conflict
    let _rid_rev_err = probe.new_uuid().to_string();
    let err_rev_body = serde_json::to_string(&WireGuardErrorResponse {
        schema_version: String::from(CONTRACT_VERSION_V1_1),
        error: WireGuardErrorDetail {
            code: String::from("SUBJECT_REVOKED"),
            message: String::from("Sujet révoqué"),
            retryable: false,
            retry_after_s: None,
            request_id: None,
            audit_ref: None,
            existing_request_hash: None,
        },
    })?;
    let count_before_rev = server.count();
    server.push_status("403 Forbidden", err_rev_body);
    let err_rev = adapter.evaluate_action(&req_rev).await.unwrap_err();
    assert!(matches!(
        err_rev,
        GuardPortError::Conflict { ref code, .. } if code == "SUBJECT_REVOKED"
    ));
    assert_eq!(server.count() - count_before_rev, 1);

    // Test 6a: Bad v1.1 HMAC signature -> Unauthorized fail-closed (even if schema_version also mismatches!)
    let rid_bad_hmac = probe.new_uuid().to_string();
    let req_bad = sample_invocation_broker_request(602);
    let mut bad_hmac_resp: GuardEvaluateResponseV1_1 = serde_json::from_str(&signed_eval_v1_1(
        &rid_bad_hmac,
        &req_bad.evaluation_id.to_string(),
        WireGuardDecision::Allow,
        "aig-eval-bad-hmac",
        "POLICY_ALLOW",
        "ok",
        "audit:tenant-demo:seq:46",
        Some(1_767_225_700_000),
    ))?;
    // Sign with v1 domain instead of v1_1 domain -> MUST be rejected!
    let wrong_domain_sig = unleash_guard_adapter::wire::hmac_sha256_hex_with_domain(
        TEST_HMAC_KEY.as_bytes(),
        GUARD_EVALUATE_RESPONSE_HMAC_DOMAIN,
        &bad_hmac_resp.canonical_signing_bytes()?,
    )?;
    assert_ne!(
        GUARD_EVALUATE_RESPONSE_V1_1_HMAC_DOMAIN,
        GUARD_EVALUATE_RESPONSE_HMAC_DOMAIN
    );
    bad_hmac_resp.signature_sha256 = Some(wrong_domain_sig);
    server.push_ok(serde_json::to_string(&bad_hmac_resp)?);
    let err_hmac = adapter.evaluate_action(&req_bad).await.unwrap_err();
    assert!(matches!(err_hmac, GuardPortError::Unauthorized { .. }));

    // Test 6b: Valid HMAC under v1.1 domain, but wrong schema_version -> IncompatibleProtocol
    let rid_bad_schema = probe.new_uuid().to_string();
    let mut bad_schema_resp: GuardEvaluateResponseV1_1 = serde_json::from_str(&signed_eval_v1_1(
        &rid_bad_schema,
        &req_bad.evaluation_id.to_string(),
        WireGuardDecision::Allow,
        "aig-eval-bad-schema",
        "POLICY_ALLOW",
        "ok",
        "audit:tenant-demo:seq:47",
        Some(1_767_225_700_000),
    ))?;
    bad_schema_resp.schema_version = String::from(DEFAULT_CONTRACT_VERSION);
    bad_schema_resp.sign_hmac(TEST_HMAC_KEY.as_bytes())?;
    server.push_ok(serde_json::to_string(&bad_schema_resp)?);
    let err_schema = adapter.evaluate_action(&req_bad).await.unwrap_err();
    assert!(matches!(
        err_schema,
        GuardPortError::IncompatibleProtocol { .. }
    ));

    Ok(())
}

#[tokio::test]
async fn t_adr25_sec01_approval_v1_header_and_signed_correlation_constraint() -> TestResult {
    let server = LoopbackGuardV11Server::start().await?;
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let ids = Arc::new(DeterministicIdGenerator::new(70_001));
    let probe = DeterministicIdGenerator::new(70_001);
    let _caps_rid = probe.new_uuid();
    let p1_rid = probe.new_uuid().to_string();
    let bad_constraint_rid = probe.new_uuid().to_string();

    let cfg = GuardAdapterConfig::builder(server.base_url())
        .allow_loopback_http(true)
        .preferred_contract_version(CONTRACT_VERSION_V1_1)
        .allow_approval_v1(true)
        .mapping_profile(approval_v1_profile())
        .bearer_token(SecretString::from(TEST_BEARER_TOKEN.to_owned()))
        .hmac_key(SecretString::from(TEST_HMAC_KEY.to_owned()))
        .build()?;
    let adapter = HttpGuardAdapter::new(cfg)?
        .with_clock(clock)
        .with_id_generator(ids);

    server.push_ok(signed_capabilities_v1_1(true));
    let _ = adapter
        .negotiate_capabilities(NegotiateCapabilitiesRequest {
            supported_protocol_versions: vec![String::from(GUARD_PORT_PROTOCOL_VERSION)],
            requested_mapping_profile: approval_v1_profile(),
            requested_executor: ExecutorKind::Unleash,
        })
        .await?;

    // Phase 1: real AI-Guard `approval_v1` RequireApproval carries signed `unleash.approval_v1.request`.
    let req = sample_invocation_broker_request(700);
    let eval_id = req.evaluation_id.to_string();
    let expected_digest = format!("sha256:{}", "b".repeat(64));
    let approval_request_id = String::from("apr_0123456789abcdef0123456789abcdef");
    let mut corr_params = std::collections::BTreeMap::new();
    corr_params.insert(
        String::from("profile"),
        String::from(APPROVAL_V1_PROFILE_ID),
    );
    corr_params.insert(
        String::from("approval_request_id"),
        approval_request_id.clone(),
    );
    corr_params.insert(String::from("approval_digest"), expected_digest.clone());
    corr_params.insert(String::from("evaluation_id"), eval_id.clone());
    corr_params.insert(String::from("tenant_id"), String::from("tenant-demo"));
    corr_params.insert(
        String::from("subject_key"),
        format!("invocation:{}", req.subject.invocation_id.unwrap()),
    );
    corr_params.insert(String::from("expires_at_ms"), String::from("1767225900000"));
    let mut resp_with_corr = GuardEvaluateResponseV1_1 {
        schema_version: String::from(CONTRACT_VERSION_V1_1),
        request_id: p1_rid,
        authorization_evaluation_id: eval_id.clone(),
        decision: WireGuardDecision::RequireApproval,
        evaluation_id: eval_id.clone(),
        policy_version: String::from("12"),
        policy_revision: 12,
        reason_code: String::from("POLICY_APPROVAL_REQUIRED"),
        reason_message: String::from("Approbation opérateur requise"),
        reasons: vec![ReasonEntryV1_1 {
            code: String::from("POLICY_APPROVAL_REQUIRED"),
            message: String::from("Approbation opérateur requise"),
            source: String::from("policy"),
        }],
        expires_at_ms: Some(1_767_225_900_000),
        constraints: vec![unleash_action_broker::GuardConstraint {
            constraint_id: approval_request_id,
            kind: String::from("unleash.approval_v1.request"),
            parameters: corr_params,
            contradiction_group: None,
            continuous: false,
        }],
        audit_ref: String::from("audit:tenant-demo:seq:70"),
        request_hash: format!("sha256:{}", "a".repeat(64)),
        signature_sha256: None,
    };
    resp_with_corr.sign_hmac(TEST_HMAC_KEY.as_bytes())?;
    server.push_ok(serde_json::to_string(&resp_with_corr)?);

    let outcome = adapter.evaluate_action(&req).await?;
    assert!(
        matches!(outcome, GuardEvaluationResponse::RequireApproval { .. }),
        "RequireApproval with valid unleash.approval_v1.request constraint must succeed, got {outcome:?}"
    );
    let corr = adapter
        .lookup_approval_correlation(&eval_id)
        .expect("HttpGuardAdapter MUST cache canonical approval_v1 correlation from Phase 1");
    assert_eq!(corr.approval_digest.as_prefixed_str(), expected_digest);
    assert_eq!(
        corr.approval_request_id,
        "apr_0123456789abcdef0123456789abcdef"
    );
    assert_eq!(corr.expires_at_ms, TimestampMs::new(1_767_225_900_000));

    // Wire request MUST explicitly transmit `x-unleash-guard-mapping-profile: unleash.guard_mapping.approval_v1`.
    let captured = server.last_captured();
    assert_eq!(
        captured
            .headers
            .get("x-unleash-guard-mapping-profile")
            .map(String::as_str),
        Some(APPROVAL_V1_PROFILE_ID),
        "HttpGuardAdapter MUST send x-unleash-guard-mapping-profile header to prevent silent NoneAccepted downgrade"
    );

    // Any unknown/tampered constraint on RequireApproval MUST still be rejected fail-closed!
    let mut bad_resp = resp_with_corr;
    bad_resp.request_id = bad_constraint_rid;
    bad_resp.constraints[0].kind = String::from("unleash.unknown.constraint");
    bad_resp.sign_hmac(TEST_HMAC_KEY.as_bytes())?;
    server.push_ok(serde_json::to_string(&bad_resp)?);
    let err = adapter.evaluate_action(&req).await.unwrap_err();
    assert!(
        matches!(err, GuardPortError::MalformedResponse { .. }),
        "unknown constraint on RequireApproval must fail closed as MalformedResponse, got {err:?}"
    );

    Ok(())
}

#[tokio::test]
async fn t_adr25_sec01_broker_propagates_ai_guard_canonical_approval_digest_in_phase2() -> TestResult
{
    let server = LoopbackGuardV11Server::start().await?;
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let ids = Arc::new(DeterministicIdGenerator::new(80_001));
    let dir = local_test_dir("adr25-sec01-broker")?;
    let fence = LineageFence::new(
        AuthorityGeneration::from_u128(1),
        DaemonEpoch::INITIAL,
        Fence::new(1),
    );
    let project_id = ProjectId::from_u128(199);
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
            allowed_roots: Some(vec![dir.path().to_path_buf()]),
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

    let adapter_ids = Arc::new(DeterministicIdGenerator::new(85_001));
    let adapter = Arc::new(
        HttpGuardAdapter::new(
            GuardAdapterConfig::builder(server.base_url())
                .allow_loopback_http(true)
                .preferred_contract_version(CONTRACT_VERSION_V1_1)
                .allow_approval_v1(true)
                .mapping_profile(approval_v1_profile())
                .bearer_token(SecretString::from(TEST_BEARER_TOKEN.to_owned()))
                .hmac_key(SecretString::from(TEST_HMAC_KEY.to_owned()))
                .build()?,
        )?
        .with_clock(clock.clone())
        .with_id_generator(adapter_ids),
    );

    let id_probe = DeterministicIdGenerator::new(85_001);
    let _caps_rid = id_probe.new_uuid();
    let _health_rid = id_probe.new_uuid();
    let p1_rid = id_probe.new_uuid().to_string();
    let p2_rid = id_probe.new_uuid().to_string();

    let broker_probe = DeterministicIdGenerator::new(80_001);
    let p1_broker_eval_id = broker_probe.new_uuid();

    server.push_ok(signed_capabilities_v1_1(true));
    server.push_ok(signed_health_v1());

    let admin = CallerIdentity::admin(ActorId::new("admin")?);
    broker
        .configure_guard(
            &admin,
            ConfigureGuardCommand {
                endpoint: Some(format!("https://127.0.0.1:{}", server.addr.port())),
                guard_mode: Some(GuardMode::GuardRequired),
                mapping_profile: Some(approval_v1_profile()),
                ..ConfigureGuardCommand::default()
            },
            Some(adapter.clone()),
        )
        .await?;

    let target = dir.path().join("approved.txt");
    let action_id = ActionId::from_u128(80_010);
    let payload_digest =
        ActionIntent::compute_payload_digest(&serde_json::json!({"path": "approved.txt"}))?;
    let intent = ActionIntent {
        action_id,
        subject: ActionSubject::new_control_plane(
            ActorId::new("alice")?,
            String::from("cmd:sec01"),
        )?,
        project_id: Some(project_id),
        verb: String::from("fs.write"),
        resource_refs: vec![NormalizedResourceRef::Path(target)],
        payload_digest,
        reconcile_strategy: ReconcileStrategy::LocalCompareAndSet,
        effects_class: EffectsClass::LocalWrite,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: fence,
        action_deadline: TimestampMs::new(1_767_225_900_000),
        isolation_requirements: IsolationRequirements::standard_unconfined(),
        secret_refs: Vec::new(),
        provenance: ActionProvenance::EngineInternal,
    };

    // Predict the exact broker Phase 1 & Phase 2 evaluation UUIDs using a fresh probe matching `ids`.
    let canonical_ai_guard_digest = format!("sha256:{}", "e".repeat(64));
    let p1_eval_id_str = p1_broker_eval_id.to_string();
    let mut corr_params = std::collections::BTreeMap::new();
    corr_params.insert(
        String::from("profile"),
        String::from(APPROVAL_V1_PROFILE_ID),
    );
    corr_params.insert(
        String::from("approval_request_id"),
        String::from("apr_sec01_broker"),
    );
    corr_params.insert(
        String::from("approval_digest"),
        canonical_ai_guard_digest.clone(),
    );
    corr_params.insert(String::from("evaluation_id"), p1_eval_id_str.clone());
    corr_params.insert(String::from("tenant_id"), String::from("tenant-demo"));
    corr_params.insert(
        String::from("subject_key"),
        String::from("control_plane:alice"),
    );
    corr_params.insert(String::from("expires_at_ms"), String::from("1767225900000"));
    let mut p1_resp = GuardEvaluateResponseV1_1 {
        schema_version: String::from(CONTRACT_VERSION_V1_1),
        request_id: p1_rid,
        authorization_evaluation_id: p1_eval_id_str.clone(),
        decision: WireGuardDecision::RequireApproval,
        evaluation_id: String::from("aig-eval-sec01-p1"),
        policy_version: String::from("12"),
        policy_revision: 12,
        reason_code: String::from("POLICY_APPROVAL_REQUIRED"),
        reason_message: String::from("Approbation opérateur requise"),
        reasons: vec![ReasonEntryV1_1 {
            code: String::from("POLICY_APPROVAL_REQUIRED"),
            message: String::from("Approbation opérateur requise"),
            source: String::from("policy"),
        }],
        expires_at_ms: Some(1_767_225_900_000),
        constraints: vec![unleash_action_broker::GuardConstraint {
            constraint_id: String::from("apr_sec01_broker"),
            kind: String::from("unleash.approval_v1.request"),
            parameters: corr_params,
            contradiction_group: None,
            continuous: false,
        }],
        audit_ref: String::from("audit:tenant-demo:seq:81"),
        request_hash: format!("sha256:{}", "a".repeat(64)),
        signature_sha256: None,
    };
    p1_resp.sign_hmac(TEST_HMAC_KEY.as_bytes())?;
    server.push_ok(serde_json::to_string(&p1_resp)?);

    let auth_outcome = broker.authorize_action(intent, &authority).await?;
    let unleash_action_broker::AuthorizationOutcome::ApprovalRequired {
        approval_scope,
        revision,
        ..
    } = auth_outcome
    else {
        panic!("expected ApprovalRequired in Phase 1");
    };

    let p2_broker_eval_id = broker_probe.new_uuid().to_string();
    server.push_ok(signed_eval_v1_1(
        &p2_rid,
        &p2_broker_eval_id,
        WireGuardDecision::Allow,
        "aig-eval-sec01-p2-allow",
        "APPROVAL_GRANTED",
        "Approbation validée",
        "audit:tenant-demo:seq:82",
        Some(1_767_225_800_000),
    ));

    let _resolved = broker
        .resolve_action_approval(
            &admin,
            unleash_action_broker::ResolveActionApprovalCommand {
                decision_receipt_id: unleash_domain::ReceiptId::from_u128(80_099),
                decision_command_digest: Sha256Digest::from_bytes(b"sec01-approve-cmd"),
                action_id,
                approval_scope,
                payload_digest,
                decision: unleash_action_broker::ApprovalDecision::Approve,
                expected_revision: revision,
                reason: String::from("Validé par opérateur"),
            },
        )
        .await?;

    // Inspect Phase 2 wire JSON: approval_resolution.approval_digest MUST equal AI-Guard's Phase 1 digest!
    let p2_captured = server.last_captured();
    assert_eq!(
        p2_captured
            .headers
            .get("x-unleash-guard-mapping-profile")
            .map(String::as_str),
        Some(APPROVAL_V1_PROFILE_ID)
    );
    let parsed_p2: GuardEvaluateRequestV1_1 =
        unleash_protocol::from_json_str_strict(std::str::from_utf8(&p2_captured.body)?)?;
    let res = parsed_p2
        .approval_resolution
        .expect("Phase 2 MUST send approval_resolution");
    assert_eq!(
        res.approval_digest, canonical_ai_guard_digest,
        "Phase 2 MUST propagate AI-Guard's canonical approval_digest from Phase 1 verbatim!"
    );

    Ok(())
}

#[test]
fn t_m55_guard_v1_1_projects_data_workspace_attributes_within_closed_schema() -> TestResult {
    let ws_b = uuid::Uuid::from_u128(0xbbbb_bbbb_bbbb_4bbb_8bbb_bbbb_bbbb_bbbb);
    let broker_req = sample_invocation_broker_request(9_000)
        .with_data_workspace(ws_b.hyphenated().to_string(), Some(String::from("ws-rh")));
    let wire_req = GuardEvaluateRequestV1_1::from_broker_request(
        &broker_req,
        CONTRACT_VERSION_V1_1,
        String::from("req-m55-ws-b"),
        APPROVAL_V1_PROFILE_ID,
    )?;
    assert_eq!(
        wire_req
            .attributes
            .get("data_workspace_id")
            .map(String::as_str),
        Some(ws_b.hyphenated().to_string().as_str())
    );
    assert_eq!(
        wire_req
            .attributes
            .get("data_workspace_slug")
            .map(String::as_str),
        Some("ws-rh")
    );
    // Strict JSON round-trip with #[serde(deny_unknown_fields)] (matches ai-guard wire contract)
    let json_text = serde_json::to_string(&wire_req)?;
    let decoded: GuardEvaluateRequestV1_1 = unleash_protocol::from_json_str_strict(&json_text)?;
    assert_eq!(decoded.attributes, wire_req.attributes);
    Ok(())
}
