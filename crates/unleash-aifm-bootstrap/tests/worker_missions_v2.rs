// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration complets `worker-missions.v2` (`ADR-25`, Lots 1, 2, 3) :
//! 1. Les 5 `MissionKind`s (`workflow_run`, `automation_replay`, `code_diagnostic_j05`,
//!    `web_research`, `commit_review`) + rétrocompatibilité `aifm.worker-mission.v1`.
//! 2. Relais LLM `/llm-relay` avec rotation dynamique du jeton porteur et refus pré-réseau de
//!    `allow_external=false` / `local_only` / `forbidden` (0 appel HTTP).
//! 3. Dépôt d'artefacts `/artifacts` > 32 KiB (96 KiB) + vérification SHA-256 + récupération
//!    idempotente `/artifacts/read` après perte de réponse TCP.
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

use std::collections::HashMap;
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
    ArtifactInputSpec, BootstrapError, LlmMessageRole, LlmRelayMessage, MissionKind,
    PairedLocalProConfig, PendingApprovalSpec, RedactedPairingRef, ReviewReportInput,
    SCHEMA_HECTOR_PAIRING_CLAIM_V1, SCHEMA_MANIFEST_V1, SCHEMA_MANIFEST_V2,
    SCHEMA_REVIEW_CONTEXT_V1, SCHEMA_REVIEW_REPORT_V1, SCHEMA_START_CLAIM_V1,
    STATUS_WORKER_DECLARATION_RECORDED, STATUS_WORKER_REVIEW_RECORDED, StartClaimDisposition,
    WorkerArtifactReceipt, WorkerBootstrapConfig, WorkerBootstrapConfigV2, WorkerEventCounters,
    WorkerEventRequest, WorkerEventStatus, WorkerLlmRelayRequest, WorkerModelPolicy,
    WorkerPairRequest, WorkerResumeOptions, WorkerStepDecision, WorkerStepOutput, WorkerV2Outcome,
    WorkerV2RunOptions, canonical_ascii_json_bytes, prefixed_sha256, run_worker_pair,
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
    runs: HashMap<Uuid, Value>,
    run_starts: usize,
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
            runs: HashMap::new(),
            run_starts: 0,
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
            if let Some(run) = st.runs.get_mut(&cmd.aggregate_id) {
                run.as_object_mut()
                    .unwrap()
                    .insert(String::from("state"), json!("completed"));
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
}

struct MockAifmV2State {
    expected_bearer: String,
    missions: HashMap<(String, String), MissionSpec>,
    acks: HashMap<(String, String), Value>,
    claims: HashMap<String, String>,
    artifacts: HashMap<String, Value>,
    drop_next_artifact_response: bool,
    events: Vec<Value>,
    checkpoints: HashMap<String, Value>,
    resume_contexts: HashMap<String, Value>,
    llm_relay_calls: usize,
    tool_proxy_calls: usize,
    drop_next_tool_proxy_response: bool,
    pairing_allow_external_override: Option<bool>,
    pairing_expired: bool,
    requests_seen: Vec<String>,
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
            llm_relay_calls: 0,
            tool_proxy_calls: 0,
            drop_next_tool_proxy_response: false,
            pairing_allow_external_override: None,
            pairing_expired: false,
            requests_seen: Vec::new(),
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
    let path = request_line.split_whitespace().nth(1).unwrap().to_owned();
    let mut headers = HashMap::new();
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
    body: &[u8],
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(hdr) = sha_header_name {
        let hex_digest = sha256_hex(body);
        let _ = write!(head, "{hdr}: sha256:{hex_digest}\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await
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
                dispatch_aifm_v2_route(&mut st, &path, &body)
            } else {
                let expected = format!("Bearer {}", st.expected_bearer);
                if headers.get("authorization").map(String::as_str) == Some(expected.as_str()) {
                    dispatch_aifm_v2_route(&mut st, &path, &body)
                } else {
                    let err_body = serde_json::to_vec(&json!({
                        "schema_version": "aifm.worker-mission-error.v1",
                        "code": "TOKEN_EXPIRED",
                        "retryable": false
                    }))
                    .unwrap();
                    HttpReplyAction::Respond(401, "Unauthorized", None, err_body)
                }
            }
        };
        match action {
            HttpReplyAction::DropConnection => return Ok(()),
            HttpReplyAction::Respond(code, reason, hdr, resp_body) => {
                send_http_response(stream, code, reason, hdr, &resp_body).await?;
            }
        }
    }
    Ok(())
}

enum HttpReplyAction {
    DropConnection,
    Respond(u16, &'static str, Option<&'static str>, Vec<u8>),
}

fn dispatch_aifm_v2_route(st: &mut MockAifmV2State, path: &str, body: &[u8]) -> HttpReplyAction {
    let req_val: Value = from_json_str_strict(std::str::from_utf8(body).unwrap()).unwrap();
    match path {
        "/internal/v1/worker-missions/fetch" => {
            let mid = req_val["mission_id"].as_str().unwrap().to_owned();
            let aid = req_val["attempt_id"].as_str().unwrap().to_owned();
            let spec = st.missions.get(&(mid, aid)).unwrap();
            let wf_bytes = FIXTURE_WORKFLOW.as_bytes();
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
            HttpReplyAction::Respond(200, "OK", Some("X-AIFM-Manifest-SHA256"), raw)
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
            HttpReplyAction::Respond(200, "OK", Some("X-AIFM-Receipt-SHA256"), raw)
        }
        "/internal/v1/worker-missions/acknowledgement" => {
            let mid = req_val["mission_id"].as_str().unwrap().to_owned();
            let aid = req_val["attempt_id"].as_str().unwrap().to_owned();
            if let Some(rcpt) = st.acks.get(&(mid, aid)) {
                HttpReplyAction::Respond(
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
                HttpReplyAction::Respond(409, "Conflict", None, err)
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
            HttpReplyAction::Respond(200, "OK", Some("X-AIFM-Receipt-SHA256"), raw)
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
            let wf_digest = prefixed_sha256(FIXTURE_WORKFLOW.as_bytes());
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
            HttpReplyAction::Respond(200, "OK", Some("X-AIFM-Receipt-SHA256"), raw)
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
            let wf_digest = prefixed_sha256(FIXTURE_WORKFLOW.as_bytes());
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
            HttpReplyAction::Respond(200, "OK", Some("X-AIFM-Receipt-SHA256"), raw)
        }
        "/internal/v1/worker-missions/llm-relay" => {
            st.llm_relay_calls += 1;
            let raw = serde_json::to_vec(&json!({
                "schema_version": "aifm.worker-llm-relay-response.v2",
                "mission_id": req_val["mission_id"],
                "attempt_id": req_val["attempt_id"],
                "step_id": req_val["step_id"],
                "idempotency_key": req_val["idempotency_key"],
                "assistant_output": "Relayed response from C14",
                "finish_reason": "stop",
                "usage": {
                    "receipt_id": "c11-rcpt-001",
                    "model_id": req_val["model_hint"],
                    "input_tokens": 24,
                    "output_tokens": 12,
                    "duration_ms": 15,
                    "cost_microusd": 42
                }
            }))
            .unwrap();
            HttpReplyAction::Respond(200, "OK", Some("X-AIFM-Receipt-SHA256"), raw)
        }
        "/internal/v1/worker-missions/artifacts" => {
            let key = req_val["idempotency_key"].as_str().unwrap().to_owned();
            let raw_b64 = req_val["content_base64"].as_str().unwrap();
            let decoded = BASE64_STANDARD.decode(raw_b64.as_bytes()).unwrap();
            assert_eq!(
                prefixed_sha256(&decoded),
                req_val["sha256"].as_str().unwrap()
            );
            let rcpt = json!({
                "schema_version": "aifm.worker-artifact-receipt.v2",
                "status": "WORKER_ARTIFACT_RECORDED",
                "mission_id": req_val["mission_id"],
                "attempt_id": req_val["attempt_id"],
                "artifact_id": req_val["artifact_id"],
                "idempotency_key": key,
                "content_type": req_val["content_type"],
                "sha256": req_val["sha256"],
                "byte_len": req_val["byte_len"],
                "quarantine_ref": format!("c07-qref-{}", req_val["artifact_id"].as_str().unwrap()),
                "recorded_at": now_unix_secs(),
                "metadata": req_val["metadata"],
            });
            st.artifacts.insert(key, rcpt.clone());
            if st.drop_next_artifact_response {
                st.drop_next_artifact_response = false;
                return HttpReplyAction::DropConnection;
            }
            HttpReplyAction::Respond(
                200,
                "OK",
                Some("X-AIFM-Receipt-SHA256"),
                serde_json::to_vec(&rcpt).unwrap(),
            )
        }
        "/internal/v1/worker-missions/artifacts/read" => {
            let key = req_val["idempotency_key"].as_str().unwrap();
            if let Some(rcpt) = st.artifacts.get(key) {
                HttpReplyAction::Respond(
                    200,
                    "OK",
                    Some("X-AIFM-Receipt-SHA256"),
                    serde_json::to_vec(rcpt).unwrap(),
                )
            } else {
                let err = serde_json::to_vec(&json!({
                    "schema_version": "aifm.worker-mission-error.v1",
                    "code": "ARTIFACT_NOT_RECORDED",
                    "retryable": false
                }))
                .unwrap();
                HttpReplyAction::Respond(409, "Conflict", None, err)
            }
        }
        "/internal/v1/worker-missions/events" => {
            st.events.push(req_val.clone());
            let raw = serde_json::to_vec(&json!({
                "schema_version": "aifm.worker-event-receipt.v2",
                "status": "WORKER_EVENT_RECORDED",
                "mission_id": req_val["mission_id"],
                "attempt_id": req_val["attempt_id"],
                "event_seq": req_val["event_seq"],
                "recorded_at": now_unix_secs(),
            }))
            .unwrap();
            HttpReplyAction::Respond(200, "OK", Some("X-AIFM-Receipt-SHA256"), raw)
        }
        "/internal/v1/worker-missions/checkpoint" => {
            let mid = req_val["mission_id"].as_str().unwrap().to_owned();
            st.checkpoints.insert(mid, req_val.clone());
            let raw = serde_json::to_vec(&json!({
                "schema_version": "aifm.worker-checkpoint-receipt.v2",
                "status": "WORKER_CHECKPOINT_RECORDED",
                "mission_id": req_val["mission_id"],
                "attempt_id": req_val["attempt_id"],
                "state": req_val["state"],
                "approval_request_id": req_val["approval_request_id"],
                "action_id": req_val["action_id"],
                "action_intent_digest": req_val["action_intent_digest"],
                "step_id": req_val["step_id"],
                "checkpoint_sha256": req_val["checkpoint_sha256"],
                "recorded_at": now_unix_secs(),
            }))
            .unwrap();
            HttpReplyAction::Respond(200, "OK", Some("X-AIFM-Receipt-SHA256"), raw)
        }
        "/internal/v1/worker-missions/resume-context" => {
            let key = format!(
                "{}:{}",
                req_val["mission_id"].as_str().unwrap(),
                req_val["attempt_id"].as_str().unwrap()
            );
            let ctx = st.resume_contexts.get(&key).unwrap().clone();
            HttpReplyAction::Respond(
                200,
                "OK",
                Some("X-AIFM-Receipt-SHA256"),
                serde_json::to_vec(&ctx).unwrap(),
            )
        }
        "/internal/v1/tool-proxy/execute" => {
            st.tool_proxy_calls += 1;
            if st.drop_next_tool_proxy_response {
                st.drop_next_tool_proxy_response = false;
                return HttpReplyAction::DropConnection;
            }
            let raw = serde_json::to_vec(&json!({
                "schema_version": "aifm.tool-proxy-execute-response.v1",
                "status": "EXECUTED",
                "mission_id": req_val["mission_id"],
                "action_id": req_val["action_id"],
                "action_intent_digest": req_val["action_intent_digest"],
                "approval_id": req_val["approval_id"],
                "dispatch_id": req_val["dispatch_id"],
                "execution_ref": "c15-exec-001",
                "output_digest": format!("sha256:{}", "9".repeat(64)),
                "executed_at_ms": 1_767_225_601_000_i64,
            }))
            .unwrap();
            HttpReplyAction::Respond(200, "OK", Some("X-AIFM-Receipt-SHA256"), raw)
        }
        "/v1/account/personal-workers/pairings/claim" => {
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
            HttpReplyAction::Respond(200, "OK", Some("X-AIFM-Receipt-SHA256"), raw)
        }
        other => panic!("unexpected AIFM path: {other}"),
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
        allow_external,
        model_policy,
        egress_profile: Some(String::from("c12_only")),
        tool_proxy_url,
        account_ref: None,
        tenant_id: None,
        generation: None,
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
                ctx.publish_milestone(
                    "execution",
                    "step_work",
                    50,
                    WorkerEventStatus::Running,
                    WorkerEventCounters {
                        steps_completed: 1,
                        steps_total: 2,
                        llm_calls: 0,
                        artifacts_deposited: 0,
                        tool_calls: 1,
                    },
                    Some(format!("Executed {kind} milestone")),
                )
                .await?;
                Ok(WorkerStepDecision::Complete(WorkerStepOutput {
                    artifacts: vec![ArtifactInputSpec {
                        step_id: String::from("emit_result"),
                        content_type: String::from("application/json"),
                        payload: json!({ "kind": kind.as_str(), "ok": true })
                            .to_string()
                            .into_bytes(),
                        source_refs: vec![String::from("ref:unit-test")],
                    }],
                    summary_message: Some(format!("{kind} completed cleanly")),
                    llm_calls: 0,
                    tool_calls: 1,
                    steps_completed: 2,
                    steps_total: 2,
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
            assert_eq!(report.artifacts[0].status, "WORKER_ARTIFACT_RECORDED");
        }
    }

    assert_eq!(ipc.state.lock().unwrap().run_starts, 6);
    assert!(server.state.lock().unwrap().events.len() >= 12);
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
                    "bounded-fast",
                    vec![LlmRelayMessage {
                        role: LlmMessageRole::User,
                        content: String::from("Synthétise la recherche sans secret."),
                    }],
                    512,
                )
                .await?;
            assert_eq!(llm_resp.assistant_output, "Relayed response from C14");
            assert_eq!(llm_resp.usage.output_tokens, 12);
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
        String::from("idem-x"),
        String::from("cloud-model"),
        vec![LlmRelayMessage {
            role: LlmMessageRole::User,
            content: String::from("Hello"),
        }],
        128,
        true,
    )
    .unwrap();
    let direct_err = client.relay_llm(&direct_req).await.unwrap_err();
    assert!(matches!(
        direct_err,
        BootstrapError::ConfigValidation { .. }
    ));
    assert_eq!(server.state.lock().unwrap().llm_relay_calls, 1);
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
    // Provoquer une perte de réponse TCP juste après l'enregistrement de /artifacts côté AIFM !
    server.state.lock().unwrap().drop_next_artifact_response = true;

    let large_payload = vec![b'X'; 96 * 1024]; // 96 KiB (> plafond historique 32 KiB)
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
                    content_type: String::from("text/x-diff"),
                    payload: large_payload,
                    source_refs: vec![String::from("commit:abcdef12")],
                }],
                summary_message: Some(String::from("Large diagnostic artifact uploaded")),
                llm_calls: 0,
                tool_calls: 1,
                steps_completed: 1,
                steps_total: 1,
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
    assert_eq!(rcpt.byte_len, 96 * 1024);
    assert_eq!(rcpt.sha256, expected_sha);

    let seen = &server.state.lock().unwrap().requests_seen;
    assert!(seen.contains(&String::from("/internal/v1/worker-missions/artifacts")));
    assert!(seen.contains(&String::from("/internal/v1/worker-missions/artifacts/read")));
}

#[tokio::test]
async fn t_v2_events_reject_secrets_and_oversize_before_http() {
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
        allow_external: false,
        model_policy: Some(WorkerModelPolicy::LocalOnly),
        egress_profile: None,
        tool_proxy_url: None,
        account_ref: None,
        tenant_id: None,
        generation: None,
    };
    let (validated, material) = cfg.validate_and_load().unwrap();
    let client = unleash_aifm_bootstrap::AifmHttpClient::new(&validated.trust, &material).unwrap();

    for secret in [
        "Bearer live-secret-123",
        "api_key: supersecret",
        "https://alice:hunter2@evil.invalid/path",
        "sk-secretkey999",
    ] {
        let err = WorkerEventRequest::new(
            Uuid::from_u128(0x5555),
            Uuid::from_u128(0x6666),
            MissionKind::WorkflowRun,
            1,
            String::from("exec"),
            String::from("step_1"),
            20,
            WorkerEventStatus::Running,
            WorkerEventCounters::default(),
            Some(String::from(secret)),
        )
        .unwrap_err();
        assert!(matches!(err, BootstrapError::IntegrityViolation { .. }));
    }

    // Dépassement <= 8 KiB via champ message désérialisé directement : refusé avant HTTP.
    let tampered = WorkerEventRequest {
        schema_version: String::from("aifm.worker-event-request.v2"),
        mission_id: Uuid::from_u128(0x5555).hyphenated().to_string(),
        attempt_id: Uuid::from_u128(0x6666).hyphenated().to_string(),
        mission_kind: MissionKind::WorkflowRun,
        event_seq: 1,
        phase: String::from("exec"),
        step_id: String::from("step_1"),
        progress_pct: 50,
        status: WorkerEventStatus::Running,
        counters: WorkerEventCounters::default(),
        message: Some("x".repeat(9_000)),
    };
    assert!(client.publish_event(&tampered).await.is_err());
    assert!(server.state.lock().unwrap().requests_seen.is_empty());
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
    let action_intent_digest = format!("sha256:{}", "7".repeat(64));
    let approval_req_id = String::from("eval-phase1-12345");
    let tool_proxy_url = format!("{}/internal/v1/tool-proxy/execute", server.origin);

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

    let act_digest_clone = action_intent_digest.clone();
    let req_id_clone = approval_req_id.clone();
    let suspend_out = run_worker_v2_with_options(
        &pod1_cfg,
        WorkerV2RunOptions::default(),
        |_ctx| async move {
            Ok(WorkerStepDecision::RequireApproval(PendingApprovalSpec {
                approval_request_id: req_id_clone,
                action_id,
                action_intent_digest: act_digest_clone,
                step_id: String::from("send_email_step"),
                action_verb: String::from("connector.send_email"),
                target_scope: String::from("mail:dest@example.invalid"),
                action_payload: json!({ "recipient": "dest@example.invalid", "subject": "Hello" }),
                local_state_cursor: Some(json!({ "cursor": 42 })),
            }))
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
    assert_eq!(server.state.lock().unwrap().tool_proxy_calls, 0);

    let saved_ckpt = server
        .state
        .lock()
        .unwrap()
        .checkpoints
        .get(&mission_id.hyphenated().to_string())
        .unwrap()
        .clone();
    let ckpt_blob = saved_ckpt["checkpoint_blob"].as_str().unwrap().to_owned();
    let ckpt_sha = saved_ckpt["checkpoint_sha256"].as_str().unwrap().to_owned();
    assert_eq!(ckpt_sha, suspend.checkpoint_sha256);

    // 1. Pod 2 approuvé -> 1 seul dispatch Tool Proxy C15.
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
        json!({
            "schema_version": "aifm.worker-resume-context.v2",
            "mission_id": mission_id.hyphenated().to_string(),
            "attempt_id": pod2_attempt.hyphenated().to_string(),
            "approval_id": "appr-c15-001",
            "previous_evaluation_id": approval_req_id,
            "decision": "approved",
            "actor_id": "human:louis",
            "decided_at_ms": 1_767_225_600_500_i64,
            "approval_digest": format!("sha256:{}", "8".repeat(64)),
            "tool_proxy_url": tool_proxy_url,
            "action_id": action_id.hyphenated().to_string(),
            "action_intent_digest": action_intent_digest,
            "checkpoint_blob": ckpt_blob,
            "checkpoint_sha256": ckpt_sha,
        }),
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
            checkpoint_journal_path: Some(suspend.checkpoint_journal_path.clone()),
            ..WorkerResumeOptions::default()
        },
        now_unix_secs,
    )
    .await
    .unwrap();
    assert_eq!(res_ok.status, "executed");
    assert_eq!(res_ok.external_effects_executed, 1);
    assert_eq!(res_ok.execution_ref.as_deref(), Some("c15-exec-001"));
    assert_eq!(server.state.lock().unwrap().tool_proxy_calls, 1);

    // Seconde tentative sur même Pod 2 -> refusée at-most-once !
    let second_resume =
        run_worker_resume_with_options(&pod2_cfg, WorkerResumeOptions::default(), now_unix_secs)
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
        json!({
            "schema_version": "aifm.worker-resume-context.v2",
            "mission_id": mission_id.hyphenated().to_string(),
            "attempt_id": drop_attempt.hyphenated().to_string(),
            "approval_id": "appr-c15-drop",
            "previous_evaluation_id": approval_req_id,
            "decision": "approved",
            "actor_id": "human:louis",
            "decided_at_ms": 1_767_225_600_600_i64,
            "approval_digest": format!("sha256:{}", "8".repeat(64)),
            "tool_proxy_url": tool_proxy_url,
            "action_id": action_id.hyphenated().to_string(),
            "action_intent_digest": action_intent_digest,
            "checkpoint_blob": ckpt_blob,
            "checkpoint_sha256": ckpt_sha,
        }),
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
    let drop_err =
        run_worker_resume_with_options(&drop_cfg, WorkerResumeOptions::default(), now_unix_secs)
            .await
            .unwrap_err();
    assert!(matches!(
        drop_err,
        BootstrapError::UncertainStartState { ref stage, .. } if stage == "unknown"
    ));
    assert_eq!(server.state.lock().unwrap().tool_proxy_calls, 2);

    // 3. Décisions denied & revoked -> 0 appel Tool Proxy.
    for (idx, dec) in [(0_usize, "denied"), (1_usize, "revoked")] {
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
            json!({
                "schema_version": "aifm.worker-resume-context.v2",
                "mission_id": mission_id.hyphenated().to_string(),
                "attempt_id": a_dec.hyphenated().to_string(),
                "approval_id": format!("appr-{dec}"),
                "previous_evaluation_id": approval_req_id,
                "decision": dec,
                "actor_id": "human:louis",
                "decided_at_ms": 1_767_225_600_700_i64,
                "approval_digest": format!("sha256:{}", "8".repeat(64)),
                "tool_proxy_url": tool_proxy_url,
                "action_id": action_id.hyphenated().to_string(),
                "action_intent_digest": action_intent_digest,
                "checkpoint_blob": ckpt_blob,
                "checkpoint_sha256": ckpt_sha,
            }),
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
        let res_dec =
            run_worker_resume_with_options(&dec_cfg, WorkerResumeOptions::default(), now_unix_secs)
                .await
                .unwrap();
        assert_eq!(res_dec.status, dec);
        assert_eq!(res_dec.external_effects_executed, 0);
        assert!(res_dec.execution_ref.is_none());
    }
    assert_eq!(server.state.lock().unwrap().tool_proxy_calls, 2);

    // 4. Falsification SHA-256 ou previous_evaluation_id -> IntegrityViolation & 0 Tool Proxy.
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
        json!({
            "schema_version": "aifm.worker-resume-context.v2",
            "mission_id": mission_id.hyphenated().to_string(),
            "attempt_id": tamper_attempt.hyphenated().to_string(),
            "approval_id": "appr-tampered",
            "previous_evaluation_id": "eval-wrong-substitution",
            "decision": "approved",
            "actor_id": "human:louis",
            "decided_at_ms": 1_767_225_600_800_i64,
            "approval_digest": format!("sha256:{}", "8".repeat(64)),
            "tool_proxy_url": tool_proxy_url,
            "action_id": action_id.hyphenated().to_string(),
            "action_intent_digest": action_intent_digest,
            "checkpoint_blob": ckpt_blob,
            "checkpoint_sha256": ckpt_sha,
        }),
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
    let tamper_err =
        run_worker_resume_with_options(&tamper_cfg, WorkerResumeOptions::default(), now_unix_secs)
            .await
            .unwrap_err();
    assert!(matches!(
        tamper_err,
        BootstrapError::IntegrityViolation { .. }
    ));
    assert_eq!(server.state.lock().unwrap().tool_proxy_calls, 2);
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

    for private_file in [
        pair_dir.join("server-ca.pem"),
        pair_dir.join("client-cert.pem"),
        pair_dir.join("client-key.pem"),
        pair_dir.join("paired-identity.json"),
        pair_dir.join("local-pro-config.json"),
    ] {
        let mode = std::fs::symlink_metadata(&private_file).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o600, "{} doit être en 0600", private_file.display());
    }
    for private_dir in [&pair_dir, &outcome.rendezvous_dir, &outcome.data_root] {
        let mode = std::fs::symlink_metadata(private_dir).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o700, "{} doit être en 0700", private_dir.display());
    }

    let loaded_local_pro = PairedLocalProConfig::load_from_path(&outcome.config_path).unwrap();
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
