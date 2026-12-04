// SPDX-License-Identifier: Apache-2.0
// REQ-SEC-003 / REQ-SEC-007 / REQ-SEC-008 / REQ-SEC-009 / REQ-SEC-010
//! Tests d'intégration croisée opt-in contre le vrai binaire `agentsandbox` (`ai-guard`)
//! via mTLS strict, Bearer, HMAC-SHA256 RFC 8785, `x-unleash-timeout-ms`, Phase 2 distante,
//! les 7 catégories révocables, l'audit et l'invalidation inter-brokers.
//!
//! Activer explicitement avec `UNLEASH_TEST_AIGUARD_BIN=/chemin/vers/agentsandbox` :
//! `cargo test -p unleash-guard-adapter --test t_f017_aiguard_bin -- --ignored --nocapture`

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::collections::BTreeSet;
use std::error::Error;
use std::fs::{self, Permissions};
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use secrecy::SecretString;
use sha2::{Digest, Sha256};
use unleash_action_broker::{
    ActionBroker, ActionBrokerError, ActionIntent, ActionProvenance, ActionState, ActionSubject,
    ApprovalDecision, AuthorityLayer, AuthorizationOutcome, BrokerConfig, CallerIdentity,
    ConfigureGuardCommand, EffectsClass, ExecutorKind, GUARD_PORT_PROTOCOL_VERSION,
    GuardDecisionRef, GuardEvaluateRequest as BrokerGuardEvaluateRequest, GuardEvaluationResponse,
    GuardHealthStatus, GuardMappingProfile, GuardMode, GuardPort, GuardPortError,
    GuardSubjectActionRequest, GuardSubjectSnapshot, InMemoryBrokerJournal, IsolationMode,
    IsolationRequirements, LocalAuthorityFallbackPolicy, NegotiateCapabilitiesRequest,
    NormalizedResourceRef, ResolveActionApprovalCommand, RevokeSubjectCommand, RoleVersionRef,
    ScopeKind, SkillVersionRef, SubjectKind, SystemClockAndTimer, TypedSubjectRef,
    compute_effective_authority,
};
use unleash_domain::{
    ActionId, ActorId, AgentId, AttemptId, AuthorityGeneration, AuthorizationEvaluationId,
    ClockPort, DaemonEpoch, DataLocality, Fence, IdGeneratorPort, InvocationId, LineageFence,
    MissionId, ModelPolicy, ProjectId, ReceiptId, ReconcileStrategy, ReplayWorkerId, Revision,
    Sha256Digest, TimestampMs,
};
use unleash_guard_adapter::{GuardAdapterConfig, HttpGuardAdapter};
use unleash_protocol::ReasonCode;
use unleash_testkit::{
    BrokerExecutionSpy, DeterministicIdGenerator, OwnedChild, SecretResolutionSpy,
    TestIsolationProbe, local_test_dir,
};

type TestResult = Result<(), Box<dyn Error>>;

const HMAC_KEY: &str = "aiguard-e2e-hmac-key-material-0123456789abcd";
const RUNNER_TOKEN: &str = "aiguard-e2e-runner-token-0123456789abcdef";

fn test_fence() -> LineageFence {
    LineageFence::new(
        AuthorityGeneration::from_u128(50),
        DaemonEpoch::INITIAL,
        Fence::new(1),
    )
}

fn require_aiguard_bin() -> Result<PathBuf, Box<dyn Error>> {
    let raw = std::env::var("UNLEASH_TEST_AIGUARD_BIN").map_err(
        |_| "UNLEASH_TEST_AIGUARD_BIN absent : chemin vers le binaire agentsandbox requis",
    )?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("UNLEASH_TEST_AIGUARD_BIN vide".into());
    }
    let path = PathBuf::from(trimmed);
    if !path.is_file() {
        return Err(format!("Binaire introuvable : {}", path.display()).into());
    }
    Ok(path)
}

fn write_private_file(path: &Path, content: &[u8]) -> Result<(), Box<dyn Error>> {
    fs::write(path, content)?;
    fs::set_permissions(path, Permissions::from_mode(0o600))?;
    Ok(())
}

struct MtlsFixture {
    ca_cert_path: PathBuf,
    ca_pem: Vec<u8>,
    server_cert_path: PathBuf,
    server_key_path: PathBuf,
    client_identity_pem: Vec<u8>,
    client_sha256_identity: String,
}

fn generate_mtls_fixture(pki_dir: &Path) -> Result<MtlsFixture, Box<dyn Error>> {
    fs::create_dir_all(pki_dir)?;
    fs::set_permissions(pki_dir, Permissions::from_mode(0o700))?;

    let openssl_bin = if Path::new("/usr/bin/openssl").is_file() {
        "/usr/bin/openssl"
    } else {
        "openssl"
    };
    let run_openssl = |args: &[&str]| -> Result<(), Box<dyn Error>> {
        let out = Command::new(openssl_bin)
            .args(args)
            .current_dir(pki_dir)
            .output()?;
        if !out.status.success() {
            return Err(format!(
                "openssl {:?} a échoué : {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            )
            .into());
        }
        Ok(())
    };
    let gen_pkcs8_key = |pem_name: &str| -> Result<(), Box<dyn Error>> {
        let raw_ec = format!("{pem_name}.ec");
        run_openssl(&[
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            &raw_ec,
        ])?;
        run_openssl(&[
            "pkcs8", "-topk8", "-nocrypt", "-in", &raw_ec, "-out", pem_name,
        ])?;
        fs::remove_file(pki_dir.join(&raw_ec))?;
        fs::set_permissions(pki_dir.join(pem_name), Permissions::from_mode(0o600))?;
        Ok(())
    };

    write_private_file(
        &pki_dir.join("ext.cnf"),
        br"[req]
distinguished_name=dn
[dn]
[ca]
basicConstraints=critical,CA:TRUE
keyUsage=critical,keyCertSign,cRLSign
[server]
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,IP:127.0.0.1
[client]
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=clientAuth
",
    )?;

    gen_pkcs8_key("ca.key")?;
    run_openssl(&[
        "req",
        "-new",
        "-x509",
        "-key",
        "ca.key",
        "-out",
        "ca.crt",
        "-days",
        "2",
        "-subj",
        "/CN=Unleash-Guard-E2E-CA",
        "-config",
        "ext.cnf",
        "-extensions",
        "ca",
    ])?;
    fs::set_permissions(pki_dir.join("ca.crt"), Permissions::from_mode(0o600))?;

    for (name, ext) in [("server", "server"), ("client", "client")] {
        let key = format!("{name}.key");
        let csr = format!("{name}.csr");
        let crt = format!("{name}.crt");
        let subj = format!("/CN={name}.unleash.test");
        gen_pkcs8_key(&key)?;
        run_openssl(&[
            "req", "-new", "-key", &key, "-out", &csr, "-subj", &subj, "-config", "ext.cnf",
        ])?;
        run_openssl(&[
            "x509",
            "-req",
            "-in",
            &csr,
            "-CA",
            "ca.crt",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-out",
            &crt,
            "-days",
            "2",
            "-sha256",
            "-extfile",
            "ext.cnf",
            "-extensions",
            ext,
        ])?;
        fs::set_permissions(pki_dir.join(&crt), Permissions::from_mode(0o600))?;
    }
    run_openssl(&[
        "x509",
        "-in",
        "client.crt",
        "-outform",
        "DER",
        "-out",
        "client.der",
    ])?;

    let ca_cert_path = pki_dir.join("ca.crt");
    let server_cert_path = pki_dir.join("server.crt");
    let server_key_path = pki_dir.join("server.key");
    let ca_pem = fs::read(&ca_cert_path)?;
    let mut client_identity_pem = fs::read(pki_dir.join("client.crt"))?;
    client_identity_pem.push(b'\n');
    client_identity_pem.extend_from_slice(&fs::read(pki_dir.join("client.key"))?);
    let client_der = fs::read(pki_dir.join("client.der"))?;
    let client_sha256_identity = format!("sha256:{}", hex::encode(Sha256::digest(&client_der)));

    Ok(MtlsFixture {
        ca_cert_path,
        ca_pem,
        server_cert_path,
        server_key_path,
        client_identity_pem,
        client_sha256_identity,
    })
}

struct RunningAiGuardGateway {
    _child: OwnedChild,
    base_url: String,
    _drain_handle: std::thread::JoinHandle<()>,
}

fn spawn_aiguard_gateway(
    bin: &Path,
    root: &Path,
    workspace_root: &Path,
    mtls: &MtlsFixture,
) -> Result<RunningAiGuardGateway, Box<dyn Error>> {
    let install_dir = root.join("install");
    let init_out = Command::new(bin)
        .env_clear()
        .args([
            "human-sources",
            "initialize-native",
            "--tenant-id",
            "tenant-a",
            "--initial-operator-name",
            "E2E Operator",
            "--initial-operator-organization",
            "unleash-e2e",
            "--output-dir",
        ])
        .arg(&install_dir)
        .output()?;
    if !init_out.status.success() {
        return Err(format!(
            "agentsandbox human-sources initialize-native a échoué ({}) : {}",
            init_out.status,
            String::from_utf8_lossy(&init_out.stderr)
        )
        .into());
    }
    let init_json: serde_json::Value = serde_json::from_slice(&init_out.stdout)?;
    let tenants_file = init_json["tenants_file"]
        .as_str()
        .ok_or("tenants_file absent")?;
    let manifest_file = init_json["human_sources_manifest"]
        .as_str()
        .ok_or("human_sources_manifest absent")?;
    let control_rev = init_json["human_control_config_revision"]
        .as_u64()
        .ok_or("human_control_config_revision absent")?;

    let cfg_dir = root.join("cfg");
    fs::create_dir_all(&cfg_dir)?;
    fs::set_permissions(&cfg_dir, Permissions::from_mode(0o700))?;

    let hmac_file = cfg_dir.join("guard_hmac.key");
    write_private_file(&hmac_file, HMAC_KEY.as_bytes())?;
    let token_file = cfg_dir.join("guard_runner.token");
    write_private_file(&token_file, RUNNER_TOKEN.as_bytes())?;
    let policy_file = cfg_dir.join("policy.json");
    write_private_file(
        &policy_file,
        br#"{"allowed_argv":[["/usr/bin/id"]],"denied_executables":["sudo","rm"]}"#,
    )?;

    let guard_cfg_file = cfg_dir.join("guard_v1.json");
    let guard_cfg = serde_json::json!({
        "default_tenant": {
            "hmac_key_file": hmac_file,
            "runner_token_file": token_file,
            "mtls_allowed_identities": [mtls.client_sha256_identity],
            "rules": {
                "policy_revision": 7,
                "profile": "strict",
                "allowed_workspace_roots": [workspace_root],
                "allowed_executables": ["id", "echo", "cargo"],
                "denied_executables": ["sudo", "rm"],
                "allowed_egress_hosts": ["::1", "localhost"],
                "allowed_model_providers": ["ollama"],
                "model_local_only": true,
                "default_allow_ttl_ms": 60_000,
                "default_approval_ttl_ms": 300_000,
                "default_server_budget_ms": 1_800,
                "jev_fail_mode": "unavailable"
            }
        }
    });
    write_private_file(
        &guard_cfg_file,
        serde_json::to_vec_pretty(&guard_cfg)?.as_slice(),
    )?;

    let mut child = OwnedChild::new(
        Command::new(bin)
            .env_clear()
            .args([
                "gateway",
                "--listen",
                "127.0.0.1:0",
                "--human-source-mode",
                "owned_sources",
                "--jev-backend",
                "rust-rules",
                "--tenants-file",
                tenants_file,
                "--human-sources-manifest",
                manifest_file,
                "--human-control-config-revision",
                &control_rev.to_string(),
            ])
            .arg("--policy")
            .arg(&policy_file)
            .arg("--tls-cert")
            .arg(&mtls.server_cert_path)
            .arg("--tls-key")
            .arg(&mtls.server_key_path)
            .arg("--mtls-ca-cert")
            .arg(&mtls.ca_cert_path)
            .arg("--guard-v1-config")
            .arg(&guard_cfg_file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?,
    );

    let stderr = child.stderr.take().ok_or("stderr agentsandbox absent")?;
    let (tx, rx) = mpsc::channel::<Result<SocketAddr, String>>();
    let drain_handle = std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        let mut reported = false;
        let mut boot_logs = Vec::new();
        for line_res in reader.lines() {
            let Ok(line) = line_res else {
                break;
            };
            if !reported {
                if let Some(addr_str) = line
                    .strip_prefix("Gateway ")
                    .and_then(|tail| tail.split_whitespace().next())
                    && let Ok(addr) = addr_str.parse::<SocketAddr>()
                {
                    let _ = tx.send(Ok(addr));
                    reported = true;
                    continue;
                }
                if boot_logs.len() < 16 {
                    boot_logs.push(line);
                }
            }
        }
        if !reported {
            let _ = tx.send(Err(boot_logs.join(" | ")));
        }
    });

    let addr = rx
        .recv_timeout(Duration::from_secs(15))
        .map_err(|_| "timeout attente écoute agentsandbox gateway")?
        .map_err(|diag| format!("agentsandbox gateway arrêté avant écoute : {diag}"))?;

    Ok(RunningAiGuardGateway {
        _child: child,
        base_url: format!("https://127.0.0.1:{}", addr.port()),
        _drain_handle: drain_handle,
    })
}

fn build_mtls_adapter(
    base_url: &str,
    mtls: &MtlsFixture,
    timeout: Duration,
    clock: Arc<dyn ClockPort>,
    ids: Arc<dyn IdGeneratorPort>,
) -> Result<HttpGuardAdapter, Box<dyn Error>> {
    let profile = GuardMappingProfile::Qualified {
        profile_id: String::from("unleash.guard_mapping.approval_v1"),
        version: 1,
        supported_obligations: BTreeSet::new(),
        supports_remote_approval: true,
    };
    let cfg = GuardAdapterConfig::builder(base_url)
        .require_mtls(true)
        .tls_root_certs_pem(mtls.ca_pem.clone())
        .client_identity_pem(mtls.client_identity_pem.clone())
        .bearer_token(SecretString::from(RUNNER_TOKEN.to_owned()))
        .hmac_key(SecretString::from(HMAC_KEY.to_owned()))
        .mapping_profile(profile)
        .timeout(timeout)
        .build()?;
    Ok(HttpGuardAdapter::new(cfg)?
        .with_clock(clock)
        .with_id_generator(ids))
}

#[tokio::test]
#[ignore = "requiert UNLEASH_TEST_AIGUARD_BIN"]
async fn t_lot5_aiguard_bin_full_mtls_contract_and_all_seven_revocations() -> TestResult {
    let bin = require_aiguard_bin()?;
    let dir = local_test_dir("aiguard-bin-e2e")?;
    let root = dir.path().canonicalize()?;
    fs::set_permissions(&root, Permissions::from_mode(0o700))?;

    let ws_root = root.join("workspace");
    fs::create_dir_all(&ws_root)?;
    fs::set_permissions(&ws_root, Permissions::from_mode(0o700))?;

    let mtls = generate_mtls_fixture(&root.join("pki"))?;
    let gateway = spawn_aiguard_gateway(&bin, &root, &ws_root, &mtls)?;

    let sys_clock = Arc::new(SystemClockAndTimer::new());
    let clock: Arc<dyn ClockPort> = sys_clock.clone();
    let ids = Arc::new(DeterministicIdGenerator::new(50_001));
    let adapter = Arc::new(build_mtls_adapter(
        &gateway.base_url,
        &mtls,
        Duration::from_secs(2),
        Arc::clone(&clock),
        ids.clone(),
    )?);

    // 1. Sondes réelles /v1/health, /v1/capabilities et /v1/policy/summary via mTLS + HMAC.
    let health = adapter.check_health().await?;
    assert_eq!(health.status, GuardHealthStatus::Healthy);
    assert_eq!(health.policy_revision, Some(Revision::new(7)));

    let approval_profile = GuardMappingProfile::Qualified {
        profile_id: String::from("unleash.guard_mapping.approval_v1"),
        version: 1,
        supported_obligations: BTreeSet::new(),
        supports_remote_approval: true,
    };
    let caps = adapter
        .negotiate_capabilities(NegotiateCapabilitiesRequest {
            supported_protocol_versions: vec![String::from(GUARD_PORT_PROTOCOL_VERSION)],
            requested_mapping_profile: approval_profile.clone(),
            requested_executor: ExecutorKind::Unleash,
        })
        .await?;
    assert_eq!(caps.protocol_version, GUARD_PORT_PROTOCOL_VERSION);
    assert!(caps.supports_revocation);
    assert!(caps.supports_remote_approval);
    assert!(caps.supports_policy_summary);
    assert!(caps.supports_audit_reference);

    let project_id = ProjectId::from_u128(5050);
    let summary = adapter.read_policy_summary(Some(project_id)).await?;
    assert_eq!(summary.policy_revision, Revision::new(7));
    assert!(!summary.remote_write_supported);

    // 2. Deux brokers partageant le même journal durable, câblés au vrai adaptateur mTLS.
    let authority_local = compute_effective_authority(
        Some(project_id),
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: String::from("e2e-strict-local"),
            allowed_effects: Some(BTreeSet::from([
                EffectsClass::LocalWrite,
                EffectsClass::ProcessExec,
                EffectsClass::ModelDispatch,
                EffectsClass::NetworkEgress,
            ])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: None,
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![ws_root.clone(), PathBuf::from("/usr/bin")]),
            allowed_network_hosts: Some(BTreeSet::from([
                String::from("::1"),
                String::from("api.example.com"),
            ])),
            allowed_secret_refs: Some(BTreeSet::new()),
            model_policy: ModelPolicy::AllowedBounded,
            data_locality: DataLocality::LocalOnly,
            isolation_mode: IsolationMode::Strict,
            require_action_isolation: true,
            max_scope_kind: ScopeKind::Project,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    );
    let authority_remote = compute_effective_authority(
        Some(project_id),
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: String::from("e2e-strict-remote"),
            allowed_effects: Some(BTreeSet::from([
                EffectsClass::ModelDispatch,
                EffectsClass::NetworkEgress,
            ])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: None,
            denied_verbs: BTreeSet::new(),
            allowed_roots: None,
            allowed_network_hosts: Some(BTreeSet::from([String::from("api.example.com")])),
            allowed_secret_refs: Some(BTreeSet::new()),
            model_policy: ModelPolicy::AllowedBounded,
            data_locality: DataLocality::ApprovedRemote,
            isolation_mode: IsolationMode::Strict,
            require_action_isolation: true,
            max_scope_kind: ScopeKind::Project,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    );

    let journal = Arc::new(InMemoryBrokerJournal::new());
    let spy = Arc::new(BrokerExecutionSpy::new());
    let secret_spy = Arc::new(SecretResolutionSpy::in_memory());
    let fallback = Arc::new(LocalAuthorityFallbackPolicy::with_authorized_refs([
        "policy.local.fallback.v1",
    ]));
    let build_broker = |j: Arc<InMemoryBrokerJournal>| {
        ActionBroker::new(
            Arc::clone(&clock),
            sys_clock.clone(),
            sys_clock.clone(),
            ids.clone(),
            Arc::new(TestIsolationProbe::standard_available()),
            Arc::clone(&spy) as Arc<_>,
            Arc::clone(&fallback) as Arc<_>,
            BrokerConfig::for_test(test_fence()),
            j,
        )
    };
    let broker_a = build_broker(Arc::clone(&journal));
    let broker_b = build_broker(Arc::clone(&journal));
    let admin = CallerIdentity::admin(ActorId::new("human:e2e-admin")?);

    for broker in [&broker_a, &broker_b] {
        broker
            .configure_guard(
                &admin,
                ConfigureGuardCommand {
                    endpoint: Some(gateway.base_url.clone()),
                    guard_mode: Some(GuardMode::GuardRequired),
                    mapping_profile: Some(approval_profile.clone()),
                    ..ConfigureGuardCommand::default()
                },
                Some(Arc::clone(&adapter) as Arc<dyn GuardPort>),
            )
            .await?;
    }

    let deadline_ms = || TimestampMs::new(clock.now_ms().as_i64() + 120_000);
    let make_local_write_intent = |subject: ActionSubject, tag: &str| ActionIntent {
        action_id: ids.new_action_id(),
        subject,
        project_id: Some(project_id),
        verb: String::from("fs.write"),
        resource_refs: vec![NormalizedResourceRef::Path(
            ws_root.join(format!("{tag}.txt")),
        )],
        payload_digest: ActionIntent::compute_payload_digest(&serde_json::json!({"tag": tag}))
            .unwrap(),
        reconcile_strategy: ReconcileStrategy::LocalCompareAndSet,
        effects_class: EffectsClass::LocalWrite,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: test_fence(),
        action_deadline: deadline_ms(),
        isolation_requirements: IsolationRequirements::from_authority(&authority_local),
        secret_refs: Vec::new(),
        provenance: ActionProvenance::EngineInternal,
    };

    // 2a. LocalWrite Allow -> exécution réelle -> GET /v1/audit/eval:...
    let agent_cached = AgentId::from_u128(50_100);
    let cached_subject = ActionSubject::new_invocation(
        ActorId::new("user:e2e-1")?,
        String::from("inv:e2e-allow"),
        InvocationId::from_u128(50_101),
        AttemptId::from_u128(50_102),
        Some(agent_cached),
        Some(MissionId::from_u128(50_103)),
        Some(RoleVersionRef {
            role_id: String::from("builder"),
            version: 1,
        }),
    )?;
    let intent_allow = make_local_write_intent(cached_subject.clone(), "allow");
    let allow_id = intent_allow.action_id;
    let AuthorizationOutcome::Authorized(allow_dec) = broker_a
        .authorize_action(intent_allow, &authority_local)
        .await?
    else {
        panic!("LocalWrite autorisé attendu");
    };
    assert!(allow_dec.expiry.is_some());
    broker_a
        .execute_authorized(
            allow_id,
            &allow_dec.decision_ref,
            test_fence(),
            &authority_local,
            spy.as_ref(),
            secret_spy.as_ref(),
        )
        .await?;
    assert_eq!(spy.dispatch_count(), 1);
    let allow_audit = adapter
        .read_audit_reference(allow_id, Some(&allow_dec.decision_ref))
        .await?;
    assert!(allow_audit.audit_id.starts_with("audit:"));
    assert_eq!(allow_audit.status, "committed");

    // 2b. ProcessExec sudo -> GuardDenied(POLICY_DENY_EXECUTABLE), zéro dispatch.
    let sudo_intent = ActionIntent {
        action_id: ids.new_action_id(),
        subject: cached_subject.clone(),
        project_id: Some(project_id),
        verb: String::from("process.spawn"),
        resource_refs: vec![NormalizedResourceRef::Path(PathBuf::from("/usr/bin/sudo"))],
        payload_digest: ActionIntent::compute_payload_digest(&serde_json::json!({"exec": "sudo"}))?,
        reconcile_strategy: ReconcileStrategy::LocalCompareAndSet,
        effects_class: EffectsClass::ProcessExec,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: test_fence(),
        action_deadline: deadline_ms(),
        isolation_requirements: IsolationRequirements::from_authority(&authority_local),
        secret_refs: Vec::new(),
        provenance: ActionProvenance::EngineInternal,
    };
    let sudo_err = broker_a
        .authorize_action(sudo_intent, &authority_local)
        .await
        .unwrap_err();
    assert!(matches!(
        sudo_err,
        ActionBrokerError::GuardDenied { ref reason_code, .. }
            if reason_code == "POLICY_DENY_EXECUTABLE"
    ));

    // 2c. ModelDispatch local_only vs approved_remote sous politique model_local_only=true.
    let local_model_intent = ActionIntent {
        action_id: ids.new_action_id(),
        subject: cached_subject.clone(),
        project_id: Some(project_id),
        verb: String::from("model.chat"),
        resource_refs: vec![NormalizedResourceRef::ModelTarget {
            provider: String::from("ollama"),
            model_id: String::from("llama3.2"),
            locality: DataLocality::LocalOnly,
        }],
        payload_digest: ActionIntent::compute_payload_digest(&serde_json::json!({"m": "local"}))?,
        reconcile_strategy: ReconcileStrategy::LocalCompareAndSet,
        effects_class: EffectsClass::ModelDispatch,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: test_fence(),
        action_deadline: deadline_ms(),
        isolation_requirements: IsolationRequirements::from_authority(&authority_local),
        secret_refs: Vec::new(),
        provenance: ActionProvenance::EngineInternal,
    };
    assert!(matches!(
        broker_a
            .authorize_action(local_model_intent, &authority_local)
            .await?,
        AuthorizationOutcome::Authorized(_)
    ));

    let remote_model_intent = ActionIntent {
        action_id: ids.new_action_id(),
        subject: cached_subject.clone(),
        project_id: Some(project_id),
        verb: String::from("model.chat"),
        resource_refs: vec![NormalizedResourceRef::ModelTarget {
            provider: String::from("openai"),
            model_id: String::from("gpt-6"),
            locality: DataLocality::ApprovedRemote,
        }],
        payload_digest: ActionIntent::compute_payload_digest(&serde_json::json!({"m": "cloud"}))?,
        reconcile_strategy: ReconcileStrategy::LocalCompareAndSet,
        effects_class: EffectsClass::ModelDispatch,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: test_fence(),
        action_deadline: deadline_ms(),
        isolation_requirements: IsolationRequirements::from_authority(&authority_remote),
        secret_refs: Vec::new(),
        provenance: ActionProvenance::EngineInternal,
    };
    assert!(matches!(
        broker_a
            .authorize_action(remote_model_intent, &authority_remote)
            .await,
        Err(ActionBrokerError::GuardDenied { .. })
    ));

    // 2d. IPv6 loopback (::1 et [::1]) sous local_only -> net:[::1]:8443 -> Allow réel ai-guard.
    for ipv6_host in ["::1", "[::1]"] {
        let ipv6_intent = ActionIntent {
            action_id: ids.new_action_id(),
            subject: cached_subject.clone(),
            project_id: Some(project_id),
            verb: String::from("http.post"),
            resource_refs: vec![NormalizedResourceRef::NetworkEndpoint {
                host: String::from(ipv6_host),
                port: Some(8443),
                is_private_or_loopback: true,
            }],
            payload_digest: ActionIntent::compute_payload_digest(
                &serde_json::json!({"host": ipv6_host}),
            )?,
            reconcile_strategy: ReconcileStrategy::LocalCompareAndSet,
            effects_class: EffectsClass::NetworkEgress,
            scope_revision: Revision::new(1),
            policy_revision: Revision::INITIAL,
            lineage_fence: test_fence(),
            action_deadline: deadline_ms(),
            isolation_requirements: IsolationRequirements::from_authority(&authority_local),
            secret_refs: Vec::new(),
            provenance: ActionProvenance::EngineInternal,
        };
        assert!(matches!(
            broker_a
                .authorize_action(ipv6_intent, &authority_local)
                .await?,
            AuthorizationOutcome::Authorized(_)
        ));
    }

    // 2e. Phase 1 RequireApproval -> Phase 2 Approve réel sur agentsandbox -> Allow + Audit.
    let make_egress_approval_intent = |tag: &str| ActionIntent {
        action_id: ids.new_action_id(),
        subject: cached_subject.clone(),
        project_id: Some(project_id),
        verb: String::from("http.post"),
        resource_refs: vec![NormalizedResourceRef::NetworkEndpoint {
            host: String::from("api.example.com"),
            port: Some(443),
            is_private_or_loopback: false,
        }],
        payload_digest: ActionIntent::compute_payload_digest(&serde_json::json!({"egress": tag}))
            .unwrap(),
        reconcile_strategy: ReconcileStrategy::LocalCompareAndSet,
        effects_class: EffectsClass::NetworkEgress,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: test_fence(),
        action_deadline: deadline_ms(),
        isolation_requirements: IsolationRequirements::from_authority(&authority_remote),
        secret_refs: Vec::new(),
        provenance: ActionProvenance::EngineInternal,
    };

    let p2_ok_intent = make_egress_approval_intent("phase2-approve");
    let p2_ok_id = p2_ok_intent.action_id;
    let p2_ok_digest = p2_ok_intent.payload_digest;
    let AuthorizationOutcome::ApprovalRequired {
        evaluation_id: eval_p1,
        approval_scope: phase1_scope,
        decision_ref: phase1_decision_ref,
        revision: phase1_revision,
        ..
    } = broker_a
        .authorize_action(p2_ok_intent, &authority_remote)
        .await?
    else {
        panic!("Phase 1 RequireApproval attendu sur sortie réseau non listée");
    };
    let dec_p2 = broker_a
        .resolve_action_approval(
            &admin,
            ResolveActionApprovalCommand {
                decision_receipt_id: ReceiptId::from_u128(50_901),
                decision_command_digest: Sha256Digest::from_bytes(b"e2e-approve"),
                action_id: p2_ok_id,
                approval_scope: phase1_scope,
                payload_digest: p2_ok_digest,
                decision: ApprovalDecision::Approve,
                expected_revision: phase1_revision,
                reason: String::from("validation opérateur e2e"),
            },
        )
        .await?;
    assert_ne!(dec_p2.evaluation_id, eval_p1);
    assert_ne!(dec_p2.decision_ref, phase1_decision_ref);
    assert!(dec_p2.expiry.is_some());
    broker_a
        .execute_authorized(
            p2_ok_id,
            &dec_p2.decision_ref,
            test_fence(),
            &authority_remote,
            spy.as_ref(),
            secret_spy.as_ref(),
        )
        .await?;
    assert_eq!(spy.dispatch_count(), 2);
    let p2_audit = adapter
        .read_audit_reference(p2_ok_id, Some(&dec_p2.decision_ref))
        .await?;
    assert!(p2_audit.audit_id.starts_with("audit:"));
    assert_eq!(p2_audit.status, "committed");

    // 2f. Phase 1 RequireApproval -> Phase 2 Deny réel sur agentsandbox -> GuardDenied.
    let p2_deny_intent = make_egress_approval_intent("phase2-deny");
    let p2_deny_id = p2_deny_intent.action_id;
    let p2_deny_digest = p2_deny_intent.payload_digest;
    let AuthorizationOutcome::ApprovalRequired {
        approval_scope: deny_phase1_scope,
        revision: deny_phase1_revision,
        ..
    } = broker_a
        .authorize_action(p2_deny_intent, &authority_remote)
        .await?
    else {
        panic!("Phase 1 RequireApproval attendu");
    };
    let deny_p2_err = broker_a
        .resolve_action_approval(
            &admin,
            ResolveActionApprovalCommand {
                decision_receipt_id: ReceiptId::from_u128(50_902),
                decision_command_digest: Sha256Digest::from_bytes(b"e2e-deny"),
                action_id: p2_deny_id,
                approval_scope: deny_phase1_scope,
                payload_digest: p2_deny_digest,
                decision: ApprovalDecision::Deny,
                expected_revision: deny_phase1_revision,
                reason: String::from("refus opérateur e2e"),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        deny_p2_err,
        ActionBrokerError::GuardDenied { ref reason_code, .. } if reason_code == "APPROVAL_DENIED"
    ));
    assert_eq!(broker_a.action_state(p2_deny_id), Some(ActionState::Denied));
    assert_eq!(spy.dispatch_count(), 2);

    // 2g. Invalidation inter-brokers (Broker B met en cache `Allow`, Broker A révoque via
    //     journal partagé + POST /v1/revocations, Broker B rejette immédiatement `SubjectRevoked`).
    let cache_probe_1 = make_local_write_intent(cached_subject.clone(), "shared");
    let AuthorizationOutcome::Authorized(b_uncached) = broker_b
        .authorize_action(cache_probe_1, &authority_local)
        .await?
    else {
        panic!("Autorisation attendue sur Broker B");
    };
    assert!(!b_uncached.from_cache);

    let cache_probe_2 = make_local_write_intent(cached_subject.clone(), "shared");
    let AuthorizationOutcome::Authorized(b_cached) = broker_b
        .authorize_action(cache_probe_2, &authority_local)
        .await?
    else {
        panic!("Cache hit attendu sur Broker B");
    };
    assert!(b_cached.from_cache);

    let rev_receipt_broker = broker_a
        .revoke_subject(
            &admin,
            RevokeSubjectCommand {
                subject: TypedSubjectRef::Agent(agent_cached),
                project_id: Some(project_id),
                expected_revision: Revision::INITIAL,
                reason: String::from("révocation agent inter-brokers e2e"),
            },
        )
        .await?;
    assert!(rev_receipt_broker.remote_ref.is_some());

    let cache_probe_after_rev = make_local_write_intent(cached_subject, "shared");
    let after_rev_err = broker_b
        .authorize_action(cache_probe_after_rev, &authority_local)
        .await
        .unwrap_err();
    assert_eq!(
        after_rev_err.to_ipc_error(None).reason_code,
        Some(ReasonCode::SubjectRevoked)
    );

    // 2h. Toutes les 7 catégories révocables vérifiées directement sur agentsandbox (/v1/revocations,
    //     GET /v1/revocations/{id}, /v1/audit/{audit_ref}, puis /v1/evaluate -> SUBJECT_REVOKED).
    let revocable_cases: Vec<(TypedSubjectRef, GuardSubjectSnapshot, &str)> = vec![
        (
            TypedSubjectRef::Agent(AgentId::from_u128(51_001)),
            GuardSubjectSnapshot {
                kind: SubjectKind::Invocation,
                principal_id: ActorId::new("user:cat-agent")?,
                cause_ref: String::from("inv:cat-agent"),
                invocation_id: Some(InvocationId::from_u128(51_101)),
                attempt_id: Some(AttemptId::from_u128(51_201)),
                replay_worker_id: None,
                agent_id: Some(AgentId::from_u128(51_001)),
                mission_id: None,
                role_version: None,
                skill_version: None,
            },
            "agent",
        ),
        (
            TypedSubjectRef::Invocation(InvocationId::from_u128(51_102)),
            GuardSubjectSnapshot {
                kind: SubjectKind::Invocation,
                principal_id: ActorId::new("user:cat-inv")?,
                cause_ref: String::from("inv:cat-inv"),
                invocation_id: Some(InvocationId::from_u128(51_102)),
                attempt_id: Some(AttemptId::from_u128(51_202)),
                replay_worker_id: None,
                agent_id: Some(AgentId::from_u128(51_002)),
                mission_id: None,
                role_version: None,
                skill_version: None,
            },
            "invocation",
        ),
        (
            TypedSubjectRef::ReplayWorker(ReplayWorkerId::from_u128(51_303)),
            GuardSubjectSnapshot {
                kind: SubjectKind::Replay,
                principal_id: ActorId::new("user:cat-replay")?,
                cause_ref: String::from("replay:cat"),
                invocation_id: None,
                attempt_id: None,
                replay_worker_id: Some(ReplayWorkerId::from_u128(51_303)),
                agent_id: None,
                mission_id: None,
                role_version: None,
                skill_version: None,
            },
            "replay_worker",
        ),
        (
            TypedSubjectRef::Principal(ActorId::new("user:cat-principal")?),
            GuardSubjectSnapshot {
                kind: SubjectKind::ControlPlane,
                principal_id: ActorId::new("user:cat-principal")?,
                cause_ref: String::from("cmd:cat-principal"),
                invocation_id: None,
                attempt_id: None,
                replay_worker_id: None,
                agent_id: None,
                mission_id: None,
                role_version: None,
                skill_version: None,
            },
            "principal",
        ),
        (
            TypedSubjectRef::RoleVersion(RoleVersionRef {
                role_id: String::from("role-cat-e2e"),
                version: 3,
            }),
            GuardSubjectSnapshot {
                kind: SubjectKind::ControlPlane,
                principal_id: ActorId::new("user:cat-role")?,
                cause_ref: String::from("cmd:cat-role"),
                invocation_id: None,
                attempt_id: None,
                replay_worker_id: None,
                agent_id: None,
                mission_id: None,
                role_version: Some(RoleVersionRef {
                    role_id: String::from("role-cat-e2e"),
                    version: 3,
                }),
                skill_version: None,
            },
            "role_version",
        ),
        (
            TypedSubjectRef::SkillVersion(SkillVersionRef {
                skill_id: String::from("skill-cat-e2e"),
                version: 5,
            }),
            GuardSubjectSnapshot {
                kind: SubjectKind::Invocation,
                principal_id: ActorId::new("user:cat-skill")?,
                cause_ref: String::from("inv:cat-skill"),
                invocation_id: Some(InvocationId::from_u128(51_106)),
                attempt_id: Some(AttemptId::from_u128(51_206)),
                replay_worker_id: None,
                agent_id: Some(AgentId::from_u128(51_006)),
                mission_id: None,
                role_version: None,
                skill_version: Some(SkillVersionRef {
                    skill_id: String::from("skill-cat-e2e"),
                    version: 5,
                }),
            },
            "skill_version",
        ),
        (
            TypedSubjectRef::ControlPlane(String::from("cp-cat-e2e")),
            GuardSubjectSnapshot {
                kind: SubjectKind::ControlPlane,
                principal_id: ActorId::new("user:cat-cp")?,
                cause_ref: String::from("control_plane:cp-cat-e2e"),
                invocation_id: None,
                attempt_id: None,
                replay_worker_id: None,
                agent_id: None,
                mission_id: None,
                role_version: None,
                skill_version: None,
            },
            "control_plane",
        ),
    ];

    for (idx, (subject_ref, snapshot, label)) in revocable_cases.into_iter().enumerate() {
        let mk_direct_req = |eval_seed: u128| BrokerGuardEvaluateRequest {
            evaluation_id: AuthorizationEvaluationId::from_u128(eval_seed),
            action_id: ActionId::from_u128(eval_seed + 100),
            subject: snapshot.clone(),
            project_id: Some(project_id),
            scope_revision: Revision::new(1),
            verb: String::from("fs.write"),
            resource_refs: vec![format!("path:{}/cat-{idx}.txt", ws_root.display())],
            payload_digest: Sha256Digest::from_bytes(format!("cat-payload-{idx}").as_bytes()),
            effects_class: EffectsClass::LocalWrite,
            policy_revision: Revision::new(7),
            action_deadline: deadline_ms(),
            isolation_requirements: IsolationRequirements::from_authority(&authority_local),
            previous_evaluation_id: None,
            approval_resolution: None,
        };

        let before = adapter
            .evaluate_action(&mk_direct_req(60_000 + (idx as u128) * 10))
            .await?;
        assert!(
            matches!(before, GuardEvaluationResponse::Allow { .. }),
            "avant révocation {label}, Allow attendu, obtenu {before:?}"
        );

        let rev_id = format!("rev-lot5-cat-{idx}");
        let receipt = adapter
            .revoke_subject(&GuardSubjectActionRequest {
                subject_key: subject_ref.canonical_key(),
                project_id: Some(project_id),
                reason: format!("e2e revocation {label}"),
                revision: Revision::new(1),
                actor_id: Some(String::from("human:e2e-admin")),
                revocation_id: Some(rev_id.clone()),
            })
            .await?;
        assert_eq!(receipt.remote_ref, format!("aig-rev-{rev_id}"));

        let reread = adapter.read_revocation(&rev_id).await?;
        assert_eq!(reread.remote_ref, receipt.remote_ref);

        let rev_audit_ref = GuardDecisionRef::new(format!("rev:{rev_id}"))?;
        let rev_audit = adapter
            .read_audit_reference(
                ActionId::from_u128(70_000 + idx as u128),
                Some(&rev_audit_ref),
            )
            .await?;
        assert!(rev_audit.audit_id.starts_with("audit:"));
        assert_eq!(rev_audit.status, "committed");

        let after = adapter
            .evaluate_action(&mk_direct_req(61_000 + (idx as u128) * 10))
            .await?;
        assert!(
            matches!(
                after,
                GuardEvaluationResponse::Deny { ref reason_code, .. }
                    if reason_code == "SUBJECT_REVOKED"
            ),
            "après révocation {label}, Deny(SUBJECT_REVOKED) attendu, obtenu {after:?}"
        );
    }

    // 2i. En-tête `x-unleash-timeout-ms: 100` : sur arbitrage Jev requis (api.example.com),
    //     `agentsandbox` rejette avec 503 `BUDGET_EXHAUSTED` -> fail-closed `GuardPortError::Unavailable`.
    let adapter_tight = build_mtls_adapter(
        &gateway.base_url,
        &mtls,
        Duration::from_millis(100),
        Arc::clone(&clock),
        Arc::new(DeterministicIdGenerator::new(80_001)),
    )?;
    let tight_req = BrokerGuardEvaluateRequest {
        evaluation_id: AuthorizationEvaluationId::from_u128(81_001),
        action_id: ActionId::from_u128(81_002),
        subject: GuardSubjectSnapshot {
            kind: SubjectKind::ControlPlane,
            principal_id: ActorId::new("user:tight-budget")?,
            cause_ref: String::from("cmd:tight-budget"),
            invocation_id: None,
            attempt_id: None,
            replay_worker_id: None,
            agent_id: None,
            mission_id: None,
            role_version: None,
            skill_version: None,
        },
        project_id: Some(project_id),
        scope_revision: Revision::new(1),
        verb: String::from("http.post"),
        resource_refs: vec![String::from("net:api.example.com:443")],
        payload_digest: Sha256Digest::from_bytes(b"tight-budget-payload"),
        effects_class: EffectsClass::NetworkEgress,
        policy_revision: Revision::new(7),
        action_deadline: deadline_ms(),
        isolation_requirements: IsolationRequirements::from_authority(&authority_remote),
        previous_evaluation_id: None,
        approval_resolution: None,
    };
    let tight_err = adapter_tight.evaluate_action(&tight_req).await.unwrap_err();
    assert!(
        matches!(
            tight_err,
            GuardPortError::Unavailable { ref reason } if reason.contains("BUDGET_EXHAUSTED")
        ),
        "503 BUDGET_EXHAUSTED attendu avec x-unleash-timeout-ms: 100, obtenu {tight_err:?}"
    );

    drop(gateway);
    Ok(())
}
