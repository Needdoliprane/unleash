// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration complets `worker-missions.v2` (`ADR-25`, Lots 1, 2, 3) :
//! 1. Les 5 `MissionKind`s (`workflow_run`, `automation_replay`, `code_diagnostic_j05`,
//!    `web_research`, `commit_review`) + rétrocompatibilité `aifm.worker-mission.v1`.
//! 2. Relais LLM `/llm-relay` avec rotation dynamique du jeton porteur et refus pré-réseau de
//!    `allow_external=false` / `local_only` / `forbidden` (0 appel HTTP).
//! 3. Dépôt d'artefacts `/artifacts` > 32 KiB (96 KiB) + vérification SHA-256 + récupération
//!    idempotente `200 OK` sur `POST /artifacts` après perte de réponse TCP (zéro appel `/artifacts/read`).
//! 4. Publication `/events` avec séquence monotone + rejet pré-réseau des secrets et payloads > 8 KiB.
//! 5. Cycle complet Pod 1 (`require_approval` -> `/checkpoint` -> `"waiting_human_approval"` sortie
//!    propre `0`) -> Pod 2 (`run_worker_resume_with_options` -> `/resume-context` -> dispatch unique
//!    Tool Proxy `C15`, bascule `UncertainStartState`/`Unknown` sur perte de réponse, `0` effet sur
//!    `denied`/`revoked`, rejet sur altération SHA-256 / `previous_evaluation_id`).
//! 6. Appairage sortant exclusif `Hector Local Pro` (`run_worker_pair` -> `0600`, `allow_external=false`,
//!    `local_only`, `listening_ports_opened=0`, rejet `.claude/` et rejet `allow_external=true`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::too_many_arguments,
    clippy::similar_names,
    clippy::indexing_slicing
)]

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::server::WebPkiClientVerifier;
use tokio_rustls::rustls::{RootCertStore, ServerConfig};
use unleash_aifm_bootstrap::{
    ArtifactInputSpec, ArtifactKind, ArtifactScanStatus, BATCH_REPORT_CONFIRMED_UNAVAILABLE_NOTICE,
    BatchItemOutcome, BatchReportReconciliationOutcome, BatchShardItem, BatchShardSpec,
    BootstrapError, CheckpointState, DEFAULT_CIRCUIT_BREAKER_MIN_SAMPLES,
    DEFAULT_CIRCUIT_BREAKER_RATIO_BPS, ERR_APPROVAL_DENIED_OR_REVOKED, ERR_IDEMPOTENCY_CONFLICT,
    ERR_MISSION_REVOKED, ERR_POD1_NOT_TERMINATED, ERR_PROVIDER_UNAVAILABLE_NO_EXTERNAL_FALLBACK,
    ERR_REPORT_DIGEST_CONFLICT, ERR_SECRET_MATERIAL_FORBIDDEN, ERR_STALE_ATTEMPT_FENCED,
    ERR_TOOL_PROXY_NONCE_ALREADY_CONSUMED, ERR_TOOL_PROXY_OUTCOME_UNKNOWN, EventTriggerMetadata,
    ExecutionProfile, ItemDisposition, LlmRelayCapability, LlmRelayEgressClass,
    MAX_BATCH_SHARD_ITEMS, MissionKind, PairedLocalProConfig, PendingApprovalSpec,
    RedactedPairingRef, ReviewReportInput, SCHEMA_ARTIFACT_RECEIPT_V2,
    SCHEMA_ATTEMPT_RECEIPT_STATUS_V2, SCHEMA_BATCH_REPORT_RECEIPT_V2, SCHEMA_BATCH_SHARD_V2,
    SCHEMA_CHECKPOINT_RECEIPT_V2, SCHEMA_EVENT_RECEIPT_V2, SCHEMA_HECTOR_PAIRING_CLAIM_V1,
    SCHEMA_ITEM_COMMIT_RECEIPT_V2, SCHEMA_LLM_RELAY_RESPONSE_V2, SCHEMA_MANIFEST_V1,
    SCHEMA_MANIFEST_V2, SCHEMA_RESUME_CONTEXT_V2, SCHEMA_REVIEW_CONTEXT_V1,
    SCHEMA_REVIEW_REPORT_V1, SCHEMA_SHARD_CONTEXT_V2, SCHEMA_START_CLAIM_V1,
    SCHEMA_TOOL_PROXY_EXECUTE_RESPONSE_V2, STATUS_WORKER_DECLARATION_RECORDED,
    STATUS_WORKER_REVIEW_RECORDED, ShardCircuitBreakerResumeState, StartClaimDisposition,
    ToolExecutionOutcome, ToolProxyExecuteRequest, WorkerArtifactReceipt, WorkerArtifactRequest,
    WorkerBatchOptions, WorkerBatchReportRequest, WorkerBootstrapConfig, WorkerBootstrapConfigV2,
    WorkerCheckpointRequest, WorkerEventKind, WorkerEventRequest, WorkerItemCommitRequest,
    WorkerLlmRelayOptions, WorkerLlmRelayRequest, WorkerModelPolicy, WorkerPairRequest,
    WorkerResumeContextRequest, WorkerResumeOptions, WorkerShardContextRequest, WorkerStepDecision,
    WorkerStepOutput, WorkerV2Outcome, WorkerV2RunOptions, canonical_ascii_json_bytes,
    canonical_utf8_json_bytes, execute_batch_shard, prefixed_sha256,
    reconcile_worker_batch_receipt, run_worker_batch_shard, run_worker_llm_relay, run_worker_pair,
    run_worker_resume_with_options, run_worker_v2_with_options,
};
use unleash_domain::{
    AuthorityGeneration, DaemonEpoch, DaemonInstanceId, DraftId, OperationId, ProjectId, ReceiptId,
    Sequence, Sha256Digest, StreamId,
};
use unleash_platform::{PlatformError, bind_private_unix_listener, ensure_private_rendezvous_dir};
use unleash_protocol::dto::WorkflowVersionProjection;
use unleash_protocol::workflow_validation::{
    WorkflowCatalogueSnapshotRef, WorkflowValidationBounds, WorkflowValidationProfile,
    WorkflowValidationStatus,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, ErrorCode, EventCursor, HelloRequest, HelloResponse, IpcError,
    MAX_FRAME_BYTES, ProtocolVersion, QueryEnvelope, QueryResponse, ReceiptState, RetryClass,
    WorkflowDraftProjection, WorkflowValidationProjection, from_json_str_strict,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

static NEXT_UUID_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_v4() -> Uuid {
    let seq = NEXT_UUID_SEQ.fetch_add(1, Ordering::Relaxed);
    Uuid::from_u128((0x0000_0000_4000_8000_u128 << 64) | u128::from(seq))
}

const UNLEASH_REVISION: &str = "2cc63595453d02f26cd0a8c17d5e8a61de40f295";
const FIXTURE_WORKFLOW: &str = "{\n  \"schema_version\": \"unleash.workflow.v1.2\",\n  \"workflow_id\": \"abc\",\n  \"version\": 1,\n  \"name\": \"Fixture v2\",\n  \"description\": \"Definition locale de qualification\",\n  \"model_policy\": \"local_only\",\n  \"bindings\": {},\n  \"budget\": {\n    \"max_duration_seconds\": 60,\n    \"max_step_activations\": 4,\n    \"max_llm_calls\": 4,\n    \"max_output_tokens\": 4096,\n    \"max_cost_microusd\": 10000,\n    \"max_agent_executions\": 1,\n    \"max_concurrent_action_executions\": 1\n  },\n  \"body\": {\n    \"id\": \"root\",\n    \"kind\": \"fail\",\n    \"code\": \"FIXTURE_DONE\",\n    \"message\": \"Fin fixture\"\n  },\n  \"completion\": {\n    \"success_when\": {\n      \"op\": \"exists\",\n      \"path\": \"/results/root/status\"\n    }\n  }\n}";
const FIXTURE_WORKFLOW_SUCCEEDED: &str = "{\n  \"schema_version\": \"unleash.workflow.v1.2\",\n  \"workflow_id\": \"abc\",\n  \"version\": 1,\n  \"name\": \"Fixture v2 Succes\",\n  \"description\": \"Definition locale reussie\",\n  \"model_policy\": \"local_only\",\n  \"bindings\": {},\n  \"budget\": {\n    \"max_duration_seconds\": 60,\n    \"max_step_activations\": 4,\n    \"max_llm_calls\": 0,\n    \"max_output_tokens\": 0,\n    \"max_cost_microusd\": 0,\n    \"max_agent_executions\": 0,\n    \"max_concurrent_action_executions\": 1\n  },\n  \"body\": {\n    \"id\": \"root\",\n    \"kind\": \"sequence\",\n    \"steps\": [\n      {\n        \"id\": \"step_observe\",\n        \"kind\": \"action\",\n        \"operation\": { \"id\": \"demo.data.observe\", \"version\": 1 },\n        \"contract_profile\": { \"id\": \"demo.contract.observe\", \"version\": 1 },\n        \"scope_key\": \"implementation\",\n        \"inputs\": { \"label\": { \"source\": \"literal\", \"value\": \"ok\" } },\n        \"timeout_seconds\": 30,\n        \"max_attempts\": 1,\n        \"retry_policy\": \"never\"\n      }\n    ]\n  },\n  \"completion\": {\n    \"success_when\": {\n      \"op\": \"eq\",\n      \"path\": \"/results/root/status\",\n      \"value\": \"succeeded\"\n    }\n  }\n}";

fn now_unix_secs() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

struct PkiBundle {
    _dir: tempfile::TempDir,
    ca_pem_path: PathBuf,
    ca_pem: String,
    client_cert_path: PathBuf,
    client_key_path: PathBuf,
    client_cert_pem: String,
    client_key_pem: String,
    bearer_dir: PathBuf,
    bearer_token_path: PathBuf,
    server_config_mtls: Arc<ServerConfig>,
    server_config_tls_only: Arc<ServerConfig>,
}

impl PkiBundle {
    fn generate() -> Self {
        let dir = local_test_dir("v2-pki").unwrap();
        let root = dir.path().to_path_buf();
        let openssl = if Path::new("/usr/bin/openssl").is_file() {
            "/usr/bin/openssl"
        } else {
            "openssl"
        };
        let run_ssl = |args: &[&str]| {
            let out = Command::new(openssl)
                .args(args)
                .current_dir(&root)
                .output()
                .expect("openssl invocation");
            assert!(
                out.status.success(),
                "openssl {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        let gen_key = |name: &str| {
            run_ssl(&[
                "ecparam",
                "-name",
                "prime256v1",
                "-genkey",
                "-noout",
                "-out",
                name,
            ]);
            std::fs::set_permissions(root.join(name), PermissionsExt::from_mode(0o600)).unwrap();
        };

        std::fs::write(
            root.join("ext.cnf"),
            "[req]\ndistinguished_name=dn\n[dn]\n\
             [ca]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n\
             [server]\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n\
             [client]\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=clientAuth\n",
        )
        .unwrap();

        gen_key("ca.key");
        run_ssl(&[
            "req",
            "-new",
            "-x509",
            "-key",
            "ca.key",
            "-out",
            "ca.crt",
            "-days",
            "1",
            "-subj",
            "/CN=AIFM-V2-CA",
            "-config",
            "ext.cnf",
            "-extensions",
            "ca",
        ]);
        run_ssl(&["x509", "-in", "ca.crt", "-outform", "DER", "-out", "ca.der"]);

        let sign = |name: &str, ext: &str| {
            let key = format!("{name}.key");
            let csr = format!("{name}.csr");
            let crt = format!("{name}.crt");
            let subj = format!("/CN={name}");
            gen_key(&key);
            run_ssl(&[
                "req", "-new", "-key", &key, "-out", &csr, "-subj", &subj, "-config", "ext.cnf",
            ]);
            run_ssl(&[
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
                "1",
                "-sha256",
                "-extfile",
                "ext.cnf",
                "-extensions",
                ext,
            ]);
        };

        sign("server", "server");
        run_ssl(&[
            "x509",
            "-in",
            "server.crt",
            "-outform",
            "DER",
            "-out",
            "server.der",
        ]);
        run_ssl(&[
            "pkcs8",
            "-topk8",
            "-nocrypt",
            "-in",
            "server.key",
            "-outform",
            "DER",
            "-out",
            "server.key.der",
        ]);
        sign("client", "client");

        let ca_pem = std::fs::read_to_string(root.join("ca.crt")).unwrap();
        let client_cert_pem = std::fs::read_to_string(root.join("client.crt")).unwrap();
        let client_key_pem = std::fs::read_to_string(root.join("client.key")).unwrap();

        let bearer_dir = root.join("bearer-mount");
        std::fs::create_dir_all(bearer_dir.join("..v1")).unwrap();
        std::fs::write(bearer_dir.join("..v1/token"), b"token-v1\n").unwrap();
        std::fs::set_permissions(
            bearer_dir.join("..v1/token"),
            PermissionsExt::from_mode(0o440),
        )
        .unwrap();
        std::os::unix::fs::symlink("..v1", bearer_dir.join("..data")).unwrap();
        let bearer_token_path = bearer_dir.join("token");
        std::os::unix::fs::symlink("..data/token", &bearer_token_path).unwrap();

        let ca_der = CertificateDer::from(std::fs::read(root.join("ca.der")).unwrap());
        let mut client_roots = RootCertStore::empty();
        client_roots.add(ca_der).unwrap();

        let provider = Arc::new(aws_lc_rs::default_provider());
        let verifier = WebPkiClientVerifier::builder_with_provider(
            Arc::new(client_roots),
            Arc::clone(&provider),
        )
        .build()
        .unwrap();

        let server_cert = CertificateDer::from(std::fs::read(root.join("server.der")).unwrap());
        let server_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            std::fs::read(root.join("server.key.der")).unwrap(),
        ));

        let mtls_cfg = ServerConfig::builder_with_provider(Arc::clone(&provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![server_cert.clone()], server_key.clone_key())
            .unwrap();

        let tls_only_cfg = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![server_cert], server_key)
            .unwrap();

        Self {
            _dir: dir,
            ca_pem_path: root.join("ca.crt"),
            ca_pem,
            client_cert_path: root.join("client.crt"),
            client_key_path: root.join("client.key"),
            client_cert_pem,
            client_key_pem,
            bearer_dir,
            bearer_token_path,
            server_config_mtls: Arc::new(mtls_cfg),
            server_config_tls_only: Arc::new(tls_only_cfg),
        }
    }

    fn rotate_bearer(&self, next_token: &str) {
        let v2_dir = self.bearer_dir.join("..v2");
        std::fs::create_dir_all(&v2_dir).unwrap();
        let tok_file = v2_dir.join("token");
        std::fs::write(&tok_file, format!("{next_token}\n")).unwrap();
        std::fs::set_permissions(&tok_file, PermissionsExt::from_mode(0o400)).unwrap();
        let tmp_link = self.bearer_dir.join("..data_tmp");
        let _ = std::fs::remove_file(&tmp_link);
        std::os::unix::fs::symlink("..v2", &tmp_link).unwrap();
        std::fs::rename(&tmp_link, self.bearer_dir.join("..data")).unwrap();
    }
}

struct MockIpcState {
    authority_generation: AuthorityGeneration,
    stream_id: StreamId,
    projects: HashMap<ProjectId, Value>,
    drafts: HashMap<DraftId, WorkflowDraftProjection>,
    validations: HashMap<Uuid, WorkflowValidationProjection>,
    versions: HashMap<String, WorkflowVersionProjection>,
    version_body_kinds: HashMap<String, String>,
    runs: HashMap<Uuid, Value>,
    run_starts: usize,
    forced_run_state: Option<String>,
}

impl MockIpcState {
    fn new() -> Self {
        Self {
            authority_generation: AuthorityGeneration::from_uuid(Uuid::from_u128(0xA110_0001)),
            stream_id: StreamId::from_uuid(Uuid::from_u128(0x57E0_0001)),
            projects: HashMap::new(),
            drafts: HashMap::new(),
            validations: HashMap::new(),
            versions: HashMap::new(),
            version_body_kinds: HashMap::new(),
            runs: HashMap::new(),
            run_starts: 0,
            forced_run_state: None,
        }
    }
}

struct MockIpcDaemon {
    _dir: tempfile::TempDir,
    rendezvous_dir: PathBuf,
    data_root: PathBuf,
    state: Arc<Mutex<MockIpcState>>,
    stop: Option<oneshot::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl MockIpcDaemon {
    fn start() -> Self {
        let dir = local_test_dir("v2-ipc").unwrap();
        let rdv = dir.path().join("rdv");
        let data = dir.path().join("data");
        ensure_private_rendezvous_dir(&rdv).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let socket_path = rdv.join("daemon.sock");
        let std_listener = bind_private_unix_listener(&socket_path).unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let listener = UnixListener::from_std(std_listener).unwrap();
        let state = Arc::new(Mutex::new(MockIpcState::new()));
        let state_bg = Arc::clone(&state);
        let (tx, mut rx) = oneshot::channel();
        let handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut rx => break,
                    accept_res = listener.accept() => {
                        let Ok((stream, _)) = accept_res else { break; };
                        let st = Arc::clone(&state_bg);
                        tokio::spawn(async move {
                            let _ = handle_ipc_conn(stream, st).await;
                        });
                    }
                }
            }
        });
        Self {
            _dir: dir,
            rendezvous_dir: rdv,
            data_root: data,
            state,
            stop: Some(tx),
            handle: Some(handle),
        }
    }
}

impl Drop for MockIpcDaemon {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(h) = self.handle.take() {
            h.abort();
        }
    }
}

async fn read_ipc_frame(stream: &mut UnixStream) -> std::io::Result<Option<String>> {
    let mut header = [0_u8; 4];
    match stream.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes(header) as usize;
    let mut body = vec![0_u8; len];
    stream.read_exact(&mut body).await?;
    Ok(Some(String::from_utf8(body).unwrap()))
}

async fn write_ipc_frame(stream: &mut UnixStream, value: &Value) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value).unwrap();
    let len = u32::try_from(bytes.len()).unwrap();
    stream.write_all(&len.to_be_bytes()).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await
}

async fn handle_ipc_conn(
    mut stream: UnixStream,
    state: Arc<Mutex<MockIpcState>>,
) -> std::io::Result<()> {
    let Some(hello_raw) = read_ipc_frame(&mut stream).await? else {
        return Ok(());
    };
    let _hello_req: HelloRequest = from_json_str_strict(&hello_raw).unwrap();
    let hello_resp = {
        let st = state.lock().unwrap();
        HelloResponse {
            protocol_version: ProtocolVersion,
            authority_generation: st.authority_generation,
            daemon_epoch: DaemonEpoch::new(1),
            daemon_instance_id: DaemonInstanceId::from_uuid(Uuid::from_u128(0xD001)),
            stream_id: st.stream_id,
            max_frame_bytes: u32::try_from(MAX_FRAME_BYTES).unwrap(),
            suggested_segment_bytes: 32 * 1024,
            idempotency_retention_seconds: 604_800,
            capabilities: vec![String::from("core_v2")],
        }
    };
    write_ipc_frame(&mut stream, &serde_json::to_value(hello_resp).unwrap()).await?;

    while let Some(raw) = read_ipc_frame(&mut stream).await? {
        if let Ok(cmd) = from_json_str_strict::<CommandEnvelope>(&raw) {
            let reply = process_mock_command(&mut state.lock().unwrap(), &cmd);
            write_ipc_frame(&mut stream, &serde_json::to_value(reply).unwrap()).await?;
        } else if let Ok(query) = from_json_str_strict::<QueryEnvelope>(&raw) {
            let reply = process_mock_query(&state.lock().unwrap(), &query);
            let val = match reply {
                Ok(ok) => serde_json::to_value(ok).unwrap(),
                Err(err) => serde_json::to_value(err).unwrap(),
            };
            write_ipc_frame(&mut stream, &val).await?;
        }
    }
    Ok(())
}

fn process_mock_command(st: &mut MockIpcState, cmd: &CommandEnvelope) -> CommandReceipt {
    let mut result_ref: Option<String> = None;
    match cmd.command_type.as_str() {
        "CreateProject" => {
            let pid = cmd.project_id.unwrap();
            st.projects.insert(
                pid,
                json!({
                    "project_id": pid,
                    "revision": 1,
                    "name": cmd.payload.get("name").cloned().unwrap_or(json!("aifm")),
                }),
            );
        }
        "CreateWorkflowDraft" => {
            let pid = cmd.project_id.unwrap();
            let did = DraftId::from_uuid(cmd.aggregate_id);
            let text = cmd
                .payload
                .get("source")
                .and_then(|s| s.get("text"))
                .and_then(Value::as_str)
                .unwrap()
                .to_owned();
            let text_hash = Sha256Digest::from_bytes(text.as_bytes());
            st.drafts.insert(
                did,
                WorkflowDraftProjection {
                    project_id: pid,
                    draft_id: did,
                    revision: cmd.expected_revision.next(),
                    text,
                    text_hash,
                },
            );
        }
        "ValidateWorkflowDraft" => {
            let pid = cmd.project_id.unwrap();
            let did_str = cmd.payload.get("draft_id").and_then(Value::as_str).unwrap();
            let did = DraftId::from_uuid(Uuid::parse_str(did_str).unwrap());
            let draft = st.drafts.get(&did).unwrap().clone();
            let parsed_doc: Value = from_json_str_strict(&draft.text).unwrap();
            let canonical_bytes = canonical_ascii_json_bytes(&parsed_doc).unwrap();
            let normalized_digest = Sha256Digest::from_bytes(&canonical_bytes);
            st.validations.insert(
                cmd.aggregate_id,
                WorkflowValidationProjection {
                    schema_version: 1,
                    project_id: pid,
                    validation_report_id: cmd.aggregate_id,
                    draft_id: did,
                    draft_revision: draft.revision,
                    draft_digest: draft.text_hash,
                    catalogue_snapshot_ref: WorkflowCatalogueSnapshotRef {
                        schema_version: 1,
                        digest: Sha256Digest::from_bytes(b"catalogue-v1"),
                    },
                    compiler_version: String::from("1.2.0"),
                    workflow_profile: Some(WorkflowValidationProfile::V1_2),
                    status: WorkflowValidationStatus::Valid,
                    diagnostics: Vec::new(),
                    diagnostics_truncated: false,
                    bounds: Some(WorkflowValidationBounds {
                        activation_upper_bound: 4,
                        max_step_activations: 4,
                        max_agent_executions: 1,
                        max_concurrent_action_executions: 1,
                    }),
                    required_capabilities: Some(Vec::new()),
                    normalized_digest: Some(normalized_digest),
                },
            );
        }
        "PublishWorkflowVersion" => {
            let pid = cmd.project_id.unwrap();
            let wvid = next_v4();
            let wvid_str = wvid.hyphenated().to_string();
            let norm_str = cmd
                .payload
                .get("normalized_digest")
                .and_then(Value::as_str)
                .unwrap();
            let norm: Sha256Digest = norm_str.parse().unwrap();
            let val_id = cmd
                .payload
                .get("validation_report_id")
                .and_then(Value::as_str)
                .unwrap()
                .to_owned();
            let wf_id = cmd
                .payload
                .get("workflow_id")
                .and_then(Value::as_str)
                .unwrap()
                .to_owned();
            let prev_v = cmd
                .payload
                .get("expected_previous_version")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let next_ver = u32::try_from(prev_v + 1).unwrap();
            st.versions.retain(|_, v| {
                !(v.publication_project_id == Some(pid)
                    && v.workflow_id == wf_id
                    && v.version == next_ver)
            });
            let body_kind = st
                .validations
                .get(&Uuid::parse_str(&val_id).unwrap())
                .and_then(|val| st.drafts.get(&val.draft_id))
                .and_then(|draft| from_json_str_strict::<Value>(&draft.text).ok())
                .and_then(|doc| {
                    doc.get("body")
                        .and_then(|b| b.get("kind"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| String::from("fail"));
            st.version_body_kinds.insert(wvid_str.clone(), body_kind);
            st.versions.insert(
                wvid_str.clone(),
                WorkflowVersionProjection {
                    workflow_version_id: wvid_str.clone(),
                    workflow_id: wf_id,
                    version: next_ver,
                    schema_version: 1,
                    visibility: String::from("published"),
                    content_hash: norm,
                    validation_report_id: Some(val_id),
                    publication_project_id: Some(pid),
                    created_at_ms: 1_767_225_600_000,
                },
            );
            result_ref = Some(format!("workflow-version:{wvid_str}"));
        }
        "AssignMission" => {
            let scope_digest = Sha256Digest::from_bytes(cmd.aggregate_id.as_bytes());
            result_ref = Some(format!("mission-scope:{}", scope_digest.as_prefixed_str()));
        }
        "CreateRun" => {
            let pid = cmd.project_id.unwrap();
            let run_id = cmd.aggregate_id;
            let src = cmd.payload.get("source").unwrap();
            let wf_id = src.get("id").and_then(Value::as_str).unwrap().to_owned();
            let ver = u32::try_from(src.get("version").and_then(Value::as_u64).unwrap()).unwrap();
            let norm = src
                .get("digest")
                .and_then(Value::as_str)
                .unwrap()
                .to_owned();
            let wvid = st
                .versions
                .values()
                .find(|v| {
                    v.publication_project_id == Some(pid)
                        && v.workflow_id == wf_id
                        && v.version == ver
                        && v.content_hash.as_prefixed_str() == norm
                })
                .map(|v| v.workflow_version_id.clone())
                .unwrap();
            st.runs.insert(
                run_id,
                json!({
                    "run_id": run_id.hyphenated().to_string(),
                    "state": "created",
                    "definition_hash": norm,
                    "workflow_version_id": wvid,
                }),
            );
        }
        "StartRun" => {
            st.run_starts += 1;
            let forced = st.forced_run_state.take();
            let body_kind = st
                .runs
                .get(&cmd.aggregate_id)
                .and_then(|r| r.get("workflow_version_id").and_then(Value::as_str))
                .and_then(|wvid| st.version_body_kinds.get(wvid))
                .cloned()
                .unwrap_or_else(|| String::from("fail"));
            let derived_state = forced.unwrap_or_else(|| match body_kind.as_str() {
                "sequence" | "action" | "parallel" | "choice" | "for_each" | "succeed" => {
                    String::from("completed")
                }
                _ => String::from("failed"),
            });
            if let Some(run) = st.runs.get_mut(&cmd.aggregate_id) {
                run.as_object_mut()
                    .unwrap()
                    .insert(String::from("state"), json!(derived_state));
            }
        }
        _ => {}
    }

    let mut rcpt: CommandReceipt = from_json_str_strict(
        r#"{
            "receipt_id": "00000000-4000-8000-0000-000000000ec1",
            "command_id": "00000000-4000-8000-0000-000000000c01",
            "accepted_at": "2026-12-06T20:00:00Z",
            "aggregate_id": "00000000-4000-8000-0000-000000000a01",
            "new_revision": 1,
            "operation_id": null,
            "state": "completed",
            "event_cursor": {"stream_id": "00000000-4000-8000-0000-00000000057e", "sequence": 1}
        }"#,
    )
    .unwrap();
    rcpt.receipt_id = ReceiptId::from_uuid(next_v4());
    rcpt.command_id = cmd.command_id;
    rcpt.aggregate_id = cmd.aggregate_id;
    rcpt.new_revision = cmd.expected_revision.next();
    rcpt.operation_id = Some(OperationId::from_uuid(next_v4()));
    rcpt.state = ReceiptState::Completed;
    rcpt.event_cursor = EventCursor::new(st.stream_id, Sequence::new(1));
    rcpt.result_ref = result_ref;
    rcpt
}

fn process_mock_query(st: &MockIpcState, q: &QueryEnvelope) -> Result<QueryResponse, IpcError> {
    let watermark = Some(EventCursor::new(st.stream_id, Sequence::new(1)));
    let result = match q.query_type.as_str() {
        "GetDaemonStatus" => json!({ "mode": "ready" }),
        "GetProject" => {
            let pid = q.project_id.unwrap();
            st.projects.get(&pid).cloned().ok_or_else(|| {
                IpcError::new(
                    ErrorCode::NotFoundOrHidden,
                    None,
                    "missing project",
                    RetryClass::Never,
                )
            })?
        }
        "GetWorkflowDraft" => {
            let did = DraftId::from_uuid(
                Uuid::parse_str(q.payload.get("draft_id").and_then(Value::as_str).unwrap())
                    .unwrap(),
            );
            serde_json::to_value(st.drafts.get(&did).unwrap()).unwrap()
        }
        "GetWorkflowValidation" => {
            let vid = Uuid::parse_str(
                q.payload
                    .get("validation_report_id")
                    .and_then(Value::as_str)
                    .unwrap(),
            )
            .unwrap();
            serde_json::to_value(st.validations.get(&vid).unwrap()).unwrap()
        }
        "GetWorkflowVersion" => {
            let wvid = q
                .payload
                .get("workflow_version_id")
                .and_then(Value::as_str)
                .unwrap();
            serde_json::to_value(st.versions.get(wvid).unwrap()).unwrap()
        }
        "GetRun" => {
            let rid =
                Uuid::parse_str(q.payload.get("run_id").and_then(Value::as_str).unwrap()).unwrap();
            st.runs.get(&rid).unwrap().clone()
        }
        other => panic!("unexpected IPC query: {other}"),
    };
    Ok(QueryResponse {
        request_id: q.request_id,
        watermark,
        result,
    })
}

#[derive(Clone)]
struct MissionSpec {
    mission_id: Uuid,
    attempt_id: Uuid,
    tenant_id: Uuid,
    project_id: Uuid,
    run_id: Uuid,
    installation_id: Uuid,
    admission_id: Uuid,
    is_v2: bool,
    mission_kind: MissionKind,
    allow_external: Option<bool>,
    model_policy: Option<WorkerModelPolicy>,
    egress_profile: Option<String>,
    use_failing_workflow: bool,
}

enum ResumeMockReply {
    Ok(Value),
    Error(u16, String, bool),
}

#[allow(clippy::struct_excessive_bools)]
struct MockAifmV2State {
    expected_bearer: String,
    missions: HashMap<(String, String), MissionSpec>,
    acks: HashMap<(String, String), Value>,
    claims: HashMap<String, String>,
    artifacts: HashMap<String, (String, Value)>,
    drop_next_artifact_response: bool,
    events: Vec<Value>,
    checkpoints: HashMap<String, Value>,
    resume_contexts: HashMap<String, ResumeMockReply>,
    shards: HashMap<String, Value>,
    shard_circuit_breakers: HashMap<String, Value>,
    committed_items: HashMap<String, u32>,
    batch_reports: HashMap<String, String>,
    batch_report_receipts: HashMap<(String, String), Value>,
    batch_report_submissions: Vec<(String, String, Vec<u8>)>,
    drop_next_batch_report_after_commit: bool,
    drop_next_batch_report_before_commit: bool,
    batch_report_read_override: Option<Value>,
    batch_report_read_unavailable: bool,
    batch_report_read_calls: usize,
    consumed_nonces: std::collections::HashSet<String>,
    next_tool_proxy_outcome: Option<ToolExecutionOutcome>,
    next_tool_proxy_error: Option<(u16, String, bool)>,
    next_tool_proxy_replayed_original_cid: Option<String>,
    v2_idempotency_cache: HashMap<(String, String), (String, Vec<u8>)>,
    force_next_body_correlation_id: Option<String>,
    next_llm_error: Option<(u16, String, bool)>,
    next_event_error: Option<(u16, String, bool)>,
    enforce_monotonic_event_seq: bool,
    last_event_seq_by_mission: HashMap<String, u64>,
    revoked_missions: std::collections::HashSet<String>,
    stale_attempt_fence: bool,
    llm_relay_calls: usize,
    tool_proxy_calls: usize,
    drop_next_tool_proxy_response: bool,
    pairing_allow_external_override: Option<bool>,
    pairing_expired: bool,
    pairing_oversize_mode: Option<PairingOversizeMode>,
    requests_seen: Vec<String>,
    v2_headers_verified: usize,
    server_origin: String,
    pki_ca: String,
    pki_cert: String,
    pki_key: String,
}

impl MockAifmV2State {
    fn new(pki: &PkiBundle, origin: String) -> Self {
        Self {
            expected_bearer: String::from("token-v1"),
            missions: HashMap::new(),
            acks: HashMap::new(),
            claims: HashMap::new(),
            artifacts: HashMap::new(),
            drop_next_artifact_response: false,
            events: Vec::new(),
            checkpoints: HashMap::new(),
            resume_contexts: HashMap::new(),
            shards: HashMap::new(),
            shard_circuit_breakers: HashMap::new(),
            committed_items: HashMap::new(),
            batch_reports: HashMap::new(),
            batch_report_receipts: HashMap::new(),
            batch_report_submissions: Vec::new(),
            drop_next_batch_report_after_commit: false,
            drop_next_batch_report_before_commit: false,
            batch_report_read_override: None,
            batch_report_read_unavailable: false,
            batch_report_read_calls: 0,
            consumed_nonces: std::collections::HashSet::new(),
            next_tool_proxy_outcome: None,
            next_tool_proxy_error: None,
            next_tool_proxy_replayed_original_cid: None,
            v2_idempotency_cache: HashMap::new(),
            force_next_body_correlation_id: None,
            next_llm_error: None,
            next_event_error: None,
            enforce_monotonic_event_seq: false,
            last_event_seq_by_mission: HashMap::new(),
            revoked_missions: std::collections::HashSet::new(),
            stale_attempt_fence: false,
            llm_relay_calls: 0,
            tool_proxy_calls: 0,
            drop_next_tool_proxy_response: false,
            pairing_allow_external_override: None,
            pairing_expired: false,
            pairing_oversize_mode: None,
            requests_seen: Vec::new(),
            v2_headers_verified: 0,
            server_origin: origin,
            pki_ca: pki.ca_pem.clone(),
            pki_cert: pki.client_cert_pem.clone(),
            pki_key: pki.client_key_pem.clone(),
        }
    }
}

struct MockAifmV2Server {
    origin: String,
    state: Arc<Mutex<MockAifmV2State>>,
    handle: JoinHandle<()>,
}

impl MockAifmV2Server {
    async fn start(pki: &PkiBundle, tls_only_for_pairing: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let origin = format!("https://127.0.0.1:{}", addr.port());
        let state = Arc::new(Mutex::new(MockAifmV2State::new(pki, origin.clone())));
        let acceptor = if tls_only_for_pairing {
            TlsAcceptor::from(Arc::clone(&pki.server_config_tls_only))
        } else {
            TlsAcceptor::from(Arc::clone(&pki.server_config_mtls))
        };
        let state_bg = Arc::clone(&state);
        let handle = tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let acc = acceptor.clone();
                let st = Arc::clone(&state_bg);
                tokio::spawn(async move {
                    if let Ok(mut tls) = acc.accept(tcp).await {
                        let _ = serve_http_requests(&mut tls, st).await;
                    }
                });
            }
        });
        Self {
            origin,
            state,
            handle,
        }
    }
}

impl Drop for MockAifmV2Server {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn read_http_request<S: AsyncReadExt + Unpin>(
    stream: &mut S,
) -> std::io::Result<Option<(String, HashMap<String, String>, Vec<u8>)>> {
    let mut buf = Vec::new();
    let mut tmp = [0_u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = std::str::from_utf8(&buf[..header_end]).unwrap();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap().to_owned();
    let path = parts.next().unwrap().to_owned();
    let mut headers = HashMap::new();
    headers.insert(String::from(":method"), method);
    let mut content_len = 0_usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let vt = v.trim().to_owned();
            if kl == "content-length" {
                content_len = vt.parse().unwrap_or(0);
            }
            headers.insert(kl, vt);
        }
    }
    let mut body = buf[(header_end + 4)..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_len);
    Ok(Some((path, headers, body)))
}

async fn send_http_response<S: AsyncWriteExt + Unpin>(
    stream: &mut S,
    status: u16,
    reason: &str,
    sha_header_name: Option<&str>,
    correlation_id: Option<&str>,
    no_store: bool,
    body: &[u8],
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    if no_store {
        head.push_str("Cache-Control: no-store\r\n");
    }
    if let Some(cid) = correlation_id {
        let _ = write!(head, "X-Correlation-Id: {cid}\r\n");
    }
    if let Some(hdr) = sha_header_name {
        let hex_digest = sha256_hex(body);
        let _ = write!(head, "{hdr}: sha256:{hex_digest}\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await
}

fn is_v2_route(path: &str) -> bool {
    matches!(
        path,
        "/internal/v1/worker-missions/llm-relay"
            | "/internal/v1/worker-missions/artifacts"
            | "/internal/v1/worker-missions/events"
            | "/internal/v1/worker-missions/checkpoint"
            | "/internal/v1/worker-missions/resume-context"
            | "/internal/v1/worker-missions/tool-proxy/execute"
            | "/internal/v1/worker-missions/shard-context"
            | "/internal/v1/worker-missions/item-commit"
            | "/internal/v1/worker-missions/batch-report"
    ) || path.starts_with("/internal/v1/worker-missions/shards/")
}

fn v2_error_reply(
    status: u16,
    code: &str,
    message: &str,
    correlation_id: &str,
    retryable: bool,
) -> HttpReplyAction {
    let reason = match status {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        409 => "Conflict",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let err_body = serde_json::to_vec(&json!({
        "code": code,
        "message": message,
        "correlation_id": correlation_id,
        "retryable": retryable,
    }))
    .unwrap();
    HttpReplyAction::Respond {
        status,
        reason,
        sha_header: None,
        correlation_id: Some(correlation_id.to_owned()),
        no_store: true,
        body: err_body,
    }
}

async fn serve_http_requests<S: AsyncReadExt + AsyncWriteExt + Unpin>(
    stream: &mut S,
    state: Arc<Mutex<MockAifmV2State>>,
) -> std::io::Result<()> {
    while let Some((path, headers, body)) = read_http_request(stream).await? {
        let action = {
            let mut st = state.lock().unwrap();
            st.requests_seen.push(path.clone());
            if path == "/v1/account/personal-workers/pairings/claim" {
                dispatch_aifm_v2_route(&mut st, &path, &headers, &body)
            } else {
                let expected = format!("Bearer {}", st.expected_bearer);
                if headers.get("authorization").map(String::as_str) == Some(expected.as_str()) {
                    dispatch_aifm_v2_route(&mut st, &path, &headers, &body)
                } else if is_v2_route(&path) {
                    let cid = headers
                        .get("x-correlation-id")
                        .cloned()
                        .unwrap_or_else(|| next_v4().hyphenated().to_string());
                    v2_error_reply(401, "TOKEN_EXPIRED", "unauthorized", &cid, false)
                } else {
                    let err_body = serde_json::to_vec(&json!({
                        "schema_version": "aifm.worker-mission-error.v1",
                        "code": "TOKEN_EXPIRED",
                        "retryable": false
                    }))
                    .unwrap();
                    HttpReplyAction::Respond {
                        status: 401,
                        reason: "Unauthorized",
                        sha_header: None,
                        correlation_id: None,
                        no_store: false,
                        body: err_body,
                    }
                }
            }
        };
        match action {
            HttpReplyAction::DropConnection => return Ok(()),
            HttpReplyAction::Respond {
                status,
                reason,
                sha_header,
                correlation_id,
                no_store,
                body: resp_body,
            } => {
                send_http_response(
                    stream,
                    status,
                    reason,
                    sha_header,
                    correlation_id.as_deref(),
                    no_store,
                    &resp_body,
                )
                .await?;
            }
            HttpReplyAction::PairingOversize(mode) => {
                match mode {
                    PairingOversizeMode::DeclaredContentLength64MibUnfinished => {
                        let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 67108864\r\n\r\n";
                        stream.write_all(head.as_bytes()).await?;
                        stream.write_all(&vec![b' '; 256]).await?;
                        stream.flush().await?;
                    }
                    PairingOversizeMode::ChunkedStreamExceedingMaxUnfinished => {
                        let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n";
                        stream.write_all(head.as_bytes()).await?;
                        let chunk = vec![b'x'; 64 * 1024];
                        let chunk_hdr = format!("{:x}\r\n", chunk.len());
                        // Send 3 MiB (> MAX_MANIFEST_BYTES = 2 MiB) without terminal 0-chunk.
                        for _ in 0..48 {
                            if stream.write_all(chunk_hdr.as_bytes()).await.is_err() {
                                return Ok(());
                            }
                            if stream.write_all(&chunk).await.is_err() {
                                return Ok(());
                            }
                            if stream.write_all(b"\r\n").await.is_err() {
                                return Ok(());
                            }
                        }
                        let _ = stream.flush().await;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                return Ok(());
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum PairingOversizeMode {
    DeclaredContentLength64MibUnfinished,
    ChunkedStreamExceedingMaxUnfinished,
}

enum HttpReplyAction {
    DropConnection,
    PairingOversize(PairingOversizeMode),
    Respond {
        status: u16,
        reason: &'static str,
        sha_header: Option<&'static str>,
        correlation_id: Option<String>,
        no_store: bool,
        body: Vec<u8>,
    },
}

fn respond_v1(
    status: u16,
    reason: &'static str,
    sha_header: Option<&'static str>,
    body: Vec<u8>,
) -> HttpReplyAction {
    HttpReplyAction::Respond {
        status,
        reason,
        sha_header,
        correlation_id: None,
        no_store: false,
        body,
    }
}

fn respond_v2(
    status: u16,
    reason: &'static str,
    correlation_id: &str,
    body: Vec<u8>,
) -> HttpReplyAction {
    HttpReplyAction::Respond {
        status,
        reason,
        sha_header: Some("X-AIFM-Receipt-SHA256"),
        correlation_id: Some(correlation_id.to_owned()),
        no_store: true,
        body,
    }
}

fn verify_v2_request_headers(
    st: &mut MockAifmV2State,
    headers: &HashMap<String, String>,
    req_val: &Value,
) -> Result<(String, String, String), HttpReplyAction> {
    let cid = headers.get("x-correlation-id").cloned().ok_or_else(|| {
        v2_error_reply(
            400,
            "INVALID_REQUEST",
            "missing X-Correlation-Id",
            &next_v4().hyphenated().to_string(),
            false,
        )
    })?;
    assert!(
        Uuid::parse_str(&cid).is_ok() && cid == cid.to_ascii_lowercase(),
        "X-Correlation-Id must be canonical lowercase UUID: {cid}"
    );
    let idem = headers.get("idempotency-key").cloned().ok_or_else(|| {
        v2_error_reply(
            400,
            "INVALID_REQUEST",
            "missing Idempotency-Key",
            &cid,
            false,
        )
    })?;
    assert!(
        !idem.is_empty() && idem.len() <= 128 && idem.bytes().all(|b| (0x21..=0x7E).contains(&b)),
        "invalid Idempotency-Key: {idem}"
    );
    let digest = headers.get("x-request-digest").cloned().ok_or_else(|| {
        v2_error_reply(
            400,
            "INVALID_REQUEST",
            "missing X-Request-Digest",
            &cid,
            false,
        )
    })?;
    let expected_digest = prefixed_sha256(&canonical_utf8_json_bytes(req_val).unwrap());
    assert_eq!(
        digest, expected_digest,
        "X-Request-Digest must match canonical UTF-8 JSON SHA-256"
    );
    assert!(
        headers.contains_key("content-length"),
        "Content-Length must be explicitly sent"
    );
    st.v2_headers_verified += 1;
    Ok((cid, idem, digest))
}

fn dispatch_aifm_v2_route(
    st: &mut MockAifmV2State,
    path: &str,
    headers: &HashMap<String, String>,
    body: &[u8],
) -> HttpReplyAction {
    if path.starts_with("/internal/v1/worker-missions/shards/") {
        return dispatch_attempt_receipt_get(st, path, headers, body);
    }
    let req_val: Value = from_json_str_strict(std::str::from_utf8(body).unwrap()).unwrap();
    if is_v2_route(path) {
        let (cid, idem, req_digest) = match verify_v2_request_headers(st, headers, &req_val) {
            Ok(v) => v,
            Err(reply) => return reply,
        };
        return dispatch_canonical_v2_route(st, path, &cid, &idem, &req_digest, &req_val, body);
    }
    match path {
        "/internal/v1/worker-missions/fetch" => {
            let mid = req_val["mission_id"].as_str().unwrap().to_owned();
            let aid = req_val["attempt_id"].as_str().unwrap().to_owned();
            let spec = st.missions.get(&(mid, aid)).unwrap();
            let wf_str = if spec.use_failing_workflow {
                FIXTURE_WORKFLOW
            } else {
                FIXTURE_WORKFLOW_SUCCEEDED
            };
            let wf_bytes = wf_str.as_bytes();
            let wf_b64 = BASE64_STANDARD.encode(wf_bytes);
            let wf_digest = prefixed_sha256(wf_bytes);
            let policy_digest = format!("sha256:{}", "a".repeat(64));
            let image_digest = format!("sha256:{}", "b".repeat(64));
            let mut obj = serde_json::Map::new();
            obj.insert(
                String::from("schema_version"),
                json!(if spec.is_v2 {
                    SCHEMA_MANIFEST_V2
                } else {
                    SCHEMA_MANIFEST_V1
                }),
            );
            obj.insert(
                String::from("mission"),
                json!({
                    "mission_id": spec.mission_id.hyphenated().to_string(),
                    "tenant_id": spec.tenant_id.hyphenated().to_string(),
                    "project_id": spec.project_id.hyphenated().to_string(),
                    "run_id": spec.run_id.hyphenated().to_string(),
                    "attempt_id": spec.attempt_id.hyphenated().to_string(),
                    "generation": 1,
                    "workflow": "abc",
                    "revision": 7,
                    "installation_id": spec.installation_id.hyphenated().to_string(),
                    "policy_digest": policy_digest,
                    "image_digest": image_digest,
                    "expires_at": now_unix_secs() + 600
                }),
            );
            obj.insert(
                String::from("workflow"),
                json!({
                    "name": "abc",
                    "revision": 7,
                    "digest": wf_digest,
                    "content_base64": wf_b64,
                    "published_by": Uuid::from_u128(0x88).hyphenated().to_string(),
                }),
            );
            obj.insert(
                String::from("admission_id"),
                json!(spec.admission_id.hyphenated().to_string()),
            );
            if spec.is_v2 {
                obj.insert(String::from("mission_kind"), json!(spec.mission_kind));
                if let Some(ae) = spec.allow_external {
                    obj.insert(String::from("allow_external"), json!(ae));
                }
                if let Some(mp) = spec.model_policy {
                    obj.insert(String::from("model_policy"), json!(mp));
                }
                if let Some(ref ep) = spec.egress_profile {
                    obj.insert(String::from("egress_profile"), json!(ep));
                }
            }
            let raw = serde_json::to_vec(&Value::Object(obj)).unwrap();
            respond_v1(200, "OK", Some("X-AIFM-Manifest-SHA256"), raw)
        }
        "/internal/v1/worker-missions/acknowledge" => {
            let mid = req_val["mission_id"].as_str().unwrap().to_owned();
            let aid = req_val["attempt_id"].as_str().unwrap().to_owned();
            let spec = st
                .missions
                .get(&(mid.clone(), aid.clone()))
                .unwrap()
                .clone();
            let report = &req_val["report"];
            let receipt = json!({
                "schema_version": "aifm.worker-acknowledgement.v1",
                "acknowledgement_id": req_val["acknowledgement_id"],
                "status": STATUS_WORKER_DECLARATION_RECORDED,
                "recorded_at": now_unix_secs(),
                "server_verified": {
                    "identity": {
                        "issuer": "https://issuer.local.invalid",
                        "subject": "system:serviceaccount:aifm:worker",
                        "tenant_id": spec.tenant_id.hyphenated().to_string(),
                        "installation_id": spec.installation_id.hyphenated().to_string(),
                        "instance_id": "pod-worker-01"
                    },
                    "admission_id": report["admission_id"],
                    "publication_digest": report["digest"],
                    "assignment": {
                        "mission_id": mid,
                        "attempt_id": aid,
                        "run_id": spec.run_id.hyphenated().to_string(),
                        "generation": 1,
                        "installation_id": spec.installation_id.hyphenated().to_string(),
                        "workflow": "abc",
                        "revision": 7,
                        "expires_at": report["expires_at"],
                        "policy_digest": format!("sha256:{}", "a".repeat(64)),
                        "image_digest": format!("sha256:{}", "b".repeat(64)),
                        "scope": [
                            spec.tenant_id.hyphenated().to_string(),
                            spec.project_id.hyphenated().to_string(),
                        ]
                    }
                },
                "worker_report": report
            });
            st.acks.insert((mid, aid), receipt.clone());
            let raw = serde_json::to_vec(&receipt).unwrap();
            respond_v1(200, "OK", Some("X-AIFM-Receipt-SHA256"), raw)
        }
        "/internal/v1/worker-missions/acknowledgement" => {
            let mid = req_val["mission_id"].as_str().unwrap().to_owned();
            let aid = req_val["attempt_id"].as_str().unwrap().to_owned();
            if let Some(rcpt) = st.acks.get(&(mid, aid)) {
                respond_v1(
                    200,
                    "OK",
                    Some("X-AIFM-Receipt-SHA256"),
                    serde_json::to_vec(rcpt).unwrap(),
                )
            } else {
                let err = serde_json::to_vec(&json!({
                    "schema_version": "aifm.worker-mission-error.v1",
                    "code": "ACKNOWLEDGEMENT_CONFLICT",
                    "retryable": false
                }))
                .unwrap();
                respond_v1(409, "Conflict", None, err)
            }
        }
        "/internal/v1/worker-missions/claim-start" => {
            let mid = req_val["mission_id"].as_str().unwrap();
            let aid = req_val["attempt_id"].as_str().unwrap();
            let key = format!("{mid}:{aid}");
            let disposition =
                if let std::collections::hash_map::Entry::Vacant(e) = st.claims.entry(key) {
                    e.insert(req_val["claim_id"].as_str().unwrap().to_owned());
                    StartClaimDisposition::EmitOnce
                } else {
                    StartClaimDisposition::AlreadyConsumed
                };
            let raw = serde_json::to_vec(&json!({
                "schema_version": SCHEMA_START_CLAIM_V1,
                "mission_id": req_val["mission_id"],
                "attempt_id": req_val["attempt_id"],
                "acknowledgement_id": req_val["acknowledgement_id"],
                "claim_id": req_val["claim_id"],
                "disposition": disposition,
            }))
            .unwrap();
            respond_v1(200, "OK", Some("X-AIFM-Receipt-SHA256"), raw)
        }
        "/internal/v1/worker-missions/review-context" => {
            let mid = req_val["mission_id"].as_str().unwrap().to_owned();
            let aid = req_val["attempt_id"].as_str().unwrap().to_owned();
            let spec = st.missions.get(&(mid.clone(), aid.clone())).unwrap();
            let ack = st.acks.get(&(mid.clone(), aid.clone())).unwrap();
            let claim_id = st.claims.get(&format!("{mid}:{aid}")).unwrap();
            let task = json!({
                "agent_role": "code_reviewer",
                "objective": "Review commit",
                "inputs": ["diff"],
                "tools": ["git"],
                "limits": { "network": false }
            });
            let task_digest = prefixed_sha256(&canonical_ascii_json_bytes(&task).unwrap());
            let wf_str = if spec.use_failing_workflow {
                FIXTURE_WORKFLOW
            } else {
                FIXTURE_WORKFLOW_SUCCEEDED
            };
            let wf_digest = prefixed_sha256(wf_str.as_bytes());
            let raw = serde_json::to_vec(&json!({
                "schema_version": SCHEMA_REVIEW_CONTEXT_V1,
                "mission_id": mid,
                "attempt_id": aid,
                "run_id": spec.run_id.hyphenated().to_string(),
                "generation": 1,
                "tenant_id": spec.tenant_id.hyphenated().to_string(),
                "project_id": spec.project_id.hyphenated().to_string(),
                "installation_id": spec.installation_id.hyphenated().to_string(),
                "workflow_id": "abc",
                "revision": 7,
                "workflow_digest": wf_digest,
                "policy_digest": format!("sha256:{}", "a".repeat(64)),
                "expires_at": ack["worker_report"]["expires_at"],
                "admission_id": spec.admission_id.hyphenated().to_string(),
                "dispatch_operation_id": Uuid::from_u128(0xD150).hyphenated().to_string(),
                "ticket_ref": "AIFM-V2-001",
                "source_commit": "0123456789abcdef0123456789abcdef01234567",
                "acknowledgement_id": ack["acknowledgement_id"],
                "claim_id": claim_id,
                "task": task,
                "task_digest": task_digest,
            }))
            .unwrap();
            respond_v1(200, "OK", Some("X-AIFM-Receipt-SHA256"), raw)
        }
        "/internal/v1/worker-missions/review-report" => {
            let mid = req_val["mission_id"].as_str().unwrap().to_owned();
            let aid = req_val["attempt_id"].as_str().unwrap().to_owned();
            let spec = st.missions.get(&(mid.clone(), aid.clone())).unwrap();
            let ack = st.acks.get(&(mid.clone(), aid.clone())).unwrap();
            let task = json!({
                "agent_role": "code_reviewer",
                "objective": "Review commit",
                "inputs": ["diff"],
                "tools": ["git"],
                "limits": { "network": false }
            });
            let task_digest = prefixed_sha256(&canonical_ascii_json_bytes(&task).unwrap());
            let wf_str = if spec.use_failing_workflow {
                FIXTURE_WORKFLOW
            } else {
                FIXTURE_WORKFLOW_SUCCEEDED
            };
            let wf_digest = prefixed_sha256(wf_str.as_bytes());
            let ctx = json!({
                "schema_version": SCHEMA_REVIEW_CONTEXT_V1,
                "mission_id": mid,
                "attempt_id": aid,
                "run_id": spec.run_id.hyphenated().to_string(),
                "generation": 1,
                "tenant_id": spec.tenant_id.hyphenated().to_string(),
                "project_id": spec.project_id.hyphenated().to_string(),
                "installation_id": spec.installation_id.hyphenated().to_string(),
                "workflow_id": "abc",
                "revision": 7,
                "workflow_digest": wf_digest,
                "policy_digest": format!("sha256:{}", "a".repeat(64)),
                "expires_at": ack["worker_report"]["expires_at"],
                "admission_id": spec.admission_id.hyphenated().to_string(),
                "dispatch_operation_id": Uuid::from_u128(0xD150).hyphenated().to_string(),
                "ticket_ref": req_val["ticket_ref"],
                "source_commit": req_val["source_commit"],
                "acknowledgement_id": req_val["acknowledgement_id"],
                "claim_id": req_val["claim_id"],
                "task": task,
                "task_digest": task_digest,
            });
            let raw = serde_json::to_vec(&json!({
                "schema_version": SCHEMA_REVIEW_REPORT_V1,
                "status": STATUS_WORKER_REVIEW_RECORDED,
                "context": ctx,
                "acknowledgement_id": req_val["acknowledgement_id"],
                "claim_id": req_val["claim_id"],
                "report_id": req_val["report_id"],
                "step_id": mid,
                "report_markdown": req_val["report_markdown"],
            }))
            .unwrap();
            respond_v1(200, "OK", Some("X-AIFM-Receipt-SHA256"), raw)
        }
        "/v1/account/personal-workers/pairings/claim" => {
            if let Some(mode) = st.pairing_oversize_mode {
                return HttpReplyAction::PairingOversize(mode);
            }
            let exp = if st.pairing_expired {
                now_unix_secs() - 60
            } else {
                now_unix_secs() + 86_400
            };
            let allow_ext = st.pairing_allow_external_override.unwrap_or(false);
            let raw = serde_json::to_vec(&json!({
                "schema_version": SCHEMA_HECTOR_PAIRING_CLAIM_V1,
                "account_ref": "hector-acct-local-pro",
                "tenant_id": Uuid::from_u128(0x7000_0001).hyphenated().to_string(),
                "generation": 1,
                "base_url": st.server_origin,
                "installation_id": Uuid::from_u128(0x1000_0001).hyphenated().to_string(),
                "client_cert_pem": st.pki_cert,
                "client_key_pem": st.pki_key,
                "server_ca_pem": st.pki_ca,
                "expires_at": exp,
                "allow_external": allow_ext,
            }))
            .unwrap();
            respond_v1(200, "OK", Some("X-AIFM-Receipt-SHA256"), raw)
        }
        other => panic!("unexpected AIFM path: {other}"),
    }
}

fn dispatch_canonical_v2_route(
    st: &mut MockAifmV2State,
    path: &str,
    cid: &str,
    idem: &str,
    req_digest: &str,
    req_val: &Value,
    body: &[u8],
) -> HttpReplyAction {
    match path {
        "/internal/v1/worker-missions/llm-relay" => {
            st.llm_relay_calls += 1;
            assert_eq!(
                req_val["schema_version"],
                "aifm.worker.llm-relay.request.v2"
            );
            assert!(req_val.get("idempotency_key").is_none());
            if let Some((status, code, retryable)) = st.next_llm_error.take() {
                return v2_error_reply(status, &code, "llm relay error", cid, retryable);
            }
            let cache_key = (path.to_owned(), idem.to_owned());
            if let Some((prev_digest, prev_raw)) = st.v2_idempotency_cache.get(&cache_key) {
                if prev_digest != req_digest {
                    return v2_error_reply(
                        409,
                        ERR_IDEMPOTENCY_CONFLICT,
                        "same Idempotency-Key with different digest",
                        cid,
                        false,
                    );
                }
                return respond_v2(200, "OK", cid, prev_raw.clone());
            }
            let body_cid = st
                .force_next_body_correlation_id
                .take()
                .unwrap_or_else(|| cid.to_owned());
            let raw = serde_json::to_vec(&json!({
                "schema_version": SCHEMA_LLM_RELAY_RESPONSE_V2,
                "correlation_id": body_cid,
                "mission_id": req_val["mission_id"],
                "attempt_id": req_val["attempt_id"],
                "step_id": req_val["step_id"],
                "capability": req_val["capability"],
                "provider_id": req_val.get("provider_id").and_then(Value::as_str).unwrap_or("c14-bounded-cloud"),
                "egress_class": "external_cloud",
                "accounting_status": "OBSERVED",
                "input_tokens": 24,
                "output_tokens": 12,
                "receipt_id": next_v4().hyphenated().to_string(),
                "output_text": "Relayed response from C14"
            }))
            .unwrap();
            st.v2_idempotency_cache
                .insert(cache_key, (req_digest.to_owned(), raw.clone()));
            respond_v2(200, "OK", cid, raw)
        }
        "/internal/v1/worker-missions/artifacts" => {
            assert_eq!(req_val["schema_version"], "aifm.worker.artifact.submit.v2");
            assert!(req_val.get("idempotency_key").is_none());
            let raw_b64 = req_val["content_base64"].as_str().unwrap();
            let decoded = BASE64_STANDARD.decode(raw_b64.as_bytes()).unwrap();
            assert_eq!(
                prefixed_sha256(&decoded),
                req_val["sha256"].as_str().unwrap()
            );
            if let Some((prev_digest, prev_rcpt)) = st.artifacts.get(idem) {
                if prev_digest != req_digest {
                    return v2_error_reply(
                        409,
                        ERR_IDEMPOTENCY_CONFLICT,
                        "same Idempotency-Key with different digest",
                        cid,
                        false,
                    );
                }
                // Real C12 returns the cached original JSON body verbatim (keeping the original
                // correlation_id) while setting the HTTP X-Correlation-Id header to the current cid.
                return respond_v2(200, "OK", cid, serde_json::to_vec(prev_rcpt).unwrap());
            }
            let rcpt = json!({
                "schema_version": SCHEMA_ARTIFACT_RECEIPT_V2,
                "correlation_id": cid,
                "artifact_id": next_v4().hyphenated().to_string(),
                "doc_id": next_v4().hyphenated().to_string(),
                "sha256": req_val["sha256"],
                "byte_length": decoded.len(),
                "scan_status": "CLEAN",
                "quarantined": false
            });
            st.artifacts
                .insert(idem.to_owned(), (req_digest.to_owned(), rcpt.clone()));
            if st.drop_next_artifact_response {
                st.drop_next_artifact_response = false;
                return HttpReplyAction::DropConnection;
            }
            respond_v2(201, "Created", cid, serde_json::to_vec(&rcpt).unwrap())
        }
        "/internal/v1/worker-missions/events" => {
            assert_eq!(req_val["schema_version"], "aifm.worker.event.publish.v2");
            let mid = req_val["mission_id"].as_str().unwrap().to_owned();
            if st.revoked_missions.contains(&mid) {
                return v2_error_reply(403, ERR_MISSION_REVOKED, "mission revoked", cid, false);
            }
            if let Some((status, code, retryable)) = st.next_event_error.take() {
                return v2_error_reply(status, &code, "event error", cid, retryable);
            }
            let cache_key = (path.to_owned(), idem.to_owned());
            if let Some((prev_digest, prev_raw)) = st.v2_idempotency_cache.get(&cache_key) {
                if prev_digest != req_digest {
                    return v2_error_reply(
                        409,
                        ERR_IDEMPOTENCY_CONFLICT,
                        "same Idempotency-Key with different digest",
                        cid,
                        false,
                    );
                }
                return respond_v2(200, "OK", cid, prev_raw.clone());
            }
            if st.enforce_monotonic_event_seq {
                let seq = req_val["sequence"].as_u64().unwrap();
                let last = st.last_event_seq_by_mission.get(&mid).copied().unwrap_or(0);
                if seq <= last {
                    return v2_error_reply(
                        409,
                        "EVENT_SEQUENCE_CONFLICT",
                        "Event sequence must be strictly greater than previous sequence",
                        cid,
                        false,
                    );
                }
                st.last_event_seq_by_mission.insert(mid, seq);
            }
            st.events.push(req_val.clone());
            let body_cid = st
                .force_next_body_correlation_id
                .take()
                .unwrap_or_else(|| cid.to_owned());
            let raw = serde_json::to_vec(&json!({
                "schema_version": SCHEMA_EVENT_RECEIPT_V2,
                "correlation_id": body_cid,
                "event_id": next_v4().hyphenated().to_string(),
                "sequence": req_val["sequence"],
                "accepted": true
            }))
            .unwrap();
            st.v2_idempotency_cache
                .insert(cache_key, (req_digest.to_owned(), raw.clone()));
            respond_v2(200, "OK", cid, raw)
        }
        "/internal/v1/worker-missions/checkpoint" => {
            assert_eq!(req_val["schema_version"], "aifm.worker.checkpoint.save.v2");
            let cache_key = (path.to_owned(), idem.to_owned());
            if let Some((prev_digest, prev_raw)) = st.v2_idempotency_cache.get(&cache_key) {
                if prev_digest != req_digest {
                    return v2_error_reply(
                        409,
                        ERR_IDEMPOTENCY_CONFLICT,
                        "same Idempotency-Key with different digest",
                        cid,
                        false,
                    );
                }
                return respond_v2(200, "OK", cid, prev_raw.clone());
            }
            let mid = req_val["mission_id"].as_str().unwrap().to_owned();
            st.checkpoints.insert(mid, req_val.clone());
            let body_cid = st
                .force_next_body_correlation_id
                .take()
                .unwrap_or_else(|| cid.to_owned());
            let raw = serde_json::to_vec(&json!({
                "schema_version": SCHEMA_CHECKPOINT_RECEIPT_V2,
                "correlation_id": body_cid,
                "checkpoint_id": next_v4().hyphenated().to_string(),
                "mission_id": req_val["mission_id"],
                "attempt_id": req_val["attempt_id"],
                "checkpoint_digest": req_val["checkpoint_digest"],
                "pod_release_requested": true
            }))
            .unwrap();
            st.v2_idempotency_cache
                .insert(cache_key, (req_digest.to_owned(), raw.clone()));
            respond_v2(200, "OK", cid, raw)
        }
        "/internal/v1/worker-missions/resume-context" => {
            assert_eq!(req_val["schema_version"], "aifm.worker.resume.request.v2");
            let mid = req_val["mission_id"].as_str().unwrap().to_owned();
            if st.revoked_missions.contains(&mid) {
                return v2_error_reply(403, ERR_MISSION_REVOKED, "mission revoked", cid, false);
            }
            let cache_key = (path.to_owned(), idem.to_owned());
            if let Some((prev_digest, prev_raw)) = st.v2_idempotency_cache.get(&cache_key) {
                if prev_digest != req_digest {
                    return v2_error_reply(
                        409,
                        ERR_IDEMPOTENCY_CONFLICT,
                        "same Idempotency-Key with different digest",
                        cid,
                        false,
                    );
                }
                return respond_v2(200, "OK", cid, prev_raw.clone());
            }
            let key = format!("{}:{}", mid, req_val["attempt_id"].as_str().unwrap());
            let body_cid = st
                .force_next_body_correlation_id
                .take()
                .unwrap_or_else(|| cid.to_owned());
            match st.resume_contexts.get(&key).unwrap() {
                ResumeMockReply::Ok(ctx) => {
                    let mut out = ctx.clone();
                    out["correlation_id"] = json!(body_cid);
                    let raw = serde_json::to_vec(&out).unwrap();
                    st.v2_idempotency_cache
                        .insert(cache_key, (req_digest.to_owned(), raw.clone()));
                    respond_v2(200, "OK", cid, raw)
                }
                ResumeMockReply::Error(status, code, retryable) => {
                    v2_error_reply(*status, code, "resume rejected", cid, *retryable)
                }
            }
        }
        "/internal/v1/worker-missions/tool-proxy/execute" => {
            assert_eq!(
                req_val["schema_version"],
                "aifm.worker.tool-proxy.execute.request.v2"
            );
            st.tool_proxy_calls += 1;
            if let Some((status, code, retryable)) = st.next_tool_proxy_error.take() {
                return v2_error_reply(status, &code, "tool proxy error", cid, retryable);
            }
            let nonce = req_val["tool_proxy_execution_nonce"]
                .as_str()
                .unwrap()
                .to_owned();
            if !st.consumed_nonces.insert(nonce) {
                return v2_error_reply(
                    409,
                    ERR_TOOL_PROXY_NONCE_ALREADY_CONSUMED,
                    "nonce already consumed",
                    cid,
                    false,
                );
            }
            if st.drop_next_tool_proxy_response {
                st.drop_next_tool_proxy_response = false;
                return HttpReplyAction::DropConnection;
            }
            let outcome = st
                .next_tool_proxy_outcome
                .take()
                .unwrap_or(ToolExecutionOutcome::Executed);
            let (body_cid, replayed) = match st.next_tool_proxy_replayed_original_cid.take() {
                Some(orig_cid) => (orig_cid, true),
                None => (cid.to_owned(), false),
            };
            let raw = serde_json::to_vec(&json!({
                "schema_version": SCHEMA_TOOL_PROXY_EXECUTE_RESPONSE_V2,
                "correlation_id": body_cid,
                "mission_id": req_val["mission_id"],
                "attempt_id": req_val["attempt_id"],
                "action_id": req_val["action_id"],
                "connector_id": req_val["connector_id"],
                "outcome": outcome,
                "execution_id": next_v4().hyphenated().to_string(),
                "replayed": replayed,
                "reconcilable": true,
                "summary": { "status": "ok" }
            }))
            .unwrap();
            respond_v2(200, "OK", cid, raw)
        }
        "/internal/v1/worker-missions/shard-context" => {
            assert_eq!(
                req_val["schema_version"],
                "aifm.worker-shard-context-request.v2"
            );
            if st.stale_attempt_fence {
                return v2_error_reply(
                    409,
                    ERR_STALE_ATTEMPT_FENCED,
                    "stale attempt fenced",
                    cid,
                    false,
                );
            }
            let shard_id = req_val["shard_id"].as_str().unwrap();
            let shard = st.shards.get(shard_id).unwrap().clone();
            let resume_after = st.committed_items.get(shard_id).copied();
            let mut obj = serde_json::Map::new();
            obj.insert(
                String::from("schema_version"),
                json!(SCHEMA_SHARD_CONTEXT_V2),
            );
            obj.insert(String::from("correlation_id"), json!(cid));
            obj.insert(String::from("shard"), shard);
            obj.insert(
                String::from("resume_after_index"),
                resume_after.map_or(Value::Null, |idx| json!(idx)),
            );
            if let Some(cb_val) = st.shard_circuit_breakers.get(shard_id) {
                obj.insert(String::from("circuit_breaker_state"), cb_val.clone());
            }
            respond_v2(
                200,
                "OK",
                cid,
                serde_json::to_vec(&Value::Object(obj)).unwrap(),
            )
        }
        "/internal/v1/worker-missions/item-commit" => {
            assert_eq!(
                req_val["schema_version"],
                "aifm.worker-item-commit-request.v2"
            );
            if st.stale_attempt_fence {
                return v2_error_reply(
                    409,
                    ERR_STALE_ATTEMPT_FENCED,
                    "stale attempt fenced",
                    cid,
                    false,
                );
            }
            let shard_id = req_val["shard_id"].as_str().unwrap().to_owned();
            let idx = u32::try_from(req_val["item"]["item_index"].as_u64().unwrap()).unwrap();
            let last = st
                .committed_items
                .entry(shard_id.clone())
                .and_modify(|cur| *cur = (*cur).max(idx))
                .or_insert(idx);
            let raw = serde_json::to_vec(&json!({
                "schema_version": SCHEMA_ITEM_COMMIT_RECEIPT_V2,
                "correlation_id": cid,
                "shard_id": shard_id,
                "item_index": idx,
                "last_committed_index": *last,
            }))
            .unwrap();
            respond_v2(200, "OK", cid, raw)
        }
        "/internal/v1/worker-missions/batch-report" => {
            assert_eq!(
                req_val["schema_version"],
                "aifm.worker-batch-report-request.v2"
            );
            st.batch_report_submissions.push((
                idem.to_owned(),
                req_digest.to_owned(),
                body.to_vec(),
            ));
            if st.drop_next_batch_report_before_commit {
                st.drop_next_batch_report_before_commit = false;
                return HttpReplyAction::DropConnection;
            }
            if st.stale_attempt_fence {
                return v2_error_reply(
                    409,
                    ERR_STALE_ATTEMPT_FENCED,
                    "stale attempt fenced",
                    cid,
                    false,
                );
            }
            let shard_id = req_val["report"]["shard_id"].as_str().unwrap().to_owned();
            let attempt_id = req_val["report"]["attempt_id"].as_str().unwrap().to_owned();
            let report_sha = req_val["report_sha256"].as_str().unwrap().to_owned();
            if let Some(prev_sha) = st.batch_reports.get(&shard_id)
                && prev_sha != &report_sha
            {
                return v2_error_reply(
                    409,
                    ERR_REPORT_DIGEST_CONFLICT,
                    "report_sha256 conflict",
                    cid,
                    false,
                );
            }
            st.batch_reports
                .insert(shard_id.clone(), report_sha.clone());
            let rcpt_val = st
                .batch_report_receipts
                .entry((shard_id.clone(), attempt_id))
                .or_insert_with(|| {
                    json!({
                        "schema_version": SCHEMA_BATCH_REPORT_RECEIPT_V2,
                        "shard_id": shard_id,
                        "report_sha256": report_sha,
                        "queue_paused": req_val["report"]["circuit_breaker_tripped"],
                        "dlq_routed_count": req_val["report"]["failed_dlq_count"],
                        "requeued_count": req_val["report"]["retryable_count"].as_u64().unwrap_or(0)
                            + req_val["report"]["skipped_circuit_open_count"].as_u64().unwrap_or(0),
                        "recorded_at_unix_secs": now_unix_secs(),
                    })
                })
                .clone();
            if st.drop_next_batch_report_after_commit {
                st.drop_next_batch_report_after_commit = false;
                return HttpReplyAction::DropConnection;
            }
            let raw = serde_json::to_vec(&rcpt_val).unwrap();
            respond_v2(200, "OK", cid, raw)
        }
        "/internal/v1/worker-missions/batch-report/read" => {
            v2_error_reply(404, "NOT_FOUND", "route removed in real C12", cid, false)
        }
        other => panic!("unexpected v2 path: {other}"),
    }
}

fn dispatch_attempt_receipt_get(
    st: &mut MockAifmV2State,
    path: &str,
    headers: &HashMap<String, String>,
    body: &[u8],
) -> HttpReplyAction {
    assert_eq!(
        headers.get(":method").map(String::as_str),
        Some("GET"),
        "ASTRA-030 real C12 route requires HTTP GET"
    );
    assert!(body.is_empty(), "ASTRA-030 GET route must have empty body");
    st.batch_report_read_calls += 1;
    let cid = headers
        .get("x-correlation-id")
        .cloned()
        .expect("X-Correlation-Id header required on attempt receipt GET");
    if st.batch_report_read_unavailable {
        return v2_error_reply(
            503,
            "STORAGE_UNAVAILABLE",
            "PostgreSQL C12 temporairement indisponible",
            &cid,
            true,
        );
    }
    let (route_path, query) = path.split_once('?').unwrap_or((path, ""));
    let rest = route_path
        .strip_prefix("/internal/v1/worker-missions/shards/")
        .and_then(|s| s.strip_suffix("/receipt"))
        .expect(
            "expected /internal/v1/worker-missions/shards/{shard_id}/attempts/{attempt_id}/receipt",
        );
    let (shard_id, attempt_id) = rest
        .split_once("/attempts/")
        .expect("expected {shard_id}/attempts/{attempt_id}");
    let mission_id = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("mission_id="))
        .or_else(|| headers.get("x-mission-id").map(String::as_str))
        .expect("mission_id query param or X-Mission-Id required");
    if let Some(mut forced) = st.batch_report_read_override.take() {
        if let Some(obj) = forced.as_object_mut() {
            obj.insert(String::from("correlation_id"), json!(cid));
        }
        return respond_v2(200, "OK", &cid, serde_json::to_vec(&forced).unwrap());
    }
    let tenant_id = st
        .shards
        .values()
        .find_map(|s| s["tenant_id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| next_v4().hyphenated().to_string());
    if let Some(rcpt) = st
        .batch_report_receipts
        .get(&(shard_id.to_owned(), attempt_id.to_owned()))
        .cloned()
    {
        let sha = rcpt["report_sha256"].as_str().unwrap().to_owned();
        let raw = serde_json::to_vec(&json!({
            "schema_version": "aifm.worker-attempt-receipt-status.v2",
            "correlation_id": cid,
            "status": "CONFIRMED_COMPLETED",
            "tenant_id": tenant_id,
            "mission_id": mission_id,
            "shard_id": shard_id,
            "attempt_id": attempt_id,
            "attempt_state": "COMPLETED",
            "c20_audit_acked": true,
            "report_sha256": sha,
            "receipt": rcpt,
        }))
        .unwrap();
        respond_v2(200, "OK", &cid, raw)
    } else {
        let raw = serde_json::to_vec(&json!({
            "schema_version": "aifm.worker-attempt-receipt-status.v2",
            "correlation_id": cid,
            "status": "PENDING_RECONCILIATION",
            "tenant_id": tenant_id,
            "mission_id": mission_id,
            "shard_id": shard_id,
            "attempt_id": attempt_id,
            "attempt_state": "ACTIVE",
            "c20_audit_acked": false,
        }))
        .unwrap();
        respond_v2(200, "OK", &cid, raw)
    }
}

fn build_v2_config(
    pki: &PkiBundle,
    ipc: &MockIpcDaemon,
    aifm_origin: &str,
    mission_id: Uuid,
    attempt_id: Uuid,
    state_file_path: PathBuf,
    allow_external: bool,
    model_policy: Option<WorkerModelPolicy>,
    tool_proxy_url: Option<String>,
) -> WorkerBootstrapConfig {
    WorkerBootstrapConfig::V2(WorkerBootstrapConfigV2 {
        schema_version: String::from("unleash.aifm-bootstrap-config.v2"),
        base_url: aifm_origin.to_owned(),
        server_ca_pem_path: pki.ca_pem_path.clone(),
        client_cert_pem_path: pki.client_cert_path.clone(),
        client_key_pem_path: pki.client_key_path.clone(),
        bearer_token_path: Some(pki.bearer_token_path.clone()),
        allowed_bootstrap_origins: vec![aifm_origin.to_owned()],
        expected_installation_id: Uuid::from_u128(0x1000_0001),
        expected_policy_digest: format!("sha256:{}", "a".repeat(64)),
        expected_image_digest: format!("sha256:{}", "b".repeat(64)),
        unleash_revision: Some(UNLEASH_REVISION.to_owned()),
        mission_id,
        attempt_id,
        rendezvous_dir: ipc.rendezvous_dir.clone(),
        data_root: ipc.data_root.clone(),
        state_file_path: Some(state_file_path),
        min_free_bytes: Some(1_024),
        run_observe_timeout_ms: None,
        allow_external,
        model_policy,
        egress_profile: Some(String::from("c12_only")),
        tool_proxy_url,
        pod_uid: None,
        checkpoint_digest: None,
        account_ref: None,
        tenant_id: None,
        generation: None,
        data_workspace_id: None,
        data_workspace_slug: None,
        allow_public_workspace_read: None,
        public_workspace_id: None,
    })
}

fn register_mission(
    server: &MockAifmV2Server,
    mission_id: Uuid,
    attempt_id: Uuid,
    project_id: Uuid,
    is_v2: bool,
    mission_kind: MissionKind,
    allow_external: Option<bool>,
    model_policy: Option<WorkerModelPolicy>,
) {
    let spec = MissionSpec {
        mission_id,
        attempt_id,
        tenant_id: Uuid::from_u128(0x7000_0001),
        project_id,
        run_id: next_v4(),
        installation_id: Uuid::from_u128(0x1000_0001),
        admission_id: next_v4(),
        is_v2,
        mission_kind,
        allow_external,
        model_policy,
        egress_profile: if is_v2 {
            Some(String::from("c12_only"))
        } else {
            None
        },
        use_failing_workflow: false,
    };
    server.state.lock().unwrap().missions.insert(
        (
            mission_id.hyphenated().to_string(),
            attempt_id.hyphenated().to_string(),
        ),
        spec,
    );
}

#[tokio::test]
async fn t_v2_all_five_mission_kinds_and_v1_backward_compat_succeed() {
    let pki = PkiBundle::generate();
    let ipc = MockIpcDaemon::start();
    let server = MockAifmV2Server::start(&pki, false).await;
    let state_dir = local_test_dir("v2-kinds-state").unwrap();

    let kinds = [
        (false, MissionKind::CommitReview),
        (true, MissionKind::CommitReview),
        (true, MissionKind::WorkflowRun),
        (true, MissionKind::AutomationReplay),
        (true, MissionKind::CodeDiagnosticJ05),
        (true, MissionKind::WebResearch),
    ];

    for (idx, (is_v2, kind)) in kinds.into_iter().enumerate() {
        let mission_id = next_v4();
        let attempt_id = next_v4();
        let project_id = next_v4();
        register_mission(
            &server, mission_id, attempt_id, project_id, is_v2, kind, None, None,
        );
        let cfg = build_v2_config(
            &pki,
            &ipc,
            &server.origin,
            mission_id,
            attempt_id,
            state_dir.path().join(format!("state-{idx}.json")),
            true,
            None,
            None,
        );
        let outcome = run_worker_v2_with_options(
            &cfg,
            WorkerV2RunOptions::default(),
            |ctx| async move {
                assert_eq!(ctx.mission_kind, kind);
                if kind == MissionKind::CommitReview {
                    let rev = ctx.review_context.expect("commit_review provides context");
                    return Ok(WorkerStepDecision::CommitReview(ReviewReportInput {
                        source_commit: rev.source_commit,
                        report_markdown: format!("# Review ok ({idx})"),
                    }));
                }
                let mut counters = BTreeMap::new();
                counters.insert(String::from("steps_completed"), 1);
                counters.insert(String::from("steps_total"), 2);
                counters.insert(String::from("tool_calls"), 1);
                ctx.publish_milestone(
                    WorkerEventKind::StepProgress,
                    "step_work",
                    "running",
                    50,
                    None,
                    Some(counters),
                )
                .await?;
                Ok(WorkerStepDecision::Complete(WorkerStepOutput {
                    artifacts: vec![ArtifactInputSpec {
                        step_id: String::from("emit_result"),
                        artifact_kind: ArtifactKind::Report,
                        filename: format!("report-{idx}.json"),
                        mime_type: String::from("application/json"),
                        payload: json!({ "kind": kind.as_str(), "ok": true })
                            .to_string()
                            .into_bytes(),
                        provenance: None,
                    }],
                    llm_calls: 0,
                    tool_calls: 1,
                    steps_completed: 2,
                    steps_total: 2,
                    callback_operations_completed: 1,
                }))
            },
            now_unix_secs,
        )
        .await
        .expect("mission kind execution succeeds");

        assert_eq!(outcome.status(), "completed");
        let WorkerV2Outcome::Completed(report) = outcome else {
            panic!("expected completed outcome");
        };
        assert_eq!(report.mission_kind, kind);
        if kind == MissionKind::CommitReview {
            assert!(report.review_outcome.is_some());
            assert!(report.artifacts.is_empty());
        } else {
            assert_eq!(report.artifacts.len(), 1);
            assert_eq!(report.artifacts[0].scan_status, ArtifactScanStatus::Clean);
            assert!(!report.artifacts[0].quarantined);
        }
    }

    assert_eq!(ipc.state.lock().unwrap().run_starts, 6);
    assert!(server.state.lock().unwrap().events.len() >= 12);
    assert!(server.state.lock().unwrap().v2_headers_verified >= 16);
}

#[tokio::test]
async fn t_v2_llm_relay_dynamic_bearer_rotation_and_local_pro_zero_http_refusal() {
    let pki = PkiBundle::generate();
    let ipc = MockIpcDaemon::start();
    let server = MockAifmV2Server::start(&pki, false).await;
    let state_dir = local_test_dir("v2-llm-relay").unwrap();

    // Cas 1 : allow_external=true + bounded -> rotation dynamique du jeton entre claim-start et /llm-relay.
    let m1 = next_v4();
    let a1 = next_v4();
    register_mission(
        &server,
        m1,
        a1,
        next_v4(),
        true,
        MissionKind::WebResearch,
        Some(true),
        Some(WorkerModelPolicy::AllowedBounded),
    );
    let cfg1 = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        m1,
        a1,
        state_dir.path().join("state-relay-ok.json"),
        true,
        Some(WorkerModelPolicy::AllowedBounded),
        None,
    );
    let pki_ref = &pki;
    let srv_ref = &server;
    let out1 = run_worker_v2_with_options(
        &cfg1,
        WorkerV2RunOptions::default(),
        |ctx| async move {
            // Rotation à chaud du jeton porteur sur disque + côté serveur avant /llm-relay.
            pki_ref.rotate_bearer("rotated-token-v2");
            srv_ref.state.lock().unwrap().expected_bearer = String::from("rotated-token-v2");
            let llm_resp = ctx
                .relay_llm(
                    "synthesize",
                    LlmRelayCapability::Generate,
                    "Synthétise la recherche sans secret (accents UTF-8 : éàü).",
                    None,
                    Some(512),
                    Some(String::from("c14-bounded-cloud")),
                )
                .await?;
            assert_eq!(
                llm_resp.output_text.as_deref(),
                Some("Relayed response from C14")
            );
            assert_eq!(llm_resp.output_tokens, Some(12));
            assert_eq!(llm_resp.egress_class, LlmRelayEgressClass::ExternalCloud);
            Ok(WorkerStepDecision::Complete(WorkerStepOutput::default()))
        },
        now_unix_secs,
    )
    .await
    .unwrap();
    assert_eq!(out1.status(), "completed");
    assert_eq!(server.state.lock().unwrap().llm_relay_calls, 1);

    // Cas 2 : allow_external=false + requires_external_llm=true -> refusé avant TOUT I/O HTTP !
    let requests_before = server.state.lock().unwrap().requests_seen.len();
    let m2 = next_v4();
    let a2 = next_v4();
    register_mission(
        &server,
        m2,
        a2,
        next_v4(),
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    let cfg2 = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        m2,
        a2,
        state_dir.path().join("state-local-pro.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let pre_net_err = run_worker_v2_with_options(
        &cfg2,
        WorkerV2RunOptions {
            requires_external_llm: true,
            ..WorkerV2RunOptions::default()
        },
        |_ctx| async move { panic!("step_fn ne doit pas être invoquée") },
        now_unix_secs,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        pre_net_err,
        BootstrapError::ConfigValidation { .. }
    ));
    assert_eq!(
        server.state.lock().unwrap().requests_seen.len(),
        requests_before,
        "aucun appel HTTP ne doit partir en allow_external=false avec requires_external_llm=true"
    );

    // Cas 3 : appel explicite à client.relay_llm avec allow_external=false -> 0 HTTP également.
    let (validated, material) = cfg2.validate_and_load().unwrap();
    let client = unleash_aifm_bootstrap::AifmHttpClient::new(&validated.trust, &material).unwrap();
    let direct_req = WorkerLlmRelayRequest::new(
        m2,
        a2,
        String::from("step_x"),
        LlmRelayCapability::Generate,
        String::from("Hello"),
        None,
        Some(128),
        None,
        true,
    )
    .unwrap();
    let direct_err = client.relay_llm("idem-x", &direct_req).await.unwrap_err();
    assert!(matches!(
        direct_err,
        BootstrapError::ConfigValidation { .. }
    ));
    assert_eq!(server.state.lock().unwrap().llm_relay_calls, 1);

    // Cas 4 : 503 provider_unavailable_no_external_fallback (retryable=false) -> rejet immédiat sans retry.
    let (validated1, material1) = cfg1.validate_and_load().unwrap();
    let client1 =
        unleash_aifm_bootstrap::AifmHttpClient::new(&validated1.trust, &material1).unwrap();
    server.state.lock().unwrap().next_llm_error = Some((
        503,
        String::from(ERR_PROVIDER_UNAVAILABLE_NO_EXTERNAL_FALLBACK),
        false,
    ));
    let unavail_err = client1
        .relay_llm("idem-unavail", &direct_req)
        .await
        .unwrap_err();
    assert!(matches!(
        unavail_err,
        BootstrapError::AifmRejected {
            status: 503,
            ref code,
            retryable: false,
            ..
        } if code == ERR_PROVIDER_UNAVAILABLE_NO_EXTERNAL_FALLBACK
    ));
}

#[tokio::test]
async fn t_v2_artifacts_exceed_32kib_and_recover_idempotently_on_dropped_response() {
    let pki = PkiBundle::generate();
    let ipc = MockIpcDaemon::start();
    let server = MockAifmV2Server::start(&pki, false).await;
    let state_dir = local_test_dir("v2-artifacts-recovery").unwrap();

    let mission_id = next_v4();
    let attempt_id = next_v4();
    register_mission(
        &server,
        mission_id,
        attempt_id,
        next_v4(),
        true,
        MissionKind::CodeDiagnosticJ05,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    // Provoquer une perte de réponse TCP juste après l'enregistrement 201 de /artifacts côté AIFM !
    server.state.lock().unwrap().drop_next_artifact_response = true;

    let large_payload = vec![b'X'; 96 * 1024]; // 96 KiB (> plafond historique 32 KiB, <= 4 MiB)
    let expected_sha = prefixed_sha256(&large_payload);
    let cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        attempt_id,
        state_dir.path().join("state-art.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );

    let outcome = run_worker_v2_with_options(
        &cfg,
        WorkerV2RunOptions::default(),
        |_ctx| async move {
            Ok(WorkerStepDecision::Complete(WorkerStepOutput {
                artifacts: vec![ArtifactInputSpec {
                    step_id: String::from("patch_bundle"),
                    artifact_kind: ArtifactKind::Patch,
                    filename: String::from("fix.diff"),
                    mime_type: String::from("text/x-diff"),
                    payload: large_payload,
                    provenance: None,
                }],
                llm_calls: 0,
                tool_calls: 1,
                steps_completed: 1,
                steps_total: 1,
                callback_operations_completed: 1,
            }))
        },
        now_unix_secs,
    )
    .await
    .unwrap();

    let WorkerV2Outcome::Completed(report) = outcome else {
        panic!("expected completed report");
    };
    assert_eq!(report.recovered_artifacts, 1);
    assert_eq!(report.artifacts.len(), 1);
    let rcpt: &WorkerArtifactReceipt = &report.artifacts[0];
    assert_eq!(rcpt.byte_length, 96 * 1024);
    assert_eq!(rcpt.sha256, expected_sha);

    {
        let st = server.state.lock().unwrap();
        let artifact_posts = st
            .requests_seen
            .iter()
            .filter(|p| p.as_str() == "/internal/v1/worker-missions/artifacts")
            .count();
        assert_eq!(
            artifact_posts, 2,
            "rejeu idempotent 200 sur POST /artifacts"
        );
        assert!(
            !st.requests_seen
                .contains(&String::from("/internal/v1/worker-missions/artifacts/read")),
            "aucun appel vers /artifacts/read ne doit être émis"
        );
    }

    // Conflit d'idempotence 409 idempotency_conflict (même clé, digest différent).
    let (validated, material) = cfg.validate_and_load().unwrap();
    let client = unleash_aifm_bootstrap::AifmHttpClient::new(&validated.trust, &material).unwrap();
    let req_a = WorkerArtifactRequest::new(
        mission_id,
        attempt_id,
        String::from("step_a"),
        ArtifactKind::Report,
        String::from("a.json"),
        String::from("application/json"),
        b"{\"a\":1}",
        None,
    )
    .unwrap();
    let req_b = WorkerArtifactRequest::new(
        mission_id,
        attempt_id,
        String::from("step_a"),
        ArtifactKind::Report,
        String::from("a.json"),
        String::from("application/json"),
        b"{\"a\":2}",
        None,
    )
    .unwrap();
    let (_, replayed_first) = client
        .deposit_artifact("same-idem-key", &req_a)
        .await
        .unwrap();
    assert!(!replayed_first);
    let conflict_err = client
        .deposit_artifact("same-idem-key", &req_b)
        .await
        .unwrap_err();
    assert!(matches!(
        conflict_err,
        BootstrapError::AifmConflict {
            status: 409,
            ref code,
            ..
        } if code == ERR_IDEMPOTENCY_CONFLICT
    ));
}

#[tokio::test]
async fn t_v2_events_reject_invalid_payloads_and_handle_secret_material_forbidden() {
    let pki = PkiBundle::generate();
    let server = MockAifmV2Server::start(&pki, false).await;
    let dir = local_test_dir("v2-events-scrub").unwrap();
    let rdv = dir.path().join("rdv");
    let data = dir.path().join("data");
    ensure_private_rendezvous_dir(&rdv).unwrap();
    std::fs::create_dir_all(&data).unwrap();

    let cfg = WorkerBootstrapConfigV2 {
        schema_version: String::from("unleash.aifm-bootstrap-config.v2"),
        base_url: server.origin.clone(),
        server_ca_pem_path: pki.ca_pem_path.clone(),
        client_cert_pem_path: pki.client_cert_path.clone(),
        client_key_pem_path: pki.client_key_path.clone(),
        bearer_token_path: Some(pki.bearer_token_path.clone()),
        allowed_bootstrap_origins: vec![server.origin.clone()],
        expected_installation_id: Uuid::from_u128(0x1000_0001),
        expected_policy_digest: format!("sha256:{}", "a".repeat(64)),
        expected_image_digest: format!("sha256:{}", "b".repeat(64)),
        unleash_revision: Some(UNLEASH_REVISION.to_owned()),
        mission_id: Uuid::from_u128(0x5555),
        attempt_id: Uuid::from_u128(0x6666),
        rendezvous_dir: rdv,
        data_root: data,
        state_file_path: None,
        min_free_bytes: Some(1_024),
        run_observe_timeout_ms: None,
        allow_external: false,
        model_policy: Some(WorkerModelPolicy::LocalOnly),
        egress_profile: None,
        tool_proxy_url: None,
        pod_uid: None,
        checkpoint_digest: None,
        account_ref: None,
        tenant_id: None,
        generation: None,
        data_workspace_id: None,
        data_workspace_slug: None,
        allow_public_workspace_read: None,
        public_workspace_id: None,
    };
    let (validated, material) = cfg.validate_and_load().unwrap();
    let client = unleash_aifm_bootstrap::AifmHttpClient::new(&validated.trust, &material).unwrap();

    // APPROVAL_REQUIRED sans approval_request_id -> rejeté avant HTTP.
    let missing_appr = WorkerEventRequest::new(
        Uuid::from_u128(0x5555),
        Uuid::from_u128(0x6666),
        1,
        WorkerEventKind::ApprovalRequired,
        String::from("step_1"),
        String::from("waiting"),
        50,
        None,
        None,
    )
    .unwrap_err();
    assert!(matches!(
        missing_appr,
        BootstrapError::IntegrityViolation { .. }
    ));

    // Statut contenant des espaces/secrets -> rejeté avant HTTP.
    let bad_status = WorkerEventRequest::new(
        Uuid::from_u128(0x5555),
        Uuid::from_u128(0x6666),
        1,
        WorkerEventKind::StepProgress,
        String::from("step_1"),
        String::from("Bearer live-secret-123"),
        20,
        None,
        None,
    )
    .unwrap_err();
    assert!(matches!(
        bad_status,
        BootstrapError::IntegrityViolation { .. }
    ));
    assert!(server.state.lock().unwrap().requests_seen.is_empty());

    // Retour serveur 400 SECRET_MATERIAL_FORBIDDEN -> AifmRejected(400, SECRET_MATERIAL_FORBIDDEN).
    server.state.lock().unwrap().next_event_error =
        Some((400, String::from(ERR_SECRET_MATERIAL_FORBIDDEN), false));
    let valid_ev = WorkerEventRequest::new(
        Uuid::from_u128(0x5555),
        Uuid::from_u128(0x6666),
        1,
        WorkerEventKind::StepProgress,
        String::from("step_1"),
        String::from("running"),
        20,
        None,
        None,
    )
    .unwrap();
    let secret_err = client
        .publish_event("ev-secret-400", &valid_ev)
        .await
        .unwrap_err();
    assert!(matches!(
        secret_err,
        BootstrapError::AifmRejected {
            status: 400,
            ref code,
            retryable: false,
            ..
        } if code == ERR_SECRET_MATERIAL_FORBIDDEN
    ));
}

#[tokio::test]
async fn t_v2_pod1_checkpoint_suspend_and_pod2_resume_lifecycle() {
    let pki = PkiBundle::generate();
    let ipc = MockIpcDaemon::start();
    let server = MockAifmV2Server::start(&pki, false).await;
    let dir = local_test_dir("v2-pod1-pod2-resume").unwrap();

    let mission_id = next_v4();
    let pod1_attempt = next_v4();
    let project_id = next_v4();
    let action_id = next_v4();
    let action_canonical_digest = format!("sha256:{}", "7".repeat(64));
    let guard_approval_digest = format!("sha256:{}", "8".repeat(64));
    let approval_receipt_digest = format!("sha256:{}", "9".repeat(64));
    // Trois identifiants strictement distincts (OpenAPI v2 / GuardPort v1.1).
    let approval_req_id = String::from("appr_v1_0123456789abcdef0123456789abcdef");
    let prev_eval_id = String::from("eval_phase1_0001");
    let connector_id = String::from("erp-mail");

    register_mission(
        &server,
        mission_id,
        pod1_attempt,
        project_id,
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    let pod1_state = dir.path().join("pod1-state.json");
    let pod1_cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        pod1_attempt,
        pod1_state.clone(),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );

    let act_digest_clone = action_canonical_digest.clone();
    let guard_digest_clone = guard_approval_digest.clone();
    let req_id_clone = approval_req_id.clone();
    let prev_eval_clone = prev_eval_id.clone();
    let conn_clone = connector_id.clone();
    let suspend_out = run_worker_v2_with_options(
        &pod1_cfg,
        WorkerV2RunOptions::default(),
        |_ctx| async move {
            Ok(WorkerStepDecision::RequireApproval(Box::new(
                PendingApprovalSpec {
                    approval_request_id: req_id_clone,
                    action_id,
                    previous_evaluation_id: prev_eval_clone,
                    action_canonical_digest: act_digest_clone,
                    guard_approval_digest: Some(guard_digest_clone),
                    approval_expires_at: Some(now_unix_secs() + 900),
                    connector_id: Some(conn_clone),
                    step_id: String::from("send_email_step"),
                    action_verb: String::from("connector.send_email"),
                    target_scope: String::from("mail:dest@example.invalid"),
                    action_payload: json!({ "recipient": "dest@example.invalid", "subject": "Hello" }),
                    local_state_cursor: Some(json!({ "cursor": 42 })),
                },
            )))
        },
        now_unix_secs,
    )
    .await
    .expect("Pod 1 suspension succeeds cleanly");

    assert_eq!(suspend_out.status(), "waiting_human_approval");
    let WorkerV2Outcome::WaitingHumanApproval(suspend) = suspend_out else {
        panic!("expected WaitingHumanApproval");
    };
    assert_eq!(suspend.external_effects_executed, 0);
    assert!(suspend.pod_release_requested);
    assert_eq!(server.state.lock().unwrap().tool_proxy_calls, 0);

    let saved_ckpt = server
        .state
        .lock()
        .unwrap()
        .checkpoints
        .get(&mission_id.hyphenated().to_string())
        .unwrap()
        .clone();
    assert_eq!(saved_ckpt["checkpoint_state"], "WAITING_HUMAN_APPROVAL");
    assert_eq!(saved_ckpt["approval_request_id"], approval_req_id);
    assert_eq!(saved_ckpt["previous_evaluation_id"], prev_eval_id);
    assert_eq!(saved_ckpt["guard_approval_digest"], guard_approval_digest);
    // OPUS-070 U1: Pod 1 emits validated connector_id, tool_name and action_summary to C12.
    assert_eq!(saved_ckpt["connector_id"], "erp-mail");
    assert_eq!(saved_ckpt["tool_name"], "connector.send_email");
    assert_eq!(saved_ckpt["action_summary"], "mail:dest@example.invalid");
    let ckpt_b64 = saved_ckpt["checkpoint_payload_b64"]
        .as_str()
        .unwrap()
        .to_owned();
    let ckpt_digest = saved_ckpt["checkpoint_digest"].as_str().unwrap().to_owned();
    assert_eq!(ckpt_digest, suspend.checkpoint_digest);

    let make_approved_resume_ctx = |attempt: Uuid, eval_id: &str, nonce: Uuid| {
        json!({
            "schema_version": SCHEMA_RESUME_CONTEXT_V2,
            "correlation_id": next_v4().hyphenated().to_string(),
            "mission_id": mission_id.hyphenated().to_string(),
            "attempt_id": attempt.hyphenated().to_string(),
            "checkpoint_state": "WAITING_HUMAN_APPROVAL",
            "checkpoint_digest": ckpt_digest,
            "checkpoint_payload_b64": ckpt_b64,
            "approval_request_id": approval_req_id,
            "action_id": action_id.hyphenated().to_string(),
            "action_canonical_digest": action_canonical_digest,
            "approval_receipt_digest": approval_receipt_digest,
            "approval_resolution": {
                "approval_id": next_v4().hyphenated().to_string(),
                "previous_evaluation_id": eval_id,
                "decision": "approved",
                "actor_id": "human:louis",
                "decided_at_ms": 1_767_225_600_500_i64,
                "approval_digest": guard_approval_digest
            },
            "tool_proxy_execution_nonce": nonce.hyphenated().to_string()
        })
    };

    // 1. Pod 2 approuvé -> 1 seul dispatch Tool Proxy C15 sur la route canonique C12.
    let pod2_attempt = next_v4();
    register_mission(
        &server,
        mission_id,
        pod2_attempt,
        project_id,
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    server.state.lock().unwrap().resume_contexts.insert(
        format!("{}:{}", mission_id.hyphenated(), pod2_attempt.hyphenated()),
        ResumeMockReply::Ok(make_approved_resume_ctx(
            pod2_attempt,
            &prev_eval_id,
            next_v4(),
        )),
    );
    let pod2_state = dir.path().join("pod2-state.json");
    let pod2_cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        pod2_attempt,
        pod2_state.clone(),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let res_ok = run_worker_resume_with_options(
        &pod2_cfg,
        WorkerResumeOptions {
            pod_uid: Some(String::from("pod2-uid-approved-001")),
            checkpoint_journal_path: Some(suspend.checkpoint_journal_path.clone()),
            ..WorkerResumeOptions::default()
        },
        now_unix_secs,
    )
    .await
    .unwrap();
    assert_eq!(res_ok.status, "executed");
    assert_eq!(res_ok.external_effects_executed, 1);
    assert_eq!(res_ok.outcome, Some(ToolExecutionOutcome::Executed));
    assert!(res_ok.execution_id.is_some());
    assert_eq!(server.state.lock().unwrap().tool_proxy_calls, 1);

    // Seconde tentative sur même Pod 2 -> refusée at-most-once !
    let second_resume = run_worker_resume_with_options(
        &pod2_cfg,
        WorkerResumeOptions {
            checkpoint_digest: Some(ckpt_digest.clone()),
            ..WorkerResumeOptions::default()
        },
        now_unix_secs,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        second_resume,
        BootstrapError::UncertainStartState { .. }
    ));
    assert_eq!(server.state.lock().unwrap().tool_proxy_calls, 1);

    // 2. Perte de réponse Tool Proxy -> UncertainStartState ("unknown"), ZERO retry !
    let drop_attempt = next_v4();
    register_mission(
        &server,
        mission_id,
        drop_attempt,
        project_id,
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    server.state.lock().unwrap().resume_contexts.insert(
        format!("{}:{}", mission_id.hyphenated(), drop_attempt.hyphenated()),
        ResumeMockReply::Ok(make_approved_resume_ctx(
            drop_attempt,
            &prev_eval_id,
            next_v4(),
        )),
    );
    server.state.lock().unwrap().drop_next_tool_proxy_response = true;
    let drop_cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        drop_attempt,
        dir.path().join("pod2-drop.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let drop_err = run_worker_resume_with_options(
        &drop_cfg,
        WorkerResumeOptions {
            checkpoint_digest: Some(ckpt_digest.clone()),
            ..WorkerResumeOptions::default()
        },
        now_unix_secs,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        drop_err,
        BootstrapError::UncertainStartState { ref stage, .. } if stage == "unknown"
    ));
    assert_eq!(server.state.lock().unwrap().tool_proxy_calls, 2);

    // 2b. Tool Proxy retourne 200 outcome=UNKNOWN -> UncertainStartState ("unknown"), JAMAIS succès !
    let unk_attempt = next_v4();
    register_mission(
        &server,
        mission_id,
        unk_attempt,
        project_id,
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    server.state.lock().unwrap().resume_contexts.insert(
        format!("{}:{}", mission_id.hyphenated(), unk_attempt.hyphenated()),
        ResumeMockReply::Ok(make_approved_resume_ctx(
            unk_attempt,
            &prev_eval_id,
            next_v4(),
        )),
    );
    server.state.lock().unwrap().next_tool_proxy_outcome = Some(ToolExecutionOutcome::Unknown);
    let unk_cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        unk_attempt,
        dir.path().join("pod2-unknown.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let unk_err = run_worker_resume_with_options(
        &unk_cfg,
        WorkerResumeOptions {
            checkpoint_digest: Some(ckpt_digest.clone()),
            ..WorkerResumeOptions::default()
        },
        now_unix_secs,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        unk_err,
        BootstrapError::UncertainStartState { ref stage, .. } if stage == "unknown"
    ));
    assert_eq!(server.state.lock().unwrap().tool_proxy_calls, 3);

    // 3. Rejets 403 APPROVAL_DENIED_OR_REVOKED & 403 MISSION_REVOKED -> 0 appel Tool Proxy & 0 StartRun local (CDX-UNL-005) !
    let runs_before_refusals = ipc.state.lock().unwrap().run_starts;
    for (idx, (code, expected_status)) in [
        (ERR_APPROVAL_DENIED_OR_REVOKED, "denied_or_revoked"),
        (ERR_MISSION_REVOKED, "mission_revoked"),
    ]
    .into_iter()
    .enumerate()
    {
        let a_dec = next_v4();
        register_mission(
            &server,
            mission_id,
            a_dec,
            project_id,
            true,
            MissionKind::WorkflowRun,
            Some(false),
            Some(WorkerModelPolicy::LocalOnly),
        );
        server.state.lock().unwrap().resume_contexts.insert(
            format!("{}:{}", mission_id.hyphenated(), a_dec.hyphenated()),
            ResumeMockReply::Error(403, String::from(code), false),
        );
        let dec_cfg = build_v2_config(
            &pki,
            &ipc,
            &server.origin,
            mission_id,
            a_dec,
            dir.path().join(format!("pod2-dec-{idx}.json")),
            false,
            Some(WorkerModelPolicy::LocalOnly),
            None,
        );
        let res_dec = run_worker_resume_with_options(
            &dec_cfg,
            WorkerResumeOptions {
                checkpoint_digest: Some(ckpt_digest.clone()),
                ..WorkerResumeOptions::default()
            },
            now_unix_secs,
        )
        .await
        .unwrap();
        assert_eq!(res_dec.status, expected_status);
        assert_eq!(res_dec.rejection_code.as_deref(), Some(code));
        assert_eq!(res_dec.external_effects_executed, 0);
        assert!(res_dec.execution_id.is_none());
        assert!(
            res_dec.claim_start.is_none(),
            "CDX-UNL-005: claim_start doit rester None sur refus /resume-context"
        );
    }
    assert_eq!(server.state.lock().unwrap().tool_proxy_calls, 3);
    assert_eq!(
        ipc.state.lock().unwrap().run_starts,
        runs_before_refusals,
        "CDX-UNL-005: 0 StartRun local sur 403 APPROVAL_DENIED_OR_REVOKED / MISSION_REVOKED"
    );

    // 3b. Conflit 409 POD1_NOT_TERMINATED sur /resume-context -> AifmConflict(409, POD1_NOT_TERMINATED).
    let pod1_alive_attempt = next_v4();
    register_mission(
        &server,
        mission_id,
        pod1_alive_attempt,
        project_id,
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    server.state.lock().unwrap().resume_contexts.insert(
        format!(
            "{}:{}",
            mission_id.hyphenated(),
            pod1_alive_attempt.hyphenated()
        ),
        ResumeMockReply::Error(409, String::from(ERR_POD1_NOT_TERMINATED), false),
    );
    let pod1_alive_cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        pod1_alive_attempt,
        dir.path().join("pod2-pod1-alive.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let pod1_err = run_worker_resume_with_options(
        &pod1_alive_cfg,
        WorkerResumeOptions {
            checkpoint_digest: Some(ckpt_digest.clone()),
            ..WorkerResumeOptions::default()
        },
        now_unix_secs,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        pod1_err,
        BootstrapError::AifmConflict {
            status: 409,
            ref code,
            ..
        } if code == ERR_POD1_NOT_TERMINATED
    ));

    // 4. Falsification previous_evaluation_id -> IntegrityViolation & 0 Tool Proxy.
    let tamper_attempt = next_v4();
    register_mission(
        &server,
        mission_id,
        tamper_attempt,
        project_id,
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    server.state.lock().unwrap().resume_contexts.insert(
        format!(
            "{}:{}",
            mission_id.hyphenated(),
            tamper_attempt.hyphenated()
        ),
        ResumeMockReply::Ok(make_approved_resume_ctx(
            tamper_attempt,
            "eval_wrong_substitution",
            next_v4(),
        )),
    );
    let tamper_cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        tamper_attempt,
        dir.path().join("pod2-tamper.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let tamper_err = run_worker_resume_with_options(
        &tamper_cfg,
        WorkerResumeOptions {
            checkpoint_digest: Some(ckpt_digest.clone()),
            ..WorkerResumeOptions::default()
        },
        now_unix_secs,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        tamper_err,
        BootstrapError::IntegrityViolation { .. }
    ));
    assert_eq!(server.state.lock().unwrap().tool_proxy_calls, 3);
    assert_eq!(
        ipc.state.lock().unwrap().run_starts,
        runs_before_refusals,
        "CDX-UNL-005: 0 StartRun local sur 409 POD1_NOT_TERMINATED ou falsification /resume-context"
    );
}

#[tokio::test]
async fn t_v2_all_adr0012_routes_paused_retryable_and_tool_proxy_conflicts() {
    let pki = PkiBundle::generate();
    let ipc = MockIpcDaemon::start();
    let server = MockAifmV2Server::start(&pki, false).await;
    let dir = local_test_dir("v2-adr0012-routes").unwrap();

    let mission_id = next_v4();
    let attempt_id = next_v4();
    let cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        attempt_id,
        dir.path().join("state-adr12.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let (validated, material) = cfg.validate_and_load().unwrap();
    let client = unleash_aifm_bootstrap::AifmHttpClient::new(&validated.trust, &material).unwrap();

    // 1. PAUSED_RETRYABLE checkpoint (omet strictement les 6 champs d'approbation sur le fil).
    let paused_bytes = br#"{"cursor":7}"#;
    let paused_digest = prefixed_sha256(paused_bytes);
    let paused_b64 = BASE64_STANDARD.encode(paused_bytes);
    let paused_req = WorkerCheckpointRequest::new_paused_retryable(
        mission_id,
        attempt_id,
        String::from("step_pause"),
        paused_b64.clone(),
        paused_digest.clone(),
    )
    .unwrap();
    let paused_val = serde_json::to_value(&paused_req).unwrap();
    for forbidden in [
        "approval_request_id",
        "action_id",
        "previous_evaluation_id",
        "action_canonical_digest",
        "guard_approval_digest",
        "approval_expires_at",
    ] {
        assert!(paused_val.get(forbidden).is_none());
    }
    let ckpt_rcpt = client
        .save_checkpoint("ckpt-paused-1", &paused_req)
        .await
        .unwrap();
    assert_eq!(ckpt_rcpt.checkpoint_digest, paused_digest);

    // Reprise PAUSED_RETRYABLE sur /resume-context (sans champs d'approbation).
    server.state.lock().unwrap().resume_contexts.insert(
        format!("{}:{}", mission_id.hyphenated(), attempt_id.hyphenated()),
        ResumeMockReply::Ok(json!({
            "schema_version": SCHEMA_RESUME_CONTEXT_V2,
            "correlation_id": next_v4().hyphenated().to_string(),
            "mission_id": mission_id.hyphenated().to_string(),
            "attempt_id": attempt_id.hyphenated().to_string(),
            "checkpoint_state": "PAUSED_RETRYABLE",
            "checkpoint_digest": paused_digest,
            "checkpoint_payload_b64": paused_b64
        })),
    );
    let resume_req = WorkerResumeContextRequest::new(
        mission_id,
        attempt_id,
        String::from("pod-retryable-01"),
        paused_digest,
    )
    .unwrap();
    let resume_ctx = client
        .fetch_resume_context("resume-paused-1", &resume_req)
        .await
        .unwrap();
    assert_eq!(
        resume_ctx.checkpoint_state,
        CheckpointState::PausedRetryable
    );

    // 2. Tool Proxy 409 TOOL_PROXY_NONCE_ALREADY_CONSUMED & 409 TOOL_PROXY_OUTCOME_UNKNOWN.
    let reused_nonce = next_v4();
    let act_id = next_v4();
    let tpx_req = ToolProxyExecuteRequest::new(
        mission_id,
        attempt_id,
        String::from("pod-tpx-0001"),
        act_id,
        reused_nonce,
        format!("sha256:{}", "c".repeat(64)),
        String::from("erp-sage"),
        json!({ "op": "noop" }),
    )
    .unwrap();
    let tpx_ok = client
        .execute_tool_proxy_once("tpx-once-1", &tpx_req)
        .await
        .unwrap();
    assert_eq!(tpx_ok.outcome, ToolExecutionOutcome::Executed);
    let nonce_err = client
        .execute_tool_proxy_once("tpx-once-2", &tpx_req)
        .await
        .unwrap_err();
    assert!(matches!(
        nonce_err,
        BootstrapError::AifmConflict {
            status: 409,
            ref code,
            ..
        } if code == ERR_TOOL_PROXY_NONCE_ALREADY_CONSUMED
    ));
    server.state.lock().unwrap().next_tool_proxy_error =
        Some((409, String::from(ERR_TOOL_PROXY_OUTCOME_UNKNOWN), false));
    let unk_tpx_err = client
        .execute_tool_proxy_once("tpx-once-3", &tpx_req)
        .await
        .unwrap_err();
    assert!(matches!(
        unk_tpx_err,
        BootstrapError::UncertainStartState { ref stage, .. } if stage == "unknown"
    ));

    // 3. Routes ADR 0012 : /shard-context, /item-commit (+ STALE_ATTEMPT_FENCED), /batch-report (+ REPORT_DIGEST_CONFLICT).
    let shard_id = next_v4();
    let tenant_id = Uuid::from_u128(0x7000_0001).hyphenated().to_string();
    let payload0 = json!({ "event": "invoice", "seq": 0 });
    let payload1 = json!({ "event": "invoice", "seq": 1 });
    let shard_spec = BatchShardSpec {
        schema_version: String::from(SCHEMA_BATCH_SHARD_V2),
        shard_id: shard_id.hyphenated().to_string(),
        tenant_id: tenant_id.clone(),
        workflow: String::from("abc"),
        workflow_revision: 7,
        mission_kind: MissionKind::AutomationReplay,
        execution_profile: ExecutionProfile::MicroBatch,
        max_items: MAX_BATCH_SHARD_ITEMS,
        circuit_breaker_failure_ratio_bps: DEFAULT_CIRCUIT_BREAKER_RATIO_BPS,
        circuit_breaker_min_samples: DEFAULT_CIRCUIT_BREAKER_MIN_SAMPLES,
        items: vec![
            BatchShardItem {
                item_index: 0,
                trigger: EventTriggerMetadata {
                    event_id: String::from("evt-0"),
                    ordering_key: Some(String::from("k-0")),
                    ingested_at_unix_ms: 1_796_590_000_000,
                    nats_stream_seq: Some(1),
                },
                payload_sha256: prefixed_sha256(&canonical_ascii_json_bytes(&payload0).unwrap()),
                payload: payload0,
            },
            BatchShardItem {
                item_index: 1,
                trigger: EventTriggerMetadata {
                    event_id: String::from("evt-1"),
                    ordering_key: Some(String::from("k-1")),
                    ingested_at_unix_ms: 1_796_590_000_001,
                    nats_stream_seq: Some(2),
                },
                payload_sha256: prefixed_sha256(&canonical_ascii_json_bytes(&payload1).unwrap()),
                payload: payload1,
            },
        ],
    };
    server.state.lock().unwrap().shards.insert(
        shard_id.hyphenated().to_string(),
        serde_json::to_value(&shard_spec).unwrap(),
    );

    let shard_ctx_req = WorkerShardContextRequest::new(
        mission_id,
        attempt_id,
        shard_id,
        String::from("pod-shard-0001"),
    )
    .unwrap();
    let shard_ctx = client
        .fetch_shard_context("shard-ctx-1", &shard_ctx_req)
        .await
        .unwrap();
    assert_eq!(shard_ctx.resume_after_index, None);
    assert_eq!(shard_ctx.shard.items.len(), 2);

    let item0_outcome = BatchItemOutcome {
        item_index: 0,
        event_id: String::from("evt-0"),
        ordering_key: Some(String::from("k-0")),
        disposition: ItemDisposition::Succeeded {
            result_sha256: prefixed_sha256(b"item-0-ok"),
        },
        observed_at_unix_secs: now_unix_secs(),
    };
    let commit_req = WorkerItemCommitRequest::new(
        mission_id,
        attempt_id,
        shard_id,
        String::from("pod-shard-0001"),
        item0_outcome,
    )
    .unwrap();
    let commit_rcpt = client
        .commit_shard_item("item-commit-0", &commit_req)
        .await
        .unwrap();
    assert_eq!(commit_rcpt.last_committed_index, 0);

    // Relecture /shard-context après commit item 0 -> resume_after_index == Some(0).
    let shard_ctx_resumed = client
        .fetch_shard_context("shard-ctx-2", &shard_ctx_req)
        .await
        .unwrap();
    assert_eq!(shard_ctx_resumed.resume_after_index, Some(0));

    // Soumission /batch-report avec les 3 en-têtes v2 obligatoires.
    let report1 = execute_batch_shard(
        &shard_spec,
        &mission_id.hyphenated().to_string(),
        &attempt_id.hyphenated().to_string(),
        None,
        |_| ItemDisposition::Succeeded {
            result_sha256: prefixed_sha256(b"ok"),
        },
        now_unix_secs,
    )
    .unwrap();
    let report_req1 = WorkerBatchReportRequest::from_report(report1).unwrap();
    let report_rcpt = client
        .submit_batch_report("batch-report-1", &report_req1)
        .await
        .unwrap();
    assert_eq!(report_rcpt.shard_id, shard_id.hyphenated().to_string());

    // Conflit 409 REPORT_DIGEST_CONFLICT sur second rapport différent pour même shard.
    let report2 = execute_batch_shard(
        &shard_spec,
        &mission_id.hyphenated().to_string(),
        &attempt_id.hyphenated().to_string(),
        None,
        |_| ItemDisposition::FailedDlq {
            error_code: String::from("E_DIFF"),
            reason: String::from("digest conflict test"),
        },
        now_unix_secs,
    )
    .unwrap();
    let report_req2 = WorkerBatchReportRequest::from_report(report2).unwrap();
    let report_conflict = client
        .submit_batch_report("batch-report-2", &report_req2)
        .await
        .unwrap_err();
    assert!(matches!(
        report_conflict,
        BootstrapError::AifmConflict {
            status: 409,
            ref code,
            ..
        } if code == ERR_REPORT_DIGEST_CONFLICT
    ));

    // Fencing 409 STALE_ATTEMPT_FENCED sur /item-commit.
    server.state.lock().unwrap().stale_attempt_fence = true;
    let fenced = client
        .commit_shard_item("item-commit-fenced", &commit_req)
        .await
        .unwrap_err();
    assert!(matches!(
        fenced,
        BootstrapError::AifmConflict {
            status: 409,
            ref code,
            ..
        } if code == ERR_STALE_ATTEMPT_FENCED
    ));
}

#[tokio::test]
async fn t_v2_hector_local_pro_pairing_persists_0600_enforces_local_only_and_rejects_claude() {
    let pki = PkiBundle::generate();
    let server = MockAifmV2Server::start(&pki, true).await;
    let dir = local_test_dir("v2-hector-pair").unwrap();

    // 1. Chemin sous .claude/ -> refusé avant tout réseau (INV-046).
    let claude_req = WorkerPairRequest {
        pairing_ref: RedactedPairingRef::parse("pair-intent-claude").unwrap(),
        endpoint_url: server.origin.clone(),
        state_dir: dir.path().join(".claude/pair-state"),
        server_ca_pem_path: Some(pki.ca_pem_path.clone()),
    };
    let claude_err = run_worker_pair(&claude_req, now_unix_secs)
        .await
        .unwrap_err();
    assert!(matches!(
        claude_err,
        BootstrapError::Platform(PlatformError::ForbiddenDocumentationPath { .. })
    ));
    assert!(server.state.lock().unwrap().requests_seen.is_empty());

    // 2. Réponse allow_external=true du serveur -> rejetée fail-closed.
    server.state.lock().unwrap().pairing_allow_external_override = Some(true);
    let bad_ext_req = WorkerPairRequest {
        pairing_ref: RedactedPairingRef::parse("pair-intent-ext").unwrap(),
        endpoint_url: server.origin.clone(),
        state_dir: dir.path().join("bad-ext-state"),
        server_ca_pem_path: Some(pki.ca_pem_path.clone()),
    };
    assert!(matches!(
        run_worker_pair(&bad_ext_req, now_unix_secs)
            .await
            .unwrap_err(),
        BootstrapError::IntegrityViolation { .. }
    ));
    server.state.lock().unwrap().pairing_allow_external_override = None;

    // 3. Appairage nominal -> 0600, allow_external=false, local_only, zero ports d'écoute.
    let pair_dir = dir.path().join("local-pro-state");
    let ok_req = WorkerPairRequest {
        pairing_ref: RedactedPairingRef::parse("pair-intent-valid-999").unwrap(),
        endpoint_url: server.origin.clone(),
        state_dir: pair_dir.clone(),
        server_ca_pem_path: Some(pki.ca_pem_path.clone()),
    };
    let outcome = run_worker_pair(&ok_req, now_unix_secs).await.unwrap();
    assert_eq!(outcome.status, "paired");
    assert!(!outcome.allow_external);
    assert_eq!(outcome.model_policy, WorkerModelPolicy::LocalOnly);
    assert_eq!(outcome.listening_ports_opened, 0);

    let loaded_local_pro = PairedLocalProConfig::load_from_path(&outcome.config_path).unwrap();
    for private_file in [
        loaded_local_pro.server_ca_pem_path.clone(),
        loaded_local_pro.client_cert_pem_path.clone(),
        loaded_local_pro.client_key_pem_path.clone(),
        pair_dir.join("paired-identity.json"),
        pair_dir.join("local-pro-config.json"),
    ] {
        let mode = std::fs::symlink_metadata(&private_file).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o600, "{} doit être en 0600", private_file.display());
    }
    assert!(
        loaded_local_pro
            .client_key_pem_path
            .to_string_lossy()
            .contains(&format!("gen-{}", outcome.generation)),
        "CDX-UNL-030: le matériel PEM doit être isolé par génération pour bascule atomique"
    );
    for private_dir in [&pair_dir, &outcome.rendezvous_dir, &outcome.data_root] {
        let mode = std::fs::symlink_metadata(private_dir).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o700, "{} doit être en 0700", private_dir.display());
    }

    assert!(!loaded_local_pro.allow_external);
    assert_eq!(loaded_local_pro.model_policy, WorkerModelPolicy::LocalOnly);

    let bound = loaded_local_pro
        .bind_mission(
            next_v4(),
            next_v4(),
            format!("sha256:{}", "a".repeat(64)),
            format!("sha256:{}", "b".repeat(64)),
            Some(UNLEASH_REVISION.to_owned()),
            Some(pair_dir.join("mission-state.json")),
        )
        .unwrap();
    let unified = WorkerBootstrapConfig::V2(bound);
    let requests_after_pair = server.state.lock().unwrap().requests_seen.len();
    let cloud_err = run_worker_v2_with_options(
        &unified,
        WorkerV2RunOptions {
            requires_external_llm: true,
            ..WorkerV2RunOptions::default()
        },
        |_ctx| async move { panic!("cloud relay interdit en Local Pro") },
        now_unix_secs,
    )
    .await
    .unwrap_err();
    assert!(matches!(cloud_err, BootstrapError::ConfigValidation { .. }));
    assert_eq!(
        server.state.lock().unwrap().requests_seen.len(),
        requests_after_pair
    );
}

#[tokio::test]
async fn t_v2_real_c12_stateful_semantics_sequence_replay_revocation_and_bounds() {
    let pki = PkiBundle::generate();
    let ipc = MockIpcDaemon::start();
    let server = MockAifmV2Server::start(&pki, false).await;
    server.state.lock().unwrap().enforce_monotonic_event_seq = true;
    let dir = local_test_dir("v2-real-c12-semantics").unwrap();

    // 1. Pod 1 -> Pod 2 resume against strict C12 mission-wide monotonic event sequence
    //    (Pod 1 emits seq=1,2; Pod 2 MUST emit seq=3,4 even WITHOUT Pod 1's local journal file!).
    let mission_id = next_v4();
    let pod1_attempt = next_v4();
    let pod2_attempt = next_v4();
    let project_id = next_v4();
    let action_id = next_v4();
    let action_canonical_digest = format!("sha256:{}", "7".repeat(64));
    let guard_approval_digest = format!("sha256:{}", "8".repeat(64));
    let approval_receipt_digest = format!("sha256:{}", "9".repeat(64));
    let approval_req_id = String::from("appr_v1_abcdef0123456789abcdef0123456789");
    let prev_eval_id = String::from("eval_phase1_monotonic_01");
    let connector_id = String::from("erp-mail");

    register_mission(
        &server,
        mission_id,
        pod1_attempt,
        project_id,
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    let pod1_cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        pod1_attempt,
        dir.path().join("mono-pod1-state.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let act_d = action_canonical_digest.clone();
    let guard_d = guard_approval_digest.clone();
    let req_id_c = approval_req_id.clone();
    let prev_eval_c = prev_eval_id.clone();
    let conn_c = connector_id.clone();
    let suspend = match run_worker_v2_with_options(
        &pod1_cfg,
        WorkerV2RunOptions::default(),
        |_ctx| async move {
            Ok(WorkerStepDecision::RequireApproval(Box::new(
                PendingApprovalSpec {
                    approval_request_id: req_id_c,
                    action_id,
                    previous_evaluation_id: prev_eval_c,
                    action_canonical_digest: act_d,
                    guard_approval_digest: Some(guard_d),
                    approval_expires_at: Some(now_unix_secs() + 900),
                    connector_id: Some(conn_c),
                    step_id: String::from("erp_write"),
                    action_verb: String::from("connector.write"),
                    target_scope: String::from("erp:orders"),
                    action_payload: json!({ "order_id": "ORD-1" }),
                    local_state_cursor: None,
                },
            )))
        },
        now_unix_secs,
    )
    .await
    .expect("Pod 1 suspend must succeed")
    {
        WorkerV2Outcome::WaitingHumanApproval(rep) => rep,
        other @ WorkerV2Outcome::Completed(_) => {
            panic!("expected WaitingHumanApproval, got {other:?}")
        }
    };

    let saved_ckpt = server
        .state
        .lock()
        .unwrap()
        .checkpoints
        .get(&mission_id.hyphenated().to_string())
        .unwrap()
        .clone();
    let ckpt_b64 = saved_ckpt["checkpoint_payload_b64"]
        .as_str()
        .unwrap()
        .to_owned();
    let ckpt_digest = suspend.checkpoint_digest.clone();

    register_mission(
        &server,
        mission_id,
        pod2_attempt,
        project_id,
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    server.state.lock().unwrap().resume_contexts.insert(
        format!("{}:{}", mission_id.hyphenated(), pod2_attempt.hyphenated()),
        ResumeMockReply::Ok(json!({
            "schema_version": SCHEMA_RESUME_CONTEXT_V2,
            "correlation_id": next_v4().hyphenated().to_string(),
            "mission_id": mission_id.hyphenated().to_string(),
            "attempt_id": pod2_attempt.hyphenated().to_string(),
            "checkpoint_state": "WAITING_HUMAN_APPROVAL",
            "checkpoint_digest": ckpt_digest,
            "checkpoint_payload_b64": ckpt_b64,
            "approval_request_id": approval_req_id,
            "action_id": action_id.hyphenated().to_string(),
            "action_canonical_digest": action_canonical_digest,
            "approval_receipt_digest": approval_receipt_digest,
            "approval_resolution": {
                "approval_id": next_v4().hyphenated().to_string(),
                "previous_evaluation_id": prev_eval_id,
                "decision": "approved",
                "actor_id": "human:louis",
                "decided_at_ms": 1_767_225_600_500_i64,
                "approval_digest": guard_approval_digest
            },
            "tool_proxy_execution_nonce": next_v4().hyphenated().to_string()
        })),
    );
    // Simulate a brand-new ephemeral Pod 2 with NO Pod 1 local checkpoint journal file!
    let pod2_cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        pod2_attempt,
        dir.path().join("mono-pod2-state.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let resumed = run_worker_resume_with_options(
        &pod2_cfg,
        WorkerResumeOptions {
            pod_uid: Some(String::from("pod2-ephemeral-001")),
            checkpoint_digest: Some(ckpt_digest.clone()),
            ..WorkerResumeOptions::default()
        },
        now_unix_secs,
    )
    .await
    .expect("Pod 2 resume MUST succeed against strict C12 mission-wide sequence monotonicity");
    assert_eq!(resumed.status, "executed");
    let seqs: Vec<u64> = server
        .state
        .lock()
        .unwrap()
        .events
        .iter()
        .filter(|e| e["mission_id"].as_str() == Some(&mission_id.hyphenated().to_string()))
        .map(|e| e["sequence"].as_u64().unwrap())
        .collect();
    assert_eq!(
        seqs,
        vec![1, 2, 3, 4],
        "mission-wide event sequences must be strictly monotonic"
    );

    // 2. Pod 2 against a REVOKED mission where C12 rejects EVERY route (including /events & /resume-context)
    //    with 403 MISSION_REVOKED -> MUST return Ok(status="mission_revoked", external_effects_executed=0)
    //    without crashing on /events before /resume-context!
    let rev_mission = next_v4();
    let rev_pod2 = next_v4();
    register_mission(
        &server,
        rev_mission,
        rev_pod2,
        project_id,
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    server
        .state
        .lock()
        .unwrap()
        .revoked_missions
        .insert(rev_mission.hyphenated().to_string());
    let rev_cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        rev_mission,
        rev_pod2,
        dir.path().join("rev-pod2-state.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let rev_outcome = run_worker_resume_with_options(
        &rev_cfg,
        WorkerResumeOptions {
            pod_uid: Some(String::from("pod2-revoked-001")),
            checkpoint_digest: Some(format!("sha256:{}", "c".repeat(64))),
            ..WorkerResumeOptions::default()
        },
        now_unix_secs,
    )
    .await
    .expect("Pod 2 on revoked mission MUST return clean Ok(mission_revoked), not crash on /events");
    assert_eq!(rev_outcome.status, "mission_revoked");
    assert_eq!(rev_outcome.external_effects_executed, 0);
    assert_eq!(
        rev_outcome.rejection_code.as_deref(),
        Some(ERR_MISSION_REVOKED)
    );

    // 3. Real C12 idempotent replay semantics:
    //    (a) /artifacts HTTP 200 replay returns cached original correlation_id even when caller sends a new X-Correlation-Id
    //    (b) /tool-proxy/execute with replayed=true returns cached original correlation_id
    let (validated, material) = pod1_cfg.validate_and_load().unwrap();
    let client = unleash_aifm_bootstrap::AifmHttpClient::new(&validated.trust, &material)
        .unwrap()
        .with_allow_external(true);
    let art_req = WorkerArtifactRequest::new(
        mission_id,
        pod1_attempt,
        String::from("step_replay"),
        ArtifactKind::Report,
        String::from("replay.txt"),
        String::from("text/plain"),
        b"hello real c12 replay",
        None,
    )
    .unwrap();
    let (first_rcpt, first_replayed) = client
        .deposit_artifact("idem-cross-corr-replay", &art_req)
        .await
        .unwrap();
    assert!(!first_replayed);
    let (second_rcpt, second_replayed) = client
        .deposit_artifact("idem-cross-corr-replay", &art_req)
        .await
        .expect("HTTP 200 idempotent replay with cached original correlation_id MUST succeed");
    assert!(second_replayed);
    assert_eq!(second_rcpt.artifact_id, first_rcpt.artifact_id);
    assert_eq!(second_rcpt.correlation_id, first_rcpt.correlation_id);

    let orig_tpx_cid = next_v4().hyphenated().to_string();
    server
        .state
        .lock()
        .unwrap()
        .next_tool_proxy_replayed_original_cid = Some(orig_tpx_cid.clone());
    let tpx_req = ToolProxyExecuteRequest::new(
        mission_id,
        pod1_attempt,
        String::from("pod-replay-001"),
        next_v4(),
        next_v4(),
        format!("sha256:{}", "9".repeat(64)),
        String::from("erp-mail"),
        json!({ "op": "noop" }),
    )
    .unwrap();
    let tpx_resp = client
        .execute_tool_proxy_once("idem-tpx-replayed-cid", &tpx_req)
        .await
        .expect(
            "replayed=true Tool Proxy response with cached original correlation_id MUST succeed",
        );
    assert!(tpx_resp.replayed);
    assert_eq!(tpx_resp.correlation_id, orig_tpx_cid);

    //    (c) Cross-process idempotent replays on /llm-relay, /events, /checkpoint, and /resume-context:
    //        each second call emits a brand new X-Correlation-Id header, while C12 returns the cached
    //        original JSON body verbatim (with original non-nil correlation_id). All 4 MUST succeed,
    //        while a nil body correlation_id MUST be rejected fail-closed.
    let llm_req = WorkerLlmRelayRequest::new(
        mission_id,
        pod1_attempt,
        String::from("step_replay_llm"),
        LlmRelayCapability::Generate,
        String::from("Replay idempotence check"),
        None,
        Some(32),
        Some(String::from("c14-bounded-cloud")),
        true,
    )
    .unwrap();
    let llm_first = client
        .relay_llm("idem-replay-llm-1", &llm_req)
        .await
        .unwrap();
    let llm_second = client
        .relay_llm("idem-replay-llm-1", &llm_req)
        .await
        .expect(
            "/llm-relay cross-process idempotent replay MUST accept cached original correlation_id",
        );
    assert_eq!(llm_second.receipt_id, llm_first.receipt_id);
    assert_eq!(llm_second.correlation_id, llm_first.correlation_id);

    let ev_req = WorkerEventRequest::new(
        mission_id,
        pod1_attempt,
        99,
        WorkerEventKind::StepCompleted,
        String::from("step_replay_ev"),
        String::from("completed"),
        80,
        None,
        None,
    )
    .unwrap();
    let ev_first = client
        .publish_event("idem-replay-event-1", &ev_req)
        .await
        .unwrap();
    let ev_second = client
        .publish_event("idem-replay-event-1", &ev_req)
        .await
        .expect(
            "/events cross-process idempotent replay MUST accept cached original correlation_id",
        );
    assert_eq!(ev_second.event_id, ev_first.event_id);
    assert_eq!(ev_second.correlation_id, ev_first.correlation_id);

    let ckpt_bytes = br#"{"cursor":"replay-test"}"#;
    let ckpt_b64 = BASE64_STANDARD.encode(ckpt_bytes);
    let ckpt_digest = prefixed_sha256(ckpt_bytes);
    let ckpt_req = WorkerCheckpointRequest::new_paused_retryable(
        mission_id,
        pod1_attempt,
        String::from("step_replay_ckpt"),
        ckpt_b64.clone(),
        ckpt_digest.clone(),
    )
    .unwrap();
    let ckpt_first = client
        .save_checkpoint("idem-replay-ckpt-1", &ckpt_req)
        .await
        .unwrap();
    let ckpt_second = client
        .save_checkpoint("idem-replay-ckpt-1", &ckpt_req)
        .await
        .expect("/checkpoint cross-process idempotent replay MUST accept cached original correlation_id");
    assert_eq!(ckpt_second.checkpoint_id, ckpt_first.checkpoint_id);
    assert_eq!(ckpt_second.correlation_id, ckpt_first.correlation_id);

    let replay_resume_key = format!("{}:{}", mission_id.hyphenated(), pod1_attempt.hyphenated());
    server.state.lock().unwrap().resume_contexts.insert(
        replay_resume_key,
        ResumeMockReply::Ok(json!({
            "schema_version": SCHEMA_RESUME_CONTEXT_V2,
            "correlation_id": next_v4().hyphenated().to_string(),
            "mission_id": mission_id.hyphenated().to_string(),
            "attempt_id": pod1_attempt.hyphenated().to_string(),
            "checkpoint_state": "PAUSED_RETRYABLE",
            "checkpoint_payload_b64": ckpt_b64,
            "checkpoint_digest": ckpt_digest,
        })),
    );
    let res_req = WorkerResumeContextRequest::new(
        mission_id,
        pod1_attempt,
        String::from("pod-replay-002"),
        ckpt_digest.clone(),
    )
    .unwrap();
    let res_first = client
        .fetch_resume_context("idem-replay-resume-1", &res_req)
        .await
        .unwrap();
    let res_second = client
        .fetch_resume_context("idem-replay-resume-1", &res_req)
        .await
        .expect("/resume-context cross-process idempotent replay MUST accept cached original correlation_id");
    assert_eq!(res_second.correlation_id, res_first.correlation_id);
    assert_eq!(res_second.checkpoint_digest, ckpt_digest);

    //    (d) Nil body correlation_id MUST be rejected fail-closed even on replay-tolerant routes.
    server.state.lock().unwrap().force_next_body_correlation_id =
        Some(String::from("00000000-0000-0000-0000-000000000000"));
    let ev_nil_req = WorkerEventRequest::new(
        mission_id,
        pod1_attempt,
        100,
        WorkerEventKind::StepCompleted,
        String::from("step_nil_cid"),
        String::from("completed"),
        90,
        None,
        None,
    )
    .unwrap();
    let ev_nil_err = client
        .publish_event("idem-nil-event-cid", &ev_nil_req)
        .await
        .unwrap_err();
    assert!(
        matches!(ev_nil_err, BootstrapError::IntegrityViolation { .. }),
        "nil body correlation_id on /events MUST be rejected: {ev_nil_err:?}"
    );

    // 4. Schema bounds: nats_stream_seq == Some(0) rejected, UTF-8 multi-byte reason (200 chars = 400 bytes) accepted,
    //    and submit_batch_report validates tampered report_sha256 before network IO.
    let payload_val = json!({"k": 1});
    let payload_sha =
        prefixed_sha256(&unleash_aifm_bootstrap::canonical_ascii_json_bytes(&payload_val).unwrap());
    let bad_shard = unleash_aifm_bootstrap::BatchShardSpec {
        schema_version: String::from(unleash_aifm_bootstrap::SCHEMA_BATCH_SHARD_V2),
        shard_id: next_v4().hyphenated().to_string(),
        tenant_id: next_v4().hyphenated().to_string(),
        workflow: String::from("wf-bounds"),
        workflow_revision: 1,
        mission_kind: MissionKind::WorkflowRun,
        execution_profile: unleash_aifm_bootstrap::ExecutionProfile::PerEvent,
        max_items: 1,
        circuit_breaker_failure_ratio_bps: 2000,
        circuit_breaker_min_samples: 1,
        items: vec![unleash_aifm_bootstrap::BatchShardItem {
            item_index: 0,
            trigger: unleash_aifm_bootstrap::EventTriggerMetadata {
                event_id: String::from("evt-0"),
                ordering_key: None,
                ingested_at_unix_ms: 1_767_225_600_000,
                nats_stream_seq: Some(0),
            },
            payload_sha256: payload_sha,
            payload: payload_val,
        }],
    };
    assert!(
        bad_shard.validate().is_err(),
        "nats_stream_seq == Some(0) must be rejected (OpenAPI minimum: 1)"
    );

    let utf8_reason = "é".repeat(200); // 200 chars (<= 256), 400 UTF-8 bytes (> 256)
    let utf8_item = unleash_aifm_bootstrap::BatchItemOutcome {
        item_index: 0,
        event_id: String::from("evt-utf8"),
        ordering_key: None,
        disposition: unleash_aifm_bootstrap::ItemDisposition::FailedDlq {
            error_code: String::from("ERR_UTF8"),
            reason: utf8_reason,
        },
        observed_at_unix_secs: 1_767_225_600,
    };
    assert!(
        utf8_item.validate().is_ok(),
        "200 Unicode chars reason (400 UTF-8 bytes <= 256 chars) must be accepted"
    );

    let bad_report = unleash_aifm_bootstrap::WorkerBatchReportRequest {
        schema_version: String::from(unleash_aifm_bootstrap::SCHEMA_BATCH_REPORT_REQUEST_V2),
        report_sha256: format!("sha256:{}", "0".repeat(64)),
        report: unleash_aifm_bootstrap::BatchShardReport {
            shard_id: next_v4().hyphenated().to_string(),
            tenant_id: next_v4().hyphenated().to_string(),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: pod1_attempt.hyphenated().to_string(),
            workflow: String::from("wf-bounds"),
            workflow_revision: 1,
            succeeded_count: 1,
            retryable_count: 0,
            failed_dlq_count: 0,
            outcome_unknown_count: 0,
            skipped_circuit_open_count: 0,
            circuit_breaker_tripped: false,
            last_committed_index: Some(0),
            items: vec![unleash_aifm_bootstrap::BatchItemOutcome {
                item_index: 0,
                event_id: String::from("evt-0"),
                ordering_key: None,
                disposition: unleash_aifm_bootstrap::ItemDisposition::Succeeded {
                    result_sha256: format!("sha256:{}", "1".repeat(64)),
                },
                observed_at_unix_secs: 1_767_225_600,
            }],
        },
    };
    let reqs_before = server.state.lock().unwrap().requests_seen.len();
    let bad_rep_err = client
        .submit_batch_report("idem-bad-batch-digest", &bad_report)
        .await
        .unwrap_err();
    assert!(matches!(
        bad_rep_err,
        BootstrapError::IntegrityViolation { .. }
    ));
    assert_eq!(
        server.state.lock().unwrap().requests_seen.len(),
        reqs_before,
        "submit_batch_report MUST reject tampered report_sha256 locally before network IO"
    );
}

#[tokio::test]
async fn t_v2_failed_local_run_never_reports_completed() {
    use std::time::Duration;
    use unleash_aifm_bootstrap::{
        BootstrapOptions, ReviewRunOptions, is_terminal_completed_run_state,
        validate_worker_step_completion_state,
    };

    // Contrôle direct du garde d'état terminal (completed/succeeded uniquement).
    assert!(is_terminal_completed_run_state("completed"));
    assert!(is_terminal_completed_run_state("succeeded"));
    for blocked in [
        "failed",
        "cancelled",
        "aborted",
        "running",
        "timeout",
        "timed_out",
    ] {
        assert!(!is_terminal_completed_run_state(blocked));
        assert!(validate_worker_step_completion_state(blocked).is_err());
    }

    let pki = PkiBundle::generate();
    let ipc = MockIpcDaemon::start();
    let server = MockAifmV2Server::start(&pki, false).await;
    let state_dir = local_test_dir("v2-aud-002-matrix").unwrap();

    // 1) État "completed" (workflow body.kind == "sequence" évalué honnêtement) -> Completed + RUN_COMPLETED.
    {
        let mission_id = next_v4();
        let attempt_id = next_v4();
        let project_id = next_v4();
        register_mission(
            &server,
            mission_id,
            attempt_id,
            project_id,
            true,
            MissionKind::WorkflowRun,
            None,
            None,
        );
        let cfg = build_v2_config(
            &pki,
            &ipc,
            &server.origin,
            mission_id,
            attempt_id,
            state_dir.path().join("state-completed.json"),
            false,
            None,
            None,
        );
        let ok = run_worker_v2_with_options(
            &cfg,
            WorkerV2RunOptions::default(),
            |ctx| async move {
                assert_eq!(ctx.local_run_state, "completed");
                validate_worker_step_completion_state(&ctx.local_run_state)?;
                Ok(WorkerStepDecision::Complete(WorkerStepOutput {
                    artifacts: Vec::new(),
                    llm_calls: 0,
                    tool_calls: 0,
                    steps_completed: 1,
                    steps_total: 1,
                    callback_operations_completed: 1,
                }))
            },
            now_unix_secs,
        )
        .await
        .expect("completed local run succeeds");
        assert_eq!(ok.status(), "completed");
        let events = server.state.lock().unwrap().events.clone();
        assert!(events.iter().any(|e| {
            e["mission_id"] == mission_id.hyphenated().to_string()
                && e["event_kind"] == "RUN_COMPLETED"
                && e["status"] == "completed"
        }));
    }

    // 2) État "failed" réel via FIXTURE_WORKFLOW (body.kind == "fail" sans forced_run_state) -> RUN_FAILED + Err.
    {
        let mission_id = next_v4();
        let attempt_id = next_v4();
        let project_id = next_v4();
        register_mission(
            &server,
            mission_id,
            attempt_id,
            project_id,
            true,
            MissionKind::WorkflowRun,
            None,
            None,
        );
        server
            .state
            .lock()
            .unwrap()
            .missions
            .get_mut(&(
                mission_id.hyphenated().to_string(),
                attempt_id.hyphenated().to_string(),
            ))
            .unwrap()
            .use_failing_workflow = true;
        let cfg = build_v2_config(
            &pki,
            &ipc,
            &server.origin,
            mission_id,
            attempt_id,
            state_dir.path().join("state-failed.json"),
            false,
            None,
            None,
        );
        let res = run_worker_v2_with_options(
            &cfg,
            WorkerV2RunOptions::default(),
            |_ctx| async move {
                panic!("step_fn MUST NOT complete a failed local run");
            },
            now_unix_secs,
        )
        .await;
        assert!(
            matches!(res, Err(BootstrapError::DaemonCommandRejected { .. })),
            "failed local run must return DaemonCommandRejected, got: {res:?}"
        );
        let events = server.state.lock().unwrap().events.clone();
        let mid_str = mission_id.hyphenated().to_string();
        assert!(
            !events
                .iter()
                .any(|e| e["mission_id"] == mid_str && e["event_kind"] == "RUN_COMPLETED"),
            "C12 MUST NOT receive RUN_COMPLETED on failed local run"
        );
        assert!(events.iter().any(|e| {
            e["mission_id"] == mid_str && e["event_kind"] == "RUN_FAILED" && e["status"] == "failed"
        }));
    }

    // 2b) AUD-UNL-002 : CommitReview en v2 NE DOIT JAMAIS contourner l'état terminal failed!
    {
        let mission_id = next_v4();
        let attempt_id = next_v4();
        let project_id = next_v4();
        register_mission(
            &server,
            mission_id,
            attempt_id,
            project_id,
            true,
            MissionKind::CommitReview,
            None,
            None,
        );
        server
            .state
            .lock()
            .unwrap()
            .missions
            .get_mut(&(
                mission_id.hyphenated().to_string(),
                attempt_id.hyphenated().to_string(),
            ))
            .unwrap()
            .use_failing_workflow = true;
        let cfg = build_v2_config(
            &pki,
            &ipc,
            &server.origin,
            mission_id,
            attempt_id,
            state_dir.path().join("state-commit-review-failed.json"),
            false,
            None,
            None,
        );
        let res = run_worker_v2_with_options(
            &cfg,
            WorkerV2RunOptions::default(),
            |ctx| async move {
                panic!(
                    "step_fn MUST NOT complete a failed CommitReview local run (state={})",
                    ctx.local_run_state
                );
            },
            now_unix_secs,
        )
        .await;
        assert!(
            matches!(res, Err(BootstrapError::DaemonCommandRejected { .. })),
            "failed CommitReview local run must return DaemonCommandRejected, got: {res:?}"
        );
        let events = server.state.lock().unwrap().events.clone();
        let mid_str = mission_id.hyphenated().to_string();
        assert!(
            !events
                .iter()
                .any(|e| e["mission_id"] == mid_str && e["event_kind"] == "RUN_COMPLETED"),
            "C12 MUST NOT receive RUN_COMPLETED on failed CommitReview local run"
        );
        assert!(events.iter().any(|e| {
            e["mission_id"] == mid_str && e["event_kind"] == "RUN_FAILED" && e["status"] == "failed"
        }));
    }

    // 2c) AUD-UNL-002 : CommitReview en état non terminal "timeout" -> UncertainStartState ("timed_out").
    {
        let mission_id = next_v4();
        let attempt_id = next_v4();
        let project_id = next_v4();
        register_mission(
            &server,
            mission_id,
            attempt_id,
            project_id,
            true,
            MissionKind::CommitReview,
            None,
            None,
        );
        ipc.state.lock().unwrap().forced_run_state = Some(String::from("timeout"));
        let cfg = build_v2_config(
            &pki,
            &ipc,
            &server.origin,
            mission_id,
            attempt_id,
            state_dir.path().join("state-commit-review-timeout.json"),
            false,
            None,
            None,
        );
        let opts = WorkerV2RunOptions {
            review: ReviewRunOptions {
                bootstrap: BootstrapOptions {
                    run_observe_timeout: Duration::from_millis(60),
                    ..BootstrapOptions::default()
                },
                ..ReviewRunOptions::default()
            },
            ..WorkerV2RunOptions::default()
        };
        let res = run_worker_v2_with_options(
            &cfg,
            opts,
            |ctx| async move {
                panic!(
                    "step_fn MUST NOT complete a timed_out CommitReview local run (state={})",
                    ctx.local_run_state
                );
            },
            now_unix_secs,
        )
        .await;
        assert!(
            matches!(
                res,
                Err(BootstrapError::UncertainStartState { ref stage, .. }) if stage == "timed_out"
            ),
            "timeout CommitReview local run must yield UncertainStartState(timed_out), got: {res:?}"
        );
    }

    // 3 & 4) États terminaux non complétés "cancelled" et "aborted" -> RUN_FAILED avec statut exact + Err.
    for term_state in ["cancelled", "aborted"] {
        let mission_id = next_v4();
        let attempt_id = next_v4();
        let project_id = next_v4();
        register_mission(
            &server,
            mission_id,
            attempt_id,
            project_id,
            true,
            MissionKind::WorkflowRun,
            None,
            None,
        );
        ipc.state.lock().unwrap().forced_run_state = Some(String::from(term_state));
        let cfg = build_v2_config(
            &pki,
            &ipc,
            &server.origin,
            mission_id,
            attempt_id,
            state_dir.path().join(format!("state-{term_state}.json")),
            false,
            None,
            None,
        );
        let res = run_worker_v2_with_options(
            &cfg,
            WorkerV2RunOptions::default(),
            |_ctx| async move {
                panic!("step_fn MUST NOT complete a {term_state} local run");
            },
            now_unix_secs,
        )
        .await;
        assert!(
            matches!(res, Err(BootstrapError::DaemonCommandRejected { .. })),
            "{term_state} local run must return DaemonCommandRejected, got: {res:?}"
        );
        let events = server.state.lock().unwrap().events.clone();
        let mid_str = mission_id.hyphenated().to_string();
        assert!(
            !events
                .iter()
                .any(|e| e["mission_id"] == mid_str && e["event_kind"] == "RUN_COMPLETED")
        );
        assert!(events.iter().any(|e| {
            e["mission_id"] == mid_str
                && e["event_kind"] == "RUN_FAILED"
                && e["status"] == term_state
        }));
    }

    // 5 & 6) États "running" (expiration fenêtre configurable) et "timeout" -> UncertainStartState ("timed_out"), jamais Completed.
    for non_done_state in ["running", "timeout"] {
        let mission_id = next_v4();
        let attempt_id = next_v4();
        let project_id = next_v4();
        register_mission(
            &server,
            mission_id,
            attempt_id,
            project_id,
            true,
            MissionKind::WorkflowRun,
            None,
            None,
        );
        ipc.state.lock().unwrap().forced_run_state = Some(String::from(non_done_state));
        let cfg = build_v2_config(
            &pki,
            &ipc,
            &server.origin,
            mission_id,
            attempt_id,
            state_dir
                .path()
                .join(format!("state-{non_done_state}.json")),
            false,
            None,
            None,
        );
        let opts = WorkerV2RunOptions {
            review: ReviewRunOptions {
                bootstrap: BootstrapOptions {
                    run_observe_timeout: Duration::from_millis(60),
                    ..BootstrapOptions::default()
                },
                ..ReviewRunOptions::default()
            },
            ..WorkerV2RunOptions::default()
        };
        let res = run_worker_v2_with_options(
            &cfg,
            opts,
            |_ctx| async move {
                panic!("step_fn MUST NOT complete when local run is {non_done_state}");
            },
            now_unix_secs,
        )
        .await;
        assert!(
            matches!(
                res,
                Err(BootstrapError::UncertainStartState { ref stage, .. }) if stage == "timed_out"
            ),
            "{non_done_state} local run must yield UncertainStartState(timed_out), got: {res:?}"
        );
        let events = server.state.lock().unwrap().events.clone();
        let mid_str = mission_id.hyphenated().to_string();
        assert!(
            !events
                .iter()
                .any(|e| e["mission_id"] == mid_str && e["event_kind"] == "RUN_COMPLETED")
        );
    }
}

#[tokio::test]
async fn t_aud_unl_013_pairing_aborts_oversized_response_streaming_before_eof() {
    let pki = PkiBundle::generate();
    let server = MockAifmV2Server::start(&pki, true).await;
    let dir = local_test_dir("aud-unl-013-pair-oversize").unwrap();

    for mode in [
        PairingOversizeMode::DeclaredContentLength64MibUnfinished,
        PairingOversizeMode::ChunkedStreamExceedingMaxUnfinished,
    ] {
        server.state.lock().unwrap().pairing_oversize_mode = Some(mode);
        let req = WorkerPairRequest {
            pairing_ref: RedactedPairingRef::parse("pair-intent-oversize-check").unwrap(),
            endpoint_url: server.origin.clone(),
            state_dir: dir.path().join("state-oversize"),
            server_ca_pem_path: Some(pki.ca_pem_path.clone()),
        };
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            run_worker_pair(&req, now_unix_secs),
        )
        .await
        .expect("pairing must abort oversized response immediately instead of reading full stream");
        assert!(
            matches!(result, Err(BootstrapError::IntegrityViolation { .. })),
            "oversized pairing response must yield IntegrityViolation, got: {result:?}"
        );
    }
}

#[test]
fn t_aud_x_010_canonical_utf8_matches_ryu_for_small_floats() {
    let val = json!({
        "temperature": 1e-5_f64,
        "epsilon": 1e-7_f64,
        "integral": 2.0_f64,
    });
    let bytes = canonical_utf8_json_bytes(&val).unwrap();
    let s = String::from_utf8(bytes).unwrap();
    assert_eq!(
        s,
        r#"{"epsilon":1e-7,"integral":2.0,"temperature":0.00001}"#
    );
}

#[tokio::test]
async fn t_aud_unl_009_and_011_wired_llm_relay_and_batch_shard_and_piste5_origin() {
    let pki = PkiBundle::generate();
    let server = MockAifmV2Server::start(&pki, true).await;
    let ipc = MockIpcDaemon::start();
    let state_dir = local_test_dir("aud-vague3-wired").unwrap();

    let mission_id = next_v4();
    let attempt_id = next_v4();
    let project_id = next_v4();
    register_mission(
        &server,
        mission_id,
        attempt_id,
        project_id,
        true,
        MissionKind::WorkflowRun,
        None,
        None,
    );

    // 1. AUD-UNL-009: allow_external=false MUST fail closed before network (0 HTTP calls).
    let cfg_local_only = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        attempt_id,
        state_dir.path().join("state-local.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let before_reqs = server.state.lock().unwrap().requests_seen.len();
    let denied = run_worker_llm_relay(
        &cfg_local_only,
        WorkerLlmRelayOptions {
            step_id: String::from("step-gen"),
            capability: LlmRelayCapability::Generate,
            prompt: String::from("bonjour"),
            documents: None,
            max_output_tokens: Some(64),
            provider_id: None,
        },
    )
    .await;
    assert!(
        matches!(denied, Err(BootstrapError::ConfigValidation { .. })),
        "allow_external=false must fail closed before network: {denied:?}"
    );
    assert_eq!(
        server.state.lock().unwrap().requests_seen.len(),
        before_reqs,
        "0 HTTP call permitted when allow_external=false"
    );

    // 2. AUD-UNL-009: allow_external=true executes real mTLS /llm-relay end-to-end.
    let cfg_ext = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        attempt_id,
        state_dir.path().join("state-ext.json"),
        true,
        None,
        None,
    );
    let llm_out = run_worker_llm_relay(
        &cfg_ext,
        WorkerLlmRelayOptions {
            step_id: String::from("step-gen"),
            capability: LlmRelayCapability::Generate,
            prompt: String::from("Synthesize architecture status"),
            documents: None,
            max_output_tokens: Some(128),
            provider_id: None,
        },
    )
    .await
    .expect("wired run_worker_llm_relay must succeed");
    assert_eq!(llm_out.mission_id, mission_id);
    assert!(!llm_out.response.receipt_id.is_empty());

    // 3. AUD-UNL-011: wired run_worker_batch_shard orchestrates /shard-context -> /item-commit -> /batch-report
    //    and respects resume_after_index (skipping item 0, committing only item 1).
    let shard_id = next_v4();
    let tenant_id = Uuid::from_u128(0x7000_0009).hyphenated().to_string();
    let payload0 = json!({ "event": "order", "seq": 0 });
    let payload1 = json!({ "event": "order", "seq": 1 });
    let shard_spec = BatchShardSpec {
        schema_version: String::from(SCHEMA_BATCH_SHARD_V2),
        shard_id: shard_id.hyphenated().to_string(),
        tenant_id,
        workflow: String::from("batch-wf"),
        workflow_revision: 3,
        mission_kind: MissionKind::AutomationReplay,
        execution_profile: ExecutionProfile::MicroBatch,
        max_items: MAX_BATCH_SHARD_ITEMS,
        circuit_breaker_failure_ratio_bps: DEFAULT_CIRCUIT_BREAKER_RATIO_BPS,
        circuit_breaker_min_samples: DEFAULT_CIRCUIT_BREAKER_MIN_SAMPLES,
        items: vec![
            BatchShardItem {
                item_index: 0,
                trigger: EventTriggerMetadata {
                    event_id: String::from("evt-b-0"),
                    ordering_key: Some(String::from("k-0")),
                    ingested_at_unix_ms: 1_796_590_000_000,
                    nats_stream_seq: Some(10),
                },
                payload_sha256: prefixed_sha256(&canonical_ascii_json_bytes(&payload0).unwrap()),
                payload: payload0,
            },
            BatchShardItem {
                item_index: 1,
                trigger: EventTriggerMetadata {
                    event_id: String::from("evt-b-1"),
                    ordering_key: Some(String::from("k-1")),
                    ingested_at_unix_ms: 1_796_590_000_001,
                    nats_stream_seq: Some(11),
                },
                payload_sha256: prefixed_sha256(&canonical_ascii_json_bytes(&payload1).unwrap()),
                payload: payload1,
            },
        ],
    };
    server.state.lock().unwrap().shards.insert(
        shard_id.hyphenated().to_string(),
        serde_json::to_value(&shard_spec).unwrap(),
    );

    // La reprise suppose un reçu C12 et le point de contrôle correspondant à l’item 0.
    server
        .state
        .lock()
        .unwrap()
        .committed_items
        .insert(shard_id.to_string(), 0);
    let checkpoint = state_dir
        .path()
        .join(format!("shard-cb-{mission_id}-{shard_id}.json"));
    std::fs::write(
        &checkpoint,
        serde_json::to_vec(&json!({
            "last_committed_index": 0,
            "breaker": {"executed_samples": 1, "hard_failures": 0, "tripped": false}
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::set_permissions(&checkpoint, PermissionsExt::from_mode(0o600)).unwrap();
    let batch_out = run_worker_batch_shard(
        &cfg_ext,
        WorkerBatchOptions {
            shard_id,
            pod_uid: Some(String::from("pod-batch-0001")),
            resume_after_index: Some(0),
        },
        |item| {
            Ok(ItemDisposition::Succeeded {
                result_sha256: item.payload_sha256.clone(),
            })
        },
        now_unix_secs,
    )
    .await
    .expect("wired run_worker_batch_shard must succeed");
    assert_eq!(batch_out.effective_resume_after_index, Some(0));
    assert_eq!(batch_out.committed_items, 1);
    assert_eq!(batch_out.report.succeeded_count, 1);
    assert_eq!(batch_out.report.items.len(), 1);
    assert_eq!(batch_out.report.items[0].item_index, 1);

    // 4. Piste 5: tool_proxy_endpoint outside allowed_bootstrap_origins must fail closed before network.
    let reqs_before_piste5 = server.state.lock().unwrap().requests_seen.len();
    let bad_proxy = run_worker_resume_with_options(
        &cfg_ext,
        WorkerResumeOptions {
            tool_proxy_endpoint: Some(String::from(
                "https://evil-exfil.example.com/internal/v1/worker-missions/tool-proxy/execute",
            )),
            ..WorkerResumeOptions::default()
        },
        now_unix_secs,
    )
    .await;
    assert!(
        matches!(bad_proxy, Err(BootstrapError::ConfigValidation { .. })),
        "tool_proxy_endpoint outside allowed_bootstrap_origins must fail closed: {bad_proxy:?}"
    );
    assert_eq!(
        server.state.lock().unwrap().requests_seen.len(),
        reqs_before_piste5,
        "0 HTTP call permitted when tool_proxy_endpoint origin is not allowlisted"
    );
}

#[tokio::test]
async fn t_m11_1_4_not_executed_emits_run_failed_and_stage_executed_recovers_missing_report() {
    let pki = PkiBundle::generate();
    let server = MockAifmV2Server::start(&pki, true).await;
    let ipc = MockIpcDaemon::start();
    let dir = local_test_dir("m11-lot1-worker-resume").unwrap();

    let mission_id = next_v4();
    let pod1_attempt = next_v4();
    let project_id = next_v4();
    let action_id = next_v4();
    let approval_req_id = format!("appr_v1_{}", next_v4().simple());
    let prev_eval_id = next_v4().hyphenated().to_string();
    let action_digest =
        unleash_protocol::canonical_sha256(&json!({ "connector": "slack", "channel": "#ops" }))
            .unwrap()
            .as_prefixed_str();
    let guard_digest = unleash_protocol::canonical_sha256(&json!({ "guard": "require_approval" }))
        .unwrap()
        .as_prefixed_str();
    let receipt_digest = unleash_protocol::canonical_sha256(&json!({ "receipt": "approved" }))
        .unwrap()
        .as_prefixed_str();

    // 1. Pod 1 suspend (checkpoint)
    register_mission(
        &server,
        mission_id,
        pod1_attempt,
        project_id,
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    let pod1_cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        pod1_attempt,
        dir.path().join("pod1.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let req_id_c = approval_req_id.clone();
    let prev_eval_c = prev_eval_id.clone();
    let act_dig_c = action_digest.clone();
    let guard_dig_c = guard_digest.clone();
    let suspend_out = run_worker_v2_with_options(
        &pod1_cfg,
        WorkerV2RunOptions::default(),
        |_ctx| async move {
            Ok(WorkerStepDecision::RequireApproval(Box::new(
                PendingApprovalSpec {
                    approval_request_id: req_id_c,
                    action_id,
                    previous_evaluation_id: prev_eval_c,
                    action_canonical_digest: act_dig_c,
                    guard_approval_digest: Some(guard_dig_c),
                    approval_expires_at: Some(now_unix_secs() + 900),
                    connector_id: Some(String::from("slack")),
                    step_id: String::from("step_notify"),
                    action_verb: String::from("connector.notify"),
                    target_scope: String::from("slack:#ops"),
                    action_payload: json!({ "channel": "#ops" }),
                    local_state_cursor: None,
                },
            )))
        },
        now_unix_secs,
    )
    .await
    .unwrap();
    let WorkerV2Outcome::WaitingHumanApproval(suspend) = suspend_out else {
        panic!("expected WaitingHumanApproval");
    };
    let saved_ckpt = server
        .state
        .lock()
        .unwrap()
        .checkpoints
        .get(&mission_id.hyphenated().to_string())
        .unwrap()
        .clone();
    let ckpt_b64 = saved_ckpt["checkpoint_payload_b64"]
        .as_str()
        .unwrap()
        .to_owned();
    let ckpt_digest = suspend.checkpoint_digest.clone();

    let make_approved_ctx = |attempt: Uuid, nonce: Uuid| {
        json!({
            "schema_version": SCHEMA_RESUME_CONTEXT_V2,
            "correlation_id": next_v4().hyphenated().to_string(),
            "mission_id": mission_id.hyphenated().to_string(),
            "attempt_id": attempt.hyphenated().to_string(),
            "checkpoint_state": "WAITING_HUMAN_APPROVAL",
            "checkpoint_digest": ckpt_digest,
            "checkpoint_payload_b64": ckpt_b64,
            "approval_request_id": approval_req_id,
            "action_id": action_id.hyphenated().to_string(),
            "action_canonical_digest": action_digest,
            "approval_receipt_digest": receipt_digest,
            "approval_resolution": {
                "approval_id": next_v4().hyphenated().to_string(),
                "previous_evaluation_id": prev_eval_id,
                "decision": "approved",
                "actor_id": "human:louis",
                "decided_at_ms": 1_767_225_600_500_i64,
                "approval_digest": guard_digest
            },
            "tool_proxy_execution_nonce": nonce.hyphenated().to_string()
        })
    };

    // 2. Part A: ToolExecutionOutcome::NotExecuted MUST emit RUN_FAILED (progress=0, tool_calls=0), NEVER RUN_COMPLETED!
    let not_exec_attempt = next_v4();
    register_mission(
        &server,
        mission_id,
        not_exec_attempt,
        project_id,
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    server.state.lock().unwrap().resume_contexts.insert(
        format!(
            "{}:{}",
            mission_id.hyphenated(),
            not_exec_attempt.hyphenated()
        ),
        ResumeMockReply::Ok(make_approved_ctx(not_exec_attempt, next_v4())),
    );
    server.state.lock().unwrap().next_tool_proxy_outcome = Some(ToolExecutionOutcome::NotExecuted);
    let not_exec_cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        not_exec_attempt,
        dir.path().join("pod2-not-exec.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let not_exec_out = run_worker_resume_with_options(
        &not_exec_cfg,
        WorkerResumeOptions {
            pod_uid: Some(String::from("pod2-m11-not-exec")),
            checkpoint_journal_path: Some(suspend.checkpoint_journal_path.clone()),
            ..WorkerResumeOptions::default()
        },
        now_unix_secs,
    )
    .await
    .unwrap();
    assert_eq!(not_exec_out.status, "not_executed");
    assert_eq!(not_exec_out.external_effects_executed, 0);
    {
        let st = server.state.lock().unwrap();
        let attempt_str = not_exec_attempt.hyphenated().to_string();
        let attempt_events: Vec<&Value> = st
            .events
            .iter()
            .filter(|e| e["attempt_id"] == attempt_str)
            .collect();
        assert!(
            !attempt_events
                .iter()
                .any(|e| e["event_kind"] == "RUN_COMPLETED"),
            "NotExecuted MUST NEVER emit RUN_COMPLETED: {attempt_events:?}"
        );
        let failed = attempt_events
            .iter()
            .find(|e| e["event_kind"] == "RUN_FAILED")
            .expect("NotExecuted MUST emit RUN_FAILED");
        assert_eq!(failed["status"], "not_executed");
        assert_eq!(failed["progress_percent"], 0);
        assert_eq!(failed["counters"]["tool_calls"], 0);
    }

    // 3. Part B: Crash after local stage="executed" (terminal publication pending) recovers idempotently with 0 extra Tool Proxy calls!
    let recover_attempt = next_v4();
    register_mission(
        &server,
        mission_id,
        recover_attempt,
        project_id,
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    let recover_state = dir.path().join("pod2-recover.json");
    let recover_journal = dir.path().join("pod2-recover.resume.json");
    std::fs::write(
        &recover_journal,
        serde_json::to_vec_pretty(&json!({
            "schema_version": "unleash.aifm-resume-journal.v2",
            "mission_id": mission_id.hyphenated().to_string(),
            "attempt_id": recover_attempt.hyphenated().to_string(),
            "pod_uid": "pod2-m11-recover",
            "checkpoint_digest": ckpt_digest,
            "stage": "executed",
            "approval_request_id": approval_req_id,
            "action_id": action_id.hyphenated().to_string(),
            "action_canonical_digest": action_digest,
            "connector_id": "slack",
            "outcome": "EXECUTED",
            "execution_id": "exec-m11-001",
            "replayed": false,
            "reconcilable": false,
            "terminal_publication": ["m11-pending-event", WorkerEventRequest::new(
                mission_id, recover_attempt, 2, WorkerEventKind::RunCompleted,
                String::from("step_notify"), String::from("executed"), 100, None,
                Some(std::collections::BTreeMap::from([
                    ("steps_completed".to_owned(), 1), ("steps_total".to_owned(), 1),
                    ("llm_calls".to_owned(), 0), ("artifacts_deposited".to_owned(), 0),
                    ("tool_calls".to_owned(), 1),
                ])),
            ).unwrap()]
        }))
        .unwrap(),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&recover_journal, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let proxy_calls_before = server.state.lock().unwrap().tool_proxy_calls;
    let recover_cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        recover_attempt,
        recover_state,
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let recovered = run_worker_resume_with_options(
        &recover_cfg,
        WorkerResumeOptions {
            pod_uid: Some(String::from("pod2-m11-recover")),
            checkpoint_digest: Some(ckpt_digest.clone()),
            resume_journal_path: Some(recover_journal.clone()),
            ..WorkerResumeOptions::default()
        },
        now_unix_secs,
    )
    .await
    .expect("stage=executed with terminal publication pending must republish missing final report");
    assert_eq!(recovered.status, "executed");
    assert_eq!(recovered.external_effects_executed, 1);
    assert_eq!(
        server.state.lock().unwrap().tool_proxy_calls,
        proxy_calls_before,
        "republishing missing final report must issue 0 extra Tool Proxy calls"
    );
    {
        let st = server.state.lock().unwrap();
        let attempt_str = recover_attempt.hyphenated().to_string();
        assert!(
            st.events
                .iter()
                .any(|e| e["attempt_id"] == attempt_str && e["event_kind"] == "RUN_COMPLETED"),
            "missing RUN_COMPLETED event must be republished on recovery"
        );
    }
    let third = run_worker_resume_with_options(
        &recover_cfg,
        WorkerResumeOptions {
            pod_uid: Some(String::from("pod2-m11-recover")),
            checkpoint_digest: Some(ckpt_digest),
            resume_journal_path: Some(recover_journal),
            ..WorkerResumeOptions::default()
        },
        now_unix_secs,
    )
    .await
    .unwrap_err();
    assert!(matches!(third, BootstrapError::UncertainStartState { .. }));
}

#[tokio::test]
async fn t_m55_worker_v2_enforces_workspace_least_privilege_and_blocks_cross_workspace_resume() {
    let pki = PkiBundle::generate();
    let server = MockAifmV2Server::start(&pki, true).await;
    let ipc = MockIpcDaemon::start();
    let dir = local_test_dir("m55-worker-v2-ws-isolation").unwrap();

    let ws_b = Uuid::from_u128(0xbbbb_bbbb_bbbb_4bbb_8bbb_bbbb_bbbb_bbbb);
    let ws_c = Uuid::from_u128(0xcccc_cccc_cccc_4ccc_8ccc_cccc_cccc_cccc);
    let ws_d = Uuid::from_u128(0xdddd_dddd_dddd_4ddd_8ddd_dddd_dddd_dddd);

    let mission_id = next_v4();
    let pod1_attempt = next_v4();
    let project_id = next_v4();
    let action_id = next_v4();
    let approval_req_id = format!("appr_v1_{}", next_v4().simple());
    let prev_eval_id = next_v4().hyphenated().to_string();
    let action_digest =
        unleash_protocol::canonical_sha256(&json!({ "connector": "erp", "ws": "ws-rh" }))
            .unwrap()
            .as_prefixed_str();
    let guard_digest = unleash_protocol::canonical_sha256(&json!({ "guard": "m55" }))
        .unwrap()
        .as_prefixed_str();
    let receipt_digest = unleash_protocol::canonical_sha256(&json!({ "receipt": "approved-m55" }))
        .unwrap()
        .as_prefixed_str();

    // 1. Pod 1 started on workspace B: verifies defense-in-depth rejects D & C locally while allowing B + public read,
    // then suspends into a checkpoint sealed with data_workspace_id = B.
    register_mission(
        &server,
        mission_id,
        pod1_attempt,
        project_id,
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    let mut pod1_cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        pod1_attempt,
        dir.path().join("pod1-b.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    if let WorkerBootstrapConfig::V2(ref mut v2) = pod1_cfg {
        v2.data_workspace_id = Some(ws_b);
        v2.data_workspace_slug = Some(String::from("ws-rh"));
        v2.allow_public_workspace_read = Some(true);
    }

    let req_id_c = approval_req_id.clone();
    let prev_eval_c = prev_eval_id.clone();
    let act_dig_c = action_digest.clone();
    let guard_dig_c = guard_digest.clone();
    let suspend_out = run_worker_v2_with_options(
        &pod1_cfg,
        WorkerV2RunOptions::default(),
        move |ctx| async move {
            // Own workspace B: allowed for read & write
            ctx.enforce_document_workspace_access(Some(ws_b), Some("ws-rh"), false)?;
            ctx.enforce_document_workspace_access(Some(ws_b), Some("ws-rh"), true)?;
            // Public workspace: read-only allowed because allow_public_workspace_read = true, write DENIED
            ctx.enforce_document_workspace_access(None, Some("public"), false)?;
            assert!(
                ctx.enforce_document_workspace_access(None, Some("public"), true)
                    .is_err(),
                "write to public workspace MUST be rejected locally"
            );
            // Workspaces D and C: strictly DENIED locally before any network I/O (even for same user W)
            assert!(
                ctx.enforce_document_workspace_access(Some(ws_d), Some("ws-rd"), false)
                    .is_err(),
                "worker on B MUST locally reject access to workspace D"
            );
            assert!(
                ctx.enforce_document_workspace_access(Some(ws_c), Some("ws-compta"), false)
                    .is_err(),
                "worker on B MUST locally reject access to workspace C"
            );
            Ok(WorkerStepDecision::RequireApproval(Box::new(
                PendingApprovalSpec {
                    approval_request_id: req_id_c,
                    action_id,
                    previous_evaluation_id: prev_eval_c,
                    action_canonical_digest: act_dig_c,
                    guard_approval_digest: Some(guard_dig_c),
                    approval_expires_at: Some(now_unix_secs() + 900),
                    connector_id: Some(String::from("erp")),
                    step_id: String::from("step_erp_write"),
                    action_verb: String::from("erp.publish"),
                    target_scope: String::from("erp:ws-rh"),
                    action_payload: json!({ "workspace_id": ws_b.hyphenated().to_string() }),
                    local_state_cursor: None,
                },
            )))
        },
        now_unix_secs,
    )
    .await
    .unwrap();
    let WorkerV2Outcome::WaitingHumanApproval(suspend) = suspend_out else {
        panic!("expected WaitingHumanApproval");
    };
    assert_eq!(suspend.data_workspace_id, Some(ws_b));

    let saved_ckpt = server
        .state
        .lock()
        .unwrap()
        .checkpoints
        .get(&mission_id.hyphenated().to_string())
        .unwrap()
        .clone();
    let ckpt_b64 = saved_ckpt["checkpoint_payload_b64"]
        .as_str()
        .unwrap()
        .to_owned();
    let ckpt_digest = suspend.checkpoint_digest.clone();

    // 2. Pod 2 started on workspace D tries to resume workspace B's checkpoint -> REJECTED FAIL-CLOSED (0 Tool Proxy calls)!
    let pod2_attempt = next_v4();
    register_mission(
        &server,
        mission_id,
        pod2_attempt,
        project_id,
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    server.state.lock().unwrap().resume_contexts.insert(
        format!("{}:{}", mission_id.hyphenated(), pod2_attempt.hyphenated()),
        ResumeMockReply::Ok(json!({
            "schema_version": SCHEMA_RESUME_CONTEXT_V2,
            "correlation_id": next_v4().hyphenated().to_string(),
            "mission_id": mission_id.hyphenated().to_string(),
            "attempt_id": pod2_attempt.hyphenated().to_string(),
            "checkpoint_state": "WAITING_HUMAN_APPROVAL",
            "checkpoint_digest": ckpt_digest,
            "checkpoint_payload_b64": ckpt_b64,
            "approval_request_id": approval_req_id,
            "action_id": action_id.hyphenated().to_string(),
            "action_canonical_digest": action_digest,
            "approval_receipt_digest": receipt_digest,
            "approval_resolution": {
                "approval_id": next_v4().hyphenated().to_string(),
                "previous_evaluation_id": prev_eval_id,
                "decision": "approved",
                "actor_id": "human:user-w",
                "decided_at_ms": 1_767_225_600_500_i64,
                "approval_digest": guard_digest
            },
            "tool_proxy_execution_nonce": next_v4().hyphenated().to_string()
        })),
    );

    let proxy_calls_before = server.state.lock().unwrap().tool_proxy_calls;
    let mut pod2_cfg_d = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        pod2_attempt,
        dir.path().join("pod2-d.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    if let WorkerBootstrapConfig::V2(ref mut v2) = pod2_cfg_d {
        v2.data_workspace_id = Some(ws_d);
        v2.data_workspace_slug = Some(String::from("ws-rd"));
        v2.allow_public_workspace_read = Some(false);
    }

    let cross_ws_err = run_worker_resume_with_options(
        &pod2_cfg_d,
        WorkerResumeOptions {
            pod_uid: Some(String::from("pod2-m55-ws-d")),
            checkpoint_digest: Some(ckpt_digest.clone()),
            ..WorkerResumeOptions::default()
        },
        now_unix_secs,
    )
    .await
    .expect_err(
        "checkpoint from workspace B MUST NEVER be resumed by worker started on workspace D",
    );
    let err_msg = cross_ws_err.to_string();
    assert!(
        err_msg.contains("data_workspace_id") || err_msg.contains("workspace"),
        "error should explain cross-workspace checkpoint mismatch, got: {err_msg}"
    );
    assert_eq!(
        server.state.lock().unwrap().tool_proxy_calls,
        proxy_calls_before,
        "cross-workspace resume refusal MUST happen before any Tool Proxy dispatch (0 calls)"
    );
}

#[tokio::test]
async fn t_opus_070_u2_resume_binds_connector_to_sealed_checkpoint_fail_closed() {
    let pki = PkiBundle::generate();
    let server = MockAifmV2Server::start(&pki, true).await;
    let ipc = MockIpcDaemon::start();
    let dir = local_test_dir("opus-070-u2-sealed-connector").unwrap();

    // 1. Incomplete PendingApprovalSpec (connector_id: None) is rejected fail-closed BEFORE /checkpoint.
    let bad_mission = next_v4();
    let bad_attempt = next_v4();
    let bad_project = next_v4();
    register_mission(
        &server,
        bad_mission,
        bad_attempt,
        bad_project,
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    let bad_cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        bad_mission,
        bad_attempt,
        dir.path().join("pod1-incomplete.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let bad_digest = unleash_protocol::canonical_sha256(&json!({ "op": "missing-conn" }))
        .unwrap()
        .as_prefixed_str();
    let incomplete_err = run_worker_v2_with_options(
        &bad_cfg,
        WorkerV2RunOptions::default(),
        move |_ctx| async move {
            Ok(WorkerStepDecision::RequireApproval(Box::new(
                PendingApprovalSpec {
                    approval_request_id: format!("appr_v1_{}", next_v4().simple()),
                    action_id: next_v4(),
                    previous_evaluation_id: String::from("eval-opus070-incomplete"),
                    action_canonical_digest: bad_digest,
                    guard_approval_digest: None,
                    approval_expires_at: Some(now_unix_secs() + 900),
                    connector_id: None,
                    step_id: String::from("step_missing_conn"),
                    action_verb: String::from("erp.order_calibration"),
                    target_scope: String::from("project:demo"),
                    action_payload: json!({ "qty": 1 }),
                    local_state_cursor: None,
                },
            )))
        },
        now_unix_secs,
    )
    .await
    .expect_err("incomplete WAITING_HUMAN_APPROVAL without connector_id MUST fail closed");
    assert!(matches!(
        incomplete_err,
        BootstrapError::IntegrityViolation { .. }
    ));
    assert!(
        !server
            .state
            .lock()
            .unwrap()
            .checkpoints
            .contains_key(&bad_mission.hyphenated().to_string()),
        "no /checkpoint request must be persisted when connector_id is missing"
    );

    // 2. Pod 1 suspends with sealed connector_id = "erp".
    let mission_id = next_v4();
    let pod1_attempt = next_v4();
    let project_id = next_v4();
    let action_id = next_v4();
    let approval_req_id = format!("appr_v1_{}", next_v4().simple());
    let prev_eval_id = String::from("eval-opus070-u2-01");
    let action_digest = unleash_protocol::canonical_sha256(&json!({ "sensor": "H25", "qty": 4 }))
        .unwrap()
        .as_prefixed_str();
    let guard_digest = unleash_protocol::canonical_sha256(&json!({ "guard": "opus070" }))
        .unwrap()
        .as_prefixed_str();
    let receipt_digest = unleash_protocol::canonical_sha256(&json!({ "receipt": "opus070" }))
        .unwrap()
        .as_prefixed_str();

    register_mission(
        &server,
        mission_id,
        pod1_attempt,
        project_id,
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    let pod1_cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        pod1_attempt,
        dir.path().join("pod1-erp.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let req_id_c = approval_req_id.clone();
    let prev_eval_c = prev_eval_id.clone();
    let act_dig_c = action_digest.clone();
    let guard_dig_c = guard_digest.clone();
    let suspend_out = run_worker_v2_with_options(
        &pod1_cfg,
        WorkerV2RunOptions::default(),
        move |_ctx| async move {
            Ok(WorkerStepDecision::RequireApproval(Box::new(
                PendingApprovalSpec {
                    approval_request_id: req_id_c,
                    action_id,
                    previous_evaluation_id: prev_eval_c,
                    action_canonical_digest: act_dig_c,
                    guard_approval_digest: Some(guard_dig_c),
                    approval_expires_at: Some(now_unix_secs() + 900),
                    connector_id: Some(String::from("erp")),
                    step_id: String::from("step_erp_write"),
                    action_verb: String::from("erp.order_calibration"),
                    target_scope: String::from("project:demo"),
                    action_payload: json!({ "sensor": "H25", "qty": 4 }),
                    local_state_cursor: None,
                },
            )))
        },
        now_unix_secs,
    )
    .await
    .expect("Pod 1 suspend with sealed connector_id=erp must succeed");
    let WorkerV2Outcome::WaitingHumanApproval(suspend) = suspend_out else {
        panic!("expected WaitingHumanApproval");
    };
    let saved_ckpt = server
        .state
        .lock()
        .unwrap()
        .checkpoints
        .get(&mission_id.hyphenated().to_string())
        .unwrap()
        .clone();
    assert_eq!(saved_ckpt["connector_id"], "erp");
    assert_eq!(saved_ckpt["tool_name"], "erp.order_calibration");
    assert_eq!(saved_ckpt["action_summary"], "project:demo");
    let ckpt_b64 = saved_ckpt["checkpoint_payload_b64"]
        .as_str()
        .unwrap()
        .to_owned();
    let ckpt_digest = suspend.checkpoint_digest.clone();

    let make_ctx = |attempt: Uuid, nonce: Uuid| {
        json!({
            "schema_version": SCHEMA_RESUME_CONTEXT_V2,
            "correlation_id": next_v4().hyphenated().to_string(),
            "mission_id": mission_id.hyphenated().to_string(),
            "attempt_id": attempt.hyphenated().to_string(),
            "checkpoint_state": "WAITING_HUMAN_APPROVAL",
            "checkpoint_digest": ckpt_digest,
            "checkpoint_payload_b64": ckpt_b64,
            "approval_request_id": approval_req_id,
            "action_id": action_id.hyphenated().to_string(),
            "action_canonical_digest": action_digest,
            "approval_receipt_digest": receipt_digest,
            "approval_resolution": {
                "approval_id": next_v4().hyphenated().to_string(),
                "previous_evaluation_id": prev_eval_id,
                "decision": "approved",
                "actor_id": "human:approver",
                "decided_at_ms": 1_767_225_600_500_i64,
                "approval_digest": guard_digest
            },
            "tool_proxy_execution_nonce": nonce.hyphenated().to_string()
        })
    };

    // 3. Pod 2 attempting to divert to `--connector-id crm` MUST be refused fail-closed with 0 Tool Proxy calls.
    let pod2_bad_attempt = next_v4();
    register_mission(
        &server,
        mission_id,
        pod2_bad_attempt,
        project_id,
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    server.state.lock().unwrap().resume_contexts.insert(
        format!(
            "{}:{}",
            mission_id.hyphenated(),
            pod2_bad_attempt.hyphenated()
        ),
        ResumeMockReply::Ok(make_ctx(pod2_bad_attempt, next_v4())),
    );
    let pod2_bad_cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        pod2_bad_attempt,
        dir.path().join("pod2-crm.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let proxy_before = server.state.lock().unwrap().tool_proxy_calls;
    let swapped_err = run_worker_resume_with_options(
        &pod2_bad_cfg,
        WorkerResumeOptions {
            pod_uid: Some(String::from("pod2-opus070-divert")),
            checkpoint_digest: Some(ckpt_digest.clone()),
            connector_id: Some(String::from("crm")),
            ..WorkerResumeOptions::default()
        },
        now_unix_secs,
    )
    .await
    .expect_err("divergent --connector-id crm MUST be refused fail-closed against sealed erp");
    assert!(
        matches!(swapped_err, BootstrapError::IntegrityViolation { .. }),
        "expected IntegrityViolation, got: {swapped_err:?}"
    );
    assert_eq!(
        server.state.lock().unwrap().tool_proxy_calls,
        proxy_before,
        "divergent --connector-id MUST emit 0 Tool Proxy calls"
    );

    // 4. Pod 2 confirming the exact sealed `--connector-id erp` succeeds (EXECUTED, 1 Tool Proxy call).
    let pod2_ok_attempt = next_v4();
    register_mission(
        &server,
        mission_id,
        pod2_ok_attempt,
        project_id,
        true,
        MissionKind::WorkflowRun,
        Some(false),
        Some(WorkerModelPolicy::LocalOnly),
    );
    server.state.lock().unwrap().resume_contexts.insert(
        format!(
            "{}:{}",
            mission_id.hyphenated(),
            pod2_ok_attempt.hyphenated()
        ),
        ResumeMockReply::Ok(make_ctx(pod2_ok_attempt, next_v4())),
    );
    let pod2_ok_cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        pod2_ok_attempt,
        dir.path().join("pod2-erp.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let ok_out = run_worker_resume_with_options(
        &pod2_ok_cfg,
        WorkerResumeOptions {
            pod_uid: Some(String::from("pod2-opus070-confirm")),
            checkpoint_digest: Some(ckpt_digest),
            connector_id: Some(String::from("erp")),
            ..WorkerResumeOptions::default()
        },
        now_unix_secs,
    )
    .await
    .expect("matching --connector-id erp MUST succeed");
    assert_eq!(ok_out.status, "executed");
    assert_eq!(ok_out.connector_id.as_deref(), Some("erp"));
    assert_eq!(ok_out.external_effects_executed, 1);
    assert_eq!(
        server.state.lock().unwrap().tool_proxy_calls,
        proxy_before + 1
    );
}

fn make_shard_item_json(
    idx: u32,
    event_id: &str,
    ordering_key: Option<&str>,
    payload: &Value,
) -> Value {
    let payload_sha256 = prefixed_sha256(&canonical_ascii_json_bytes(payload).unwrap());
    let mut trigger = serde_json::Map::new();
    trigger.insert(String::from("event_id"), json!(event_id));
    if let Some(key) = ordering_key {
        trigger.insert(String::from("ordering_key"), json!(key));
    }
    trigger.insert(
        String::from("ingested_at_unix_ms"),
        json!(1_767_225_600_000_i64 + i64::from(idx)),
    );
    trigger.insert(String::from("nats_stream_seq"), json!(u64::from(idx) + 1));
    json!({
        "item_index": idx,
        "trigger": Value::Object(trigger),
        "payload": payload,
        "payload_sha256": payload_sha256,
    })
}

#[tokio::test]
async fn t_astra_030_exact_batch_report_envelope_over_256kib_and_disk_loss_reconciliation() {
    let pki = PkiBundle::generate();
    let ipc = MockIpcDaemon::start();
    let server = MockAifmV2Server::start(&pki, false).await;
    let dir = local_test_dir("astra-030-batch-recovery").unwrap();

    let tenant_id = next_v4();
    let mission_id = next_v4();
    let attempt_id = next_v4();
    let shard_id = next_v4();

    // 1) Avec disque, rapport > 256 KiB (au-delà du plafond 256 KiB des journaux standards) :
    //    couper la réponse TCP après commit C12, puis reprendre avec une horloge avancée (+999 s)
    //    et vérifier : 0 nouvelle exécution d'item, clé Idempotency-Key & octets filaires IDENTIQUES
    //    au bit près, puis suppression de l'enveloppe seulement après vérification du reçu.
    let key_pad = "k".repeat(90);
    let items: Vec<Value> = (0_u32..800)
        .map(|idx| {
            let eid = format!("evt-astra030-{key_pad}-{idx:04}");
            let ord = format!("ord-astra030-{key_pad}-{idx:04}");
            make_shard_item_json(
                idx,
                &eid,
                Some(&ord),
                &json!({ "kind": "invoice", "idx": idx }),
            )
        })
        .collect();
    server.state.lock().unwrap().shards.insert(
        shard_id.hyphenated().to_string(),
        json!({
            "schema_version": SCHEMA_BATCH_SHARD_V2,
            "shard_id": shard_id.hyphenated().to_string(),
            "tenant_id": tenant_id.hyphenated().to_string(),
            "workflow": "wf.astra030.billing",
            "workflow_revision": 1,
            "mission_kind": "workflow_run",
            "execution_profile": "micro_batch",
            "max_items": 850,
            "circuit_breaker_failure_ratio_bps": DEFAULT_CIRCUIT_BREAKER_RATIO_BPS,
            "circuit_breaker_min_samples": DEFAULT_CIRCUIT_BREAKER_MIN_SAMPLES,
            "items": items,
        }),
    );
    server
        .state
        .lock()
        .unwrap()
        .drop_next_batch_report_after_commit = true;

    let state_path = dir.path().join("batch-state.json");
    let cfg = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        attempt_id,
        state_path.clone(),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let exec_count = Arc::new(AtomicU64::new(0));
    let exec_c1 = Arc::clone(&exec_count);
    let first_err = run_worker_batch_shard(
        &cfg,
        WorkerBatchOptions {
            shard_id,
            pod_uid: Some(String::from("pod-astra030-1")),
            resume_after_index: None,
        },
        move |item| {
            exec_c1.fetch_add(1, Ordering::SeqCst);
            Ok(ItemDisposition::Succeeded {
                result_sha256: prefixed_sha256(format!("result-{}", item.item_index).as_bytes()),
            })
        },
        || 1_767_225_600,
    )
    .await
    .expect_err("la coupure TCP post-commit doit échouer sans perdre l'enveloppe");
    assert!(matches!(first_err, BootstrapError::HttpTransport { .. }));
    assert_eq!(exec_count.load(Ordering::SeqCst), 800);

    let envelope_path = dir.path().join(format!(
        "shard-report-envelope-{}-{}-{}.json",
        mission_id.hyphenated(),
        attempt_id.hyphenated(),
        shard_id.hyphenated()
    ));
    assert!(
        envelope_path.is_file(),
        "l'enveloppe doit rester persistée après échec transport"
    );
    let env_meta = std::fs::metadata(&envelope_path).unwrap();
    assert_eq!(env_meta.permissions().mode() & 0o7777, 0o600);
    assert!(
        env_meta.len() > 256 * 1024,
        "l'enveloppe doit dépasser 256 KiB pour prouver ASTRA-030 (len={})",
        env_meta.len()
    );

    // Simuler en plus un /shard-context en cache avec curseur nul (cas décrit par ASTRA-030) :
    // la reprise avec disque doit resoumettre l'enveloppe exacte sans rappeler l'exécuteur ni /shard-context.
    server
        .state
        .lock()
        .unwrap()
        .committed_items
        .remove(&shard_id.hyphenated().to_string());
    let exec_c2 = Arc::clone(&exec_count);
    let resumed = run_worker_batch_shard(
        &cfg,
        WorkerBatchOptions {
            shard_id,
            pod_uid: Some(String::from("pod-astra030-1")),
            resume_after_index: None,
        },
        move |_| {
            exec_c2.fetch_add(1, Ordering::SeqCst);
            panic!("zéro réexécution d'item permise lors de la reprise d'enveloppe ASTRA-030");
        },
        || 1_767_226_599, // Horloge différente : ne doit JAMAIS altérer les octets ni le digest !
    )
    .await
    .expect("resoumission exacte depuis l'enveloppe persistée");
    assert_eq!(exec_count.load(Ordering::SeqCst), 800, "0 item réexécuté");
    assert!(
        !envelope_path.exists(),
        "enveloppe retirée uniquement après reçu vérifié"
    );
    {
        let st = server.state.lock().unwrap();
        assert_eq!(st.batch_report_submissions.len(), 2);
        let (k1, d1, b1) = &st.batch_report_submissions[0];
        let (k2, d2, b2) = &st.batch_report_submissions[1];
        assert_eq!(k1, k2, "Idempotency-Key identique");
        assert_eq!(d1, d2, "X-Request-Digest identique");
        assert_eq!(
            b1, b2,
            "octets filaires /batch-report identiques au bit près"
        );
        assert!(
            b1.len() > 256 * 1024,
            "corps > 256 KiB vérifié ({})",
            b1.len()
        );
    }

    // 2) Sans disque : rapprochement lecture seule AVANT commit puis APRÈS commit,
    //    reçu divergent, tentative remplacée et stockage C12 indisponible.
    let shard2 = next_v4();
    let attempt2 = next_v4();
    let cfg_diskless = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        attempt2,
        dir.path().join("diskless-state.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    // 2a) Avant commit : état en attente de rapprochement (jamais confirmé, 0 rapport fabriqué).
    let before_commit = reconcile_worker_batch_receipt(&cfg_diskless, tenant_id, shard2, None)
        .await
        .unwrap();
    assert!(matches!(
        before_commit,
        BatchReportReconciliationOutcome::PendingReconciliation { ref reason_code, .. }
            if reason_code == "PENDING_RECONCILIATION"
    ));

    // 2b) Stockage C12 indisponible (503) : reste en attente de rapprochement, jamais absence d'effet.
    server.state.lock().unwrap().batch_report_read_unavailable = true;
    let unavailable = reconcile_worker_batch_receipt(&cfg_diskless, tenant_id, shard2, None)
        .await
        .unwrap();
    assert!(matches!(
        unavailable,
        BatchReportReconciliationOutcome::PendingReconciliation { ref reason_code, .. }
            if reason_code == "C12_UNAVAILABLE"
    ));
    server.state.lock().unwrap().batch_report_read_unavailable = false;

    // 2c) Tentative expirée/fencée sur C12 (`EXPIRED_FENCED` -> `ATTEMPT_NOT_COMPLETED`) : jamais substituée.
    server.state.lock().unwrap().batch_report_read_override = Some(json!({
        "schema_version": SCHEMA_ATTEMPT_RECEIPT_STATUS_V2,
        "correlation_id": next_v4().hyphenated().to_string(),
        "status": "ATTEMPT_NOT_COMPLETED",
        "tenant_id": tenant_id.hyphenated().to_string(),
        "mission_id": mission_id.hyphenated().to_string(),
        "shard_id": shard2.hyphenated().to_string(),
        "attempt_id": attempt2.hyphenated().to_string(),
        "attempt_state": "EXPIRED_FENCED",
        "c20_audit_acked": false,
    }));
    let expired = reconcile_worker_batch_receipt(&cfg_diskless, tenant_id, shard2, None)
        .await
        .unwrap();
    assert!(matches!(
        expired,
        BatchReportReconciliationOutcome::PendingReconciliation { ref reason_code, .. }
            if reason_code == "ATTEMPT_NOT_COMPLETED"
    ));

    // 2c-bis) Anti-substitution `current_attempt_id` : si C12 renvoie un autre attempt_id -> fail-closed.
    server.state.lock().unwrap().batch_report_read_override = Some(json!({
        "schema_version": SCHEMA_ATTEMPT_RECEIPT_STATUS_V2,
        "correlation_id": next_v4().hyphenated().to_string(),
        "status": "CONFIRMED_COMPLETED",
        "tenant_id": tenant_id.hyphenated().to_string(),
        "mission_id": mission_id.hyphenated().to_string(),
        "shard_id": shard2.hyphenated().to_string(),
        "attempt_id": next_v4().hyphenated().to_string(),
        "attempt_state": "COMPLETED",
        "c20_audit_acked": true,
        "report_sha256": format!("sha256:{}", "a".repeat(64)),
        "receipt": {
            "schema_version": SCHEMA_BATCH_REPORT_RECEIPT_V2,
            "shard_id": shard2.hyphenated().to_string(),
            "report_sha256": format!("sha256:{}", "a".repeat(64)),
            "queue_paused": false,
            "dlq_routed_count": 0,
            "requeued_count": 0,
            "recorded_at_unix_secs": now_unix_secs(),
        }
    }));
    let substituted = reconcile_worker_batch_receipt(&cfg_diskless, tenant_id, shard2, None)
        .await
        .unwrap();
    assert!(matches!(
        substituted,
        BatchReportReconciliationOutcome::PendingReconciliation { ref reason_code, .. }
            if reason_code == "RECEIPT_INTEGRITY_MISMATCH"
    ));

    // 2d) Reçu incohérent (digest du reçu != report_sha256 de la ligne) -> PendingReconciliation fail-closed.
    server.state.lock().unwrap().batch_report_read_override = Some(json!({
        "schema_version": SCHEMA_ATTEMPT_RECEIPT_STATUS_V2,
        "correlation_id": next_v4().hyphenated().to_string(),
        "status": "CONFIRMED_COMPLETED",
        "tenant_id": tenant_id.hyphenated().to_string(),
        "mission_id": mission_id.hyphenated().to_string(),
        "shard_id": shard2.hyphenated().to_string(),
        "attempt_id": attempt2.hyphenated().to_string(),
        "attempt_state": "COMPLETED",
        "c20_audit_acked": true,
        "report_sha256": format!("sha256:{}", "a".repeat(64)),
        "receipt": {
            "schema_version": SCHEMA_BATCH_REPORT_RECEIPT_V2,
            "shard_id": shard2.hyphenated().to_string(),
            "report_sha256": format!("sha256:{}", "b".repeat(64)),
            "queue_paused": false,
            "dlq_routed_count": 0,
            "requeued_count": 0,
            "recorded_at_unix_secs": now_unix_secs(),
        }
    }));
    let bad_rcpt = reconcile_worker_batch_receipt(&cfg_diskless, tenant_id, shard2, None)
        .await
        .unwrap();
    assert!(matches!(
        bad_rcpt,
        BatchReportReconciliationOutcome::PendingReconciliation { ref reason_code, .. }
            if reason_code == "RECEIPT_INTEGRITY_MISMATCH"
    ));

    // 2e) Après commit durable sur C12 (sans disque local) : restitution du reçu original SEUL
    //     avec la mention canonique "clôture confirmée, rapport indisponible" et 0 nouvelle soumission.
    let submissions_before_read = server.state.lock().unwrap().batch_report_submissions.len();
    let confirmed = reconcile_worker_batch_receipt(
        &cfg,
        tenant_id,
        shard_id,
        Some(&resumed.receipt.report_sha256),
    )
    .await
    .unwrap();
    match confirmed {
        BatchReportReconciliationOutcome::ConfirmedReceiptOnly {
            report_sha256,
            receipt,
            notice,
            attempt_id: confirmed_attempt,
            ..
        } => {
            assert_eq!(confirmed_attempt, attempt_id);
            assert_eq!(report_sha256, resumed.receipt.report_sha256);
            assert_eq!(receipt, resumed.receipt);
            assert_eq!(notice, BATCH_REPORT_CONFIRMED_UNAVAILABLE_NOTICE);
        }
        other @ BatchReportReconciliationOutcome::PendingReconciliation { .. } => {
            panic!("attendu ConfirmedReceiptOnly, obtenu {other:?}")
        }
    }
    // Intention locale divergente refusée même si C12 est Completed.
    let wrong_expected = reconcile_worker_batch_receipt(
        &cfg,
        tenant_id,
        shard_id,
        Some(&format!("sha256:{}", "f".repeat(64))),
    )
    .await
    .unwrap();
    assert!(matches!(
        wrong_expected,
        BatchReportReconciliationOutcome::PendingReconciliation { ref reason_code, .. }
            if reason_code == "RECEIPT_DIGEST_MISMATCH"
    ));
    assert_eq!(
        server.state.lock().unwrap().batch_report_submissions.len(),
        submissions_before_read,
        "la consultation lecture seule ne déclenche jamais de nouvelle soumission"
    );
}

#[tokio::test]
async fn t_astra_028_029_unleash_breaker_takeover_empty_suffix_and_inv035_dlq_contract() {
    let pki = PkiBundle::generate();
    let ipc = MockIpcDaemon::start();
    let server = MockAifmV2Server::start(&pki, false).await;
    let dir = local_test_dir("astra-028-029-contract").unwrap();

    let tenant_id = next_v4();
    let mission_id = next_v4();

    // Cas 1 (ASTRA-028) : relève sans fichier local au curseur 14 (M46) avec circuit déjà ouvert
    // transmis par C12 -> aucune réexécution des positions 0..=14, positions 15..=17 marquées
    // skipped_circuit_open sans appel à l'exécuteur et compteurs suffixe exacts.
    let shard_m46 = next_v4();
    let attempt_m46 = next_v4();
    let items_m46: Vec<Value> = (0_u32..18)
        .map(|idx| {
            let eid = format!("evt-m46-{idx:02}");
            make_shard_item_json(idx, &eid, None, &json!({ "idx": idx }))
        })
        .collect();
    {
        let mut st = server.state.lock().unwrap();
        st.shards.insert(
            shard_m46.hyphenated().to_string(),
            json!({
                "schema_version": SCHEMA_BATCH_SHARD_V2,
                "shard_id": shard_m46.hyphenated().to_string(),
                "tenant_id": tenant_id.hyphenated().to_string(),
                "workflow": "wf.astra028.m46",
                "workflow_revision": 2,
                "mission_kind": "workflow_run",
                "execution_profile": "micro_batch",
                "max_items": 100,
                "circuit_breaker_failure_ratio_bps": DEFAULT_CIRCUIT_BREAKER_RATIO_BPS,
                "circuit_breaker_min_samples": DEFAULT_CIRCUIT_BREAKER_MIN_SAMPLES,
                "items": items_m46,
            }),
        );
        st.committed_items
            .insert(shard_m46.hyphenated().to_string(), 14);
        st.shard_circuit_breakers.insert(
            shard_m46.hyphenated().to_string(),
            serde_json::to_value(ShardCircuitBreakerResumeState {
                last_committed_index: 14,
                executed_samples: 10,
                hard_failures: 8,
                tripped: true,
            })
            .unwrap(),
        );
    }
    let cfg_m46 = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        attempt_m46,
        dir.path().join("pod2-m46-no-local.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let out_m46 = run_worker_batch_shard(
        &cfg_m46,
        WorkerBatchOptions {
            shard_id: shard_m46,
            pod_uid: Some(String::from("pod-astra028-m46")),
            resume_after_index: None,
        },
        |_| panic!("circuit déjà ouvert transmis par C12 : 0 exécution autorisée"),
        || 1_767_225_700,
    )
    .await
    .expect("relève sans fichier local avec coupe-circuit durable C12");
    assert_eq!(out_m46.effective_resume_after_index, Some(14));
    assert_eq!(out_m46.committed_items, 3);
    assert_eq!(out_m46.report.items.len(), 3);
    assert_eq!(out_m46.report.items[0].item_index, 15);
    assert_eq!(out_m46.report.items[2].item_index, 17);
    assert_eq!(out_m46.report.skipped_circuit_open_count, 3);
    assert!(out_m46.report.circuit_breaker_tripped);
    assert_eq!(out_m46.report.last_committed_index, Some(17));

    // Cas 2 (ASTRA-029) : dernier item déjà commité -> rapport de suffixe vide valide
    // (items=[], 5 compteurs=0, last_committed_index=Some(1)), 0 exécution d'item.
    let shard_empty_suffix = next_v4();
    let attempt_empty = next_v4();
    {
        let mut st = server.state.lock().unwrap();
        st.shards.insert(
            shard_empty_suffix.hyphenated().to_string(),
            json!({
                "schema_version": SCHEMA_BATCH_SHARD_V2,
                "shard_id": shard_empty_suffix.hyphenated().to_string(),
                "tenant_id": tenant_id.hyphenated().to_string(),
                "workflow": "wf.astra029.suffix",
                "workflow_revision": 1,
                "mission_kind": "workflow_run",
                "execution_profile": "micro_batch",
                "max_items": 10,
                "circuit_breaker_failure_ratio_bps": DEFAULT_CIRCUIT_BREAKER_RATIO_BPS,
                "circuit_breaker_min_samples": DEFAULT_CIRCUIT_BREAKER_MIN_SAMPLES,
                "items": [
                    make_shard_item_json(0, "evt-s0", None, &json!({ "n": 0 })),
                    make_shard_item_json(1, "evt-s1", None, &json!({ "n": 1 })),
                ],
            }),
        );
        st.committed_items
            .insert(shard_empty_suffix.hyphenated().to_string(), 1);
        st.shard_circuit_breakers.insert(
            shard_empty_suffix.hyphenated().to_string(),
            serde_json::to_value(ShardCircuitBreakerResumeState {
                last_committed_index: 1,
                executed_samples: 2,
                hard_failures: 1,
                tripped: false,
            })
            .unwrap(),
        );
    }
    let cfg_empty = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        attempt_empty,
        dir.path().join("pod2-empty-suffix.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let out_empty = run_worker_batch_shard(
        &cfg_empty,
        WorkerBatchOptions {
            shard_id: shard_empty_suffix,
            pod_uid: Some(String::from("pod-astra029-empty")),
            resume_after_index: None,
        },
        |_| panic!("dernier item déjà commité : 0 exécution d'item"),
        || 1_767_225_710,
    )
    .await
    .expect("suffixe vide valide lorsque le dernier item est déjà commité");
    assert!(out_empty.report.items.is_empty());
    assert_eq!(out_empty.report.succeeded_count, 0);
    assert_eq!(out_empty.report.retryable_count, 0);
    assert_eq!(out_empty.report.failed_dlq_count, 0);
    assert_eq!(out_empty.report.outcome_unknown_count, 0);
    assert_eq!(out_empty.report.skipped_circuit_open_count, 0);
    assert_eq!(out_empty.report.last_committed_index, Some(1));

    // Cas 3 (ASTRA-029 + INV-035) : préfixe de 1 item déjà commité + suffixe portant
    // FailedDlq + OutcomeUnknown + RetryableError -> compteurs exacts, INV-035 préservé sans retry.
    let shard_mix = next_v4();
    let attempt_mix = next_v4();
    {
        let mut st = server.state.lock().unwrap();
        st.shards.insert(
            shard_mix.hyphenated().to_string(),
            json!({
                "schema_version": SCHEMA_BATCH_SHARD_V2,
                "shard_id": shard_mix.hyphenated().to_string(),
                "tenant_id": tenant_id.hyphenated().to_string(),
                "workflow": "wf.astra029.inv035",
                "workflow_revision": 1,
                "mission_kind": "workflow_run",
                "execution_profile": "micro_batch",
                "max_items": 10,
                "circuit_breaker_failure_ratio_bps": DEFAULT_CIRCUIT_BREAKER_RATIO_BPS,
                "circuit_breaker_min_samples": DEFAULT_CIRCUIT_BREAKER_MIN_SAMPLES,
                "items": [
                    make_shard_item_json(0, "evt-m0", None, &json!({ "n": 0 })),
                    make_shard_item_json(1, "evt-m1", None, &json!({ "n": 1 })),
                    make_shard_item_json(2, "evt-m2", None, &json!({ "n": 2 })),
                    make_shard_item_json(3, "evt-m3", None, &json!({ "n": 3 })),
                ],
            }),
        );
        st.committed_items
            .insert(shard_mix.hyphenated().to_string(), 0);
        st.shard_circuit_breakers.insert(
            shard_mix.hyphenated().to_string(),
            serde_json::to_value(ShardCircuitBreakerResumeState {
                last_committed_index: 0,
                executed_samples: 1,
                hard_failures: 0,
                tripped: false,
            })
            .unwrap(),
        );
    }
    let cfg_mix = build_v2_config(
        &pki,
        &ipc,
        &server.origin,
        mission_id,
        attempt_mix,
        dir.path().join("pod2-mix.json"),
        false,
        Some(WorkerModelPolicy::LocalOnly),
        None,
    );
    let mut seen_indices = Vec::new();
    let out_mix = run_worker_batch_shard(
        &cfg_mix,
        WorkerBatchOptions {
            shard_id: shard_mix,
            pod_uid: Some(String::from("pod-astra029-mix")),
            resume_after_index: None,
        },
        |item| {
            seen_indices.push(item.item_index);
            match item.item_index {
                1 => Ok(ItemDisposition::FailedDlq {
                    error_code: String::from("SCHEMA_INVALID"),
                    reason: String::from("champ obligatoire absent"),
                }),
                2 => Ok(ItemDisposition::OutcomeUnknown {
                    action_id: next_v4().hyphenated().to_string(),
                    reconciliation_ref: String::from("rec-inv035-002"),
                }),
                3 => Ok(ItemDisposition::RetryableError {
                    error_code: String::from("RATE_LIMITED"),
                    retry_after_secs: Some(30),
                }),
                other => panic!("index inattendu {other}"),
            }
        },
        || 1_767_225_720,
    )
    .await
    .expect("suffixe mixte DLQ + OutcomeUnknown + Retryable");
    assert_eq!(seen_indices, vec![1, 2, 3]);
    assert_eq!(out_mix.report.failed_dlq_count, 1);
    assert_eq!(out_mix.report.outcome_unknown_count, 1);
    assert_eq!(out_mix.report.retryable_count, 1);
    assert_eq!(out_mix.report.succeeded_count, 0);
    assert_eq!(out_mix.report.last_committed_index, Some(3));
}
