// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration audit w1a (`FUN-001`, `FUN-007`, `SEC-005`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    reason = "Témoins d'intégration audit w1a"
)]

#[allow(
    dead_code,
    reason = "Fixture de run partagée avec les tests Store et Daemon"
)]
#[path = "../../unleash-store/tests/support/workflow_run.rs"]
mod workflow_run;

use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use unleash_client::{
    ClientConfig, ClientError, CommandCorrelationQueue, EventStreamReader, UnleashClient,
};
use unleash_domain::{
    ActorId, AgentId, AgentLevel, AuthorityGeneration, BackupId, CommandId, DaemonEpoch,
    DaemonMode, Fence, InvocationId, InvocationState, LeaseId, MissionId, PoolId, RequestId,
    ReservationId, Revision, Sha256Digest, WaitReason,
};
use unleash_platform::{
    PlatformError, current_boot_identity, effective_uid, inspect_process_identity,
};
use unleash_protocol::dto::{GetOverviewResponse, ListInvocationsResponse};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceiptInspection, ProtocolVersion, QueryEnvelope,
    ReasonCode, ReceiptState, SubscribeEventsFrame, SubscribeEventsRequest,
};
use unleash_store::{
    CapsuleCoverage, ExecutionCheckpointObservation, ExecutionPoolParams, StoreConfig,
    UnleashStore, WriteCriticality,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

#[derive(Debug, Deserialize)]
struct InvAttemptView {
    state: String,
    daemon_epoch: u64,
    fence: u64,
}

#[derive(Debug, Deserialize)]
struct InvView {
    state: String,
    revision: u64,
    attempts: Vec<InvAttemptView>,
}

const WORKER_1: AgentId = AgentId::from_u128(0xA101_0001);
const WORKER_2: AgentId = AgentId::from_u128(0xA101_0002);
const MISSION_1: MissionId = MissionId::from_u128(0x5981);
const PROFILE_ID: Uuid = Uuid::from_u128(0x5982);
const OP_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Clone, Copy)]
enum ScriptWorkerMode {
    EofExit0,
    EofExit1,
    EofLinger,
    WaitDrainExit0,
    UnneutralizableUntilGate,
}

impl ScriptWorkerMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::EofExit0 => "eof_exit_0",
            Self::EofExit1 => "eof_exit_1",
            Self::EofLinger => "eof_linger",
            Self::WaitDrainExit0 => "wait_drain_exit_0",
            Self::UnneutralizableUntilGate => "unneutralizable",
        }
    }
}

struct PidCleanupGuard {
    marker_file: PathBuf,
    gate_file: Option<PathBuf>,
}

impl Drop for PidCleanupGuard {
    fn drop(&mut self) {
        if let Some(ref gate) = self.gate_file {
            let _ = std::fs::write(gate, b"stop");
        }
        if let Ok(raw) = std::fs::read_to_string(&self.marker_file)
            && let Ok(pid) = raw.trim().parse::<u32>()
        {
            // Attendre brièvement la sortie sur gate, sinon SIGKILL de sécurité (zéro orphelin).
            for _ in 0..20 {
                if matches!(
                    inspect_process_identity(pid),
                    Err(PlatformError::ProcessNotFound { .. })
                ) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            if let Ok(id) = inspect_process_identity(pid) {
                let _ = unleash_platform::verify_process_identity(&id);
                let _ = std::process::Command::new("/bin/kill")
                    .args(["-KILL", &pid.to_string()])
                    .status();
            }
        }
    }
}

fn find_python3() -> PathBuf {
    for candidate in [
        "/usr/bin/python3",
        "/usr/local/bin/python3",
        "/bin/python3",
        "python3",
    ] {
        let p = Path::new(candidate);
        if p.is_absolute() {
            if p.is_file() {
                return p.to_path_buf();
            }
        } else if let Some(found) = std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join(p))
                .find(|full| full.is_file())
        }) {
            return found;
        }
    }
    panic!("python3 binary required on POSIX host/container for deterministic test workers");
}

fn write_test_worker_script(
    path: &Path,
    mode: ScriptWorkerMode,
    started_marker: &Path,
    done_marker: Option<&Path>,
    gate_file: Option<&Path>,
) {
    let py = find_python3();
    let script = format!(
        r#"#!{py}
import hashlib, json, os, signal, struct, sys, time

MODE = {mode:?}
STARTED_MARKER = {started:?}
DONE_MARKER = {done:?}
GATE_FILE = {gate:?}

if MODE == "unneutralizable":
    signal.signal(signal.SIGTERM, signal.SIG_IGN)

def read_frame():
    hdr = sys.stdin.buffer.read(4)
    if not hdr:
        return None
    if len(hdr) < 4:
        raise EOFError("short header")
    (length,) = struct.unpack(">I", hdr)
    payload = sys.stdin.buffer.read(length)
    if len(payload) < length:
        raise EOFError("short payload")
    return json.loads(payload.decode("utf-8"))

def write_frame(obj):
    data = json.dumps(obj, separators=(",", ":")).encode("utf-8")
    sys.stdout.buffer.write(struct.pack(">I", len(data)) + data)
    sys.stdout.buffer.flush()

def canonical_digest(obj):
    raw = json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    return "sha256:" + hashlib.sha256(raw).hexdigest()

bootstrap = read_frame()
if bootstrap is None:
    sys.exit(0)
wv = bootstrap["wire_version"]
binding = bootstrap["binding"]
pid = os.getpid()

write_frame({{"wire_version": wv, "kind": "ready", "pid": pid, "binding": binding}})
permit = read_frame()
if permit is None:
    sys.exit(0)

ack = {{"wire_version": wv, "kind": "activated", "pid": pid, "binding": binding}}
if "workflow_task" in permit:
    ack["workflow_task_digest"] = canonical_digest(permit["workflow_task"])
if "entry_skill" in permit:
    ack["entry_skill_pin_digest"] = canonical_digest(permit["entry_skill"]["pin"])
write_frame(ack)

if STARTED_MARKER:
    tmp = STARTED_MARKER + ".tmp"
    with open(tmp, "w") as f:
        f.write(str(pid))
    os.replace(tmp, STARTED_MARKER)

if MODE == "eof_exit_0":
    sys.stdout.buffer.close()
    sys.exit(0)
elif MODE == "eof_exit_1":
    sys.stdout.buffer.close()
    sys.exit(1)
elif MODE == "eof_linger":
    sys.stdout.buffer.flush()
    os.close(1)
    deadline = time.monotonic() + 30.0
    while time.monotonic() < deadline:
        if GATE_FILE and os.path.exists(GATE_FILE):
            sys.exit(0)
        time.sleep(0.05)
    sys.exit(0)
elif MODE == "wait_drain_exit_0":
    while True:
        chunk = sys.stdin.buffer.read(1)
        if not chunk:
            break
    if DONE_MARKER:
        with open(DONE_MARKER + ".tmp", "w") as f:
            f.write("drained")
        os.replace(DONE_MARKER + ".tmp", DONE_MARKER)
    sys.exit(0)
elif MODE == "unneutralizable":
    deadline = time.monotonic() + 20.0
    while time.monotonic() < deadline:
        if GATE_FILE and os.path.exists(GATE_FILE):
            sys.exit(0)
        time.sleep(0.05)
    sys.exit(0)
"#,
        py = py.display(),
        mode = mode.as_str(),
        started = started_marker.to_string_lossy().as_ref(),
        done = done_marker.map_or("", |p| p.to_str().unwrap_or("")),
        gate = gate_file.map_or("", |p| p.to_str().unwrap_or("")),
    );
    std::fs::write(path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn store_config(data: &Path) -> StoreConfig {
    let mut config = StoreConfig::new(data);
    config.owner_uid = effective_uid();
    current_boot_identity()
        .unwrap()
        .as_str()
        .clone_into(&mut config.boot_identity);
    config
}

struct SeededWorkflow {
    create_run_cmd: CommandEnvelope,
    project_id: unleash_domain::ProjectId,
    definition_digest: String,
    pool_id: PoolId,
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.unwrap()
}

fn seed_workflow_store(data: &Path, single_seat_pool: bool) -> SeededWorkflow {
    let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
    let (fixture, mut create, _caller) = workflow_run::prepare_with_role(
        store_config(data),
        actor,
        AgentLevel::N,
        |_, _, _| {},
        |role| {
            let required = role.pointer_mut("/scope_policy/worktree_required").unwrap();
            *required = json!(false);
        },
    );
    let project_id = create.project_id.unwrap();
    let ids = std::sync::Arc::clone(&fixture.store.config().id_generator);
    fixture
        .store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            unleash_store::ensure_global_execution_pool_tx(tx, ids.as_ref())
        })
        .unwrap();
    let pool_id = fixture.store.global_execution_pool_id().unwrap();
    if single_seat_pool {
        fixture
            .store
            .configure_execution_pool(ExecutionPoolParams {
                pool_id,
                requested_limit: 1,
                ..ExecutionPoolParams::default()
            })
            .unwrap();
    }
    let def_str: String = fixture
        .store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT content_hash FROM workflow_versions WHERE workflow_version_id=?1",
                [workflow_run::PUBLISHED],
                |r| r.get(0),
            )?)
        })
        .unwrap();

    create.payload = serde_json::from_value(json!({
        "mission_id": MISSION_1,
        "source": {
            "kind": "workflow_version",
            "id": "workflow.merge-only",
            "version": 1,
            "digest": def_str,
        },
        "purpose": "operational",
        "selection_reason": "audit w1a fixture",
    }))
    .unwrap();

    fixture.store.shutdown().unwrap();

    SeededWorkflow {
        create_run_cmd: create,
        project_id,
        definition_digest: def_str,
        pool_id,
    }
}

async fn start_in_process_daemon(data: PathBuf, rdv: PathBuf) -> unleash_daemon::DaemonHandle {
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&rdv).unwrap();
    std::fs::set_permissions(&rdv, std::fs::Permissions::from_mode(0o700)).unwrap();
    let cfg = unleash_daemon::DaemonConfig {
        data_root: Some(data),
        rendezvous_dir: Some(rdv),
        ..unleash_daemon::DaemonConfig::default()
    };
    let unleash_daemon::DaemonStartOutcome::Started(handle) =
        unleash_daemon::UnleashDaemon::start(cfg).await.unwrap()
    else {
        panic!("expected new in-process daemon");
    };
    handle.wait_ready().await.unwrap();
    handle
}

fn cmd_env(
    auth: AuthorityGeneration,
    seq: &mut u128,
    project_id: Option<unleash_domain::ProjectId>,
    aggregate_id: Uuid,
    expected_revision: Revision,
    verb: &str,
    payload: Value,
) -> CommandEnvelope {
    *seq += 1;
    let id = *seq;
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: auth,
        actor_ref: None,
        project_id,
        aggregate_id,
        expected_revision,
        command_type: verb.to_owned(),
        payload: match payload {
            Value::Object(m) => m,
            _ => Map::new(),
        },
    }
}

fn qry_env(
    seq: &mut u128,
    project_id: Option<unleash_domain::ProjectId>,
    query_type: &str,
    payload: Value,
) -> QueryEnvelope {
    *seq += 1;
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(*seq),
        query_type: query_type.to_owned(),
        project_id,
        payload: match payload {
            Value::Object(m) => m,
            _ => Map::new(),
        },
    }
}

async fn read_task_for_run(data: &Path, run_id: unleash_domain::RunId) -> Uuid {
    let db_path = data.join("unleash-authority.db");
    blocking(move || {
        let ro = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let task_str: String = ro
            .query_row(
                "SELECT task_id FROM tasks WHERE run_id = ?1 LIMIT 1",
                [run_id.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        task_str.parse().unwrap()
    })
    .await
}

async fn setup_zero_call_agent_and_task(
    client: &mut UnleashClient,
    data: &Path,
    seed: &SeededWorkflow,
    auth: AuthorityGeneration,
    seq: &mut u128,
) -> Uuid {
    let project_id = seed.project_id;
    let mandate = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(project_id),
            MISSION_1.as_uuid(),
            Revision::INITIAL,
            "AssignMission",
            json!({
                "completion_policy": "mechanical",
                "scopes": {"implementation": {"kind": "project", "revision": 1}}
            }),
        ))
        .await
        .unwrap();
    let scope_ref = mandate
        .result_ref
        .unwrap()
        .strip_prefix("mission-scope:")
        .unwrap()
        .to_owned();

    let mut create_run = seed.create_run_cmd.clone();
    *seq += 1;
    create_run.request_id = RequestId::from_u128(*seq);
    create_run.command_id = CommandId::from_u128(*seq);
    create_run.authority_generation = auth;
    create_run
        .payload
        .insert("scope_ref".to_owned(), json!(scope_ref));
    let run_rcpt = client.send_command(&create_run).await.unwrap();
    assert_eq!(run_rcpt.state, ReceiptState::Completed);

    client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(project_id),
            workflow_run::RUN.as_uuid(),
            Revision::new(1),
            "StartRun",
            json!({}),
        ))
        .await
        .unwrap();

    client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(project_id),
            PROFILE_ID,
            Revision::INITIAL,
            "SetProviderProfile",
            json!({
                "provider_kind": "lmstudio",
                "dialect": {"kind": "openai_chat_completions", "version": 1},
                "endpoint": "http://127.0.0.1:9/v1",
                "model": "workflow-fixture-local-1",
                "locality": "local_only",
                "server_management": "user_managed",
                "auth": {"kind": "none"},
                "pricing": {"kind": "none_local"},
                "limits": {
                    "max_inflight": 1, "connect_timeout_ms": 2000, "queue_timeout_ms": 1000,
                    "load_timeout_ms": 180_000, "first_token_timeout_ms": 60_000,
                    "generation_timeout_ms": 300_000
                },
                "declared_capabilities": ["text"]
            }),
        ))
        .await
        .unwrap();

    let profile_query = client
        .query(&qry_env(
            seq,
            Some(project_id),
            "GetProviderProfile",
            json!({"profile_id": PROFILE_ID, "profile_version": 1}),
        ))
        .await
        .unwrap()
        .result;
    let profile_ref = json!({
        "profile_id": PROFILE_ID,
        "profile_version": 1,
        "digest": profile_query["configuration_digest"]
    });
    let scope = json!({"kind": "project", "owner_id": project_id});
    let patch = json!({
        "model_selection_binding": {
            "operation": "upsert",
            "configuration_scope": scope,
            "skill_ref": {"skill_id": "skill.fixture", "skill_version": 1, "skill_scope": scope},
            "preferred_profile_ref": profile_ref
        },
        "model_policy_version": {
            "operation": "publish",
            "policy_id": "policy.fixture",
            "allowed_profiles": [profile_ref],
            "allowed_capabilities": ["text"],
            "fallback_profiles": [],
            "limits": {
                "max_llm_calls": 0, "max_output_tokens": 0,
                "max_cost_microusd": 0, "max_duration_seconds": 60
            }
        }
    });
    let set_settings = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(project_id),
            project_id.as_uuid(),
            Revision::INITIAL,
            "SetSettings",
            json!({"scope_kind": "project", "scope_id": project_id, "patch": patch}),
        ))
        .await
        .unwrap();
    assert_eq!(set_settings.state, ReceiptState::Accepted);

    let task_id = read_task_for_run(data, workflow_run::RUN).await;

    client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(project_id),
            WORKER_1.as_uuid(),
            Revision::INITIAL,
            "CreateAgent",
            json!({
                "mission_id": MISSION_1,
                "mission_revision": mandate.new_revision,
                "task_id": task_id,
                "task_revision": 1
            }),
        ))
        .await
        .unwrap();

    task_id
}

async fn setup_extra_mission_agent_and_task(
    client: &mut UnleashClient,
    data: &Path,
    seed: &SeededWorkflow,
    auth: AuthorityGeneration,
    seq: &mut u128,
    ids: (MissionId, unleash_domain::RunId, AgentId),
) -> Uuid {
    let (mission_id, run_id, agent_id) = ids;
    let project_id = seed.project_id;
    let mandate = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(project_id),
            mission_id.as_uuid(),
            Revision::INITIAL,
            "AssignMission",
            json!({
                "completion_policy": "mechanical",
                "scopes": {"implementation": {"kind": "project", "revision": 1}}
            }),
        ))
        .await
        .unwrap();
    let scope_ref = mandate
        .result_ref
        .unwrap()
        .strip_prefix("mission-scope:")
        .unwrap()
        .to_owned();
    let created_run = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(project_id),
            run_id.as_uuid(),
            Revision::INITIAL,
            "CreateRun",
            json!({
                "mission_id": mission_id,
                "scope_ref": scope_ref,
                "source": {
                    "kind": "workflow_version",
                    "id": "workflow.merge-only",
                    "version": 1,
                    "digest": seed.definition_digest,
                },
                "purpose": "operational",
                "selection_reason": "audit w1a second mission fixture"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(created_run.state, ReceiptState::Completed);

    client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(project_id),
            run_id.as_uuid(),
            Revision::new(1),
            "StartRun",
            json!({}),
        ))
        .await
        .unwrap();

    let task_id = read_task_for_run(data, run_id).await;

    client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(project_id),
            agent_id.as_uuid(),
            Revision::INITIAL,
            "CreateAgent",
            json!({
                "mission_id": mission_id,
                "mission_revision": mandate.new_revision,
                "task_id": task_id,
                "task_revision": 1
            }),
        ))
        .await
        .unwrap();

    task_id
}

async fn assign_task_on(
    client: &mut UnleashClient,
    auth: AuthorityGeneration,
    seq: &mut u128,
    project_id: unleash_domain::ProjectId,
    agent_id: AgentId,
    task_id: Uuid,
) -> InvocationId {
    let receipt = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(project_id),
            task_id,
            Revision::new(1),
            "AssignTask",
            json!({"agent_id": agent_id}),
        ))
        .await
        .unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    receipt
        .result_ref
        .unwrap()
        .strip_prefix("invocation:")
        .unwrap()
        .parse()
        .unwrap()
}

async fn wait_for_marker(marker: &Path) -> u32 {
    tokio::time::timeout(OP_TIMEOUT, async {
        loop {
            if let Ok(raw) = std::fs::read_to_string(marker)
                && let Ok(pid) = raw.trim().parse::<u32>()
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("timeout waiting for worker started marker")
}

async fn request_and_validate_backup(
    client: &mut UnleashClient,
    auth: AuthorityGeneration,
    seq: &mut u128,
) -> (BackupId, Sha256Digest) {
    let bkp_id = BackupId::from_uuid(Uuid::from_u128(0xB4C0_0000 + *seq + 1));
    let bkp_rcpt = client
        .send_command(&cmd_env(
            auth,
            seq,
            None,
            bkp_id.as_uuid(),
            Revision::INITIAL,
            "RequestBackup",
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(bkp_rcpt.state, ReceiptState::Accepted);
    let manifest_digest_str = tokio::time::timeout(OP_TIMEOUT, async {
        loop {
            let res = client
                .query(&qry_env(
                    seq,
                    None,
                    "GetBackupManifest",
                    json!({"backup_id": bkp_id}),
                ))
                .await
                .unwrap();
            if res.result["state"] == "completed" {
                break res.result["manifest_digest"].as_str().unwrap().to_owned();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let manifest_digest: Sha256Digest = manifest_digest_str.parse().unwrap();
    let val = client
        .send_command(&cmd_env(
            auth,
            seq,
            None,
            bkp_id.as_uuid(),
            Revision::INITIAL,
            "ValidateBackup",
            json!({"backup_id": bkp_id, "expected_manifest_digest": manifest_digest}),
        ))
        .await
        .unwrap();
    assert_eq!(val.state, ReceiptState::Completed);
    (bkp_id, manifest_digest)
}

async fn wait_for_invocation_state(
    client: &mut UnleashClient,
    project_id: unleash_domain::ProjectId,
    inv_id: InvocationId,
    expected_state: &str,
    seq: &mut u128,
) -> InvView {
    let fut = async {
        loop {
            let res = client
                .query(&qry_env(
                    seq,
                    Some(project_id),
                    "GetInvocation",
                    json!({"invocation_id": inv_id}),
                ))
                .await
                .unwrap();
            let proj: InvView = serde_json::from_value(res.result).unwrap();
            if proj.state == expected_state {
                return proj;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(OP_TIMEOUT, fut)
        .await
        .unwrap_or_else(|_| {
            panic!("timeout waiting for invocation {inv_id} state={expected_state}")
        })
}

// ============================================================================
// FUN-001 (P1): RestoreBackup durable barrier & executor neutralization
// ============================================================================

#[tokio::test]
async fn fun001_nominal_restore_passes_and_is_readable_by_another_client() {
    let dir = local_test_dir("fun001-nominal").unwrap();
    let data = dir.path().join("data");
    let rdv = dir.path().join("rdv");
    let seed = blocking({
        let data = data.clone();
        move || seed_workflow_store(&data, false)
    })
    .await;
    let handle = start_in_process_daemon(data.clone(), rdv).await;
    let mut cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "fun001-nom",
    ))
    .await
    .unwrap();
    let auth = cli.hello().authority_generation;
    let mut seq = 0x1000_u128;

    let (bkp_id, manifest_digest) = request_and_validate_backup(&mut cli, auth, &mut seq).await;

    let restore_cmd = cmd_env(
        auth,
        &mut seq,
        None,
        bkp_id.as_uuid(),
        Revision::INITIAL,
        "RestoreBackup",
        json!({
            "backup_id": bkp_id,
            "expected_manifest_digest": manifest_digest,
            "confirm_exclusive_recovery": true,
            "reason": "nominal restore check"
        }),
    );
    let rcpt = cli.send_command(&restore_cmd).await.unwrap();
    assert_eq!(rcpt.state, ReceiptState::Accepted);

    let mut second_cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Tui,
        "fun001-nom-2",
    ))
    .await
    .unwrap();
    let status = second_cli
        .query(&qry_env(&mut seq, None, "GetDaemonStatus", json!({})))
        .await
        .unwrap();
    let _ = &seed;
    let mode: DaemonMode = serde_json::from_value(status.result["mode"].clone()).unwrap();
    assert_eq!(mode, DaemonMode::ReadOnlyRecovery);

    drop(second_cli);
    drop(cli);
    handle.shutdown_graceful("nominal done").await.unwrap();
}

#[tokio::test]
async fn fun001_restore_waits_for_active_worker_before_snapshotting_and_captures_committed_outcome()
{
    let dir = local_test_dir("fun001-worker-barrier").unwrap();
    let data = dir.path().join("data");
    let rdv = dir.path().join("rdv");
    let started_marker = dir.path().join("worker.started");
    let done_marker = dir.path().join("worker.drained");
    let worker_script = dir.path().join("drain_worker.py");
    write_test_worker_script(
        &worker_script,
        ScriptWorkerMode::WaitDrainExit0,
        &started_marker,
        Some(&done_marker),
        None,
    );
    let _pid_guard = PidCleanupGuard {
        marker_file: started_marker.clone(),
        gate_file: None,
    };

    let seed = blocking({
        let data = data.clone();
        move || seed_workflow_store(&data, true)
    })
    .await;
    let handle = start_in_process_daemon(data.clone(), rdv).await;
    let mut cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "fun001-barrier",
    ))
    .await
    .unwrap();
    let auth = cli.hello().authority_generation;
    let mut seq = 0x2000_u128;

    let task_id = setup_zero_call_agent_and_task(&mut cli, &data, &seed, auth, &mut seq).await;
    let (bkp_id, manifest_digest) = request_and_validate_backup(&mut cli, auth, &mut seq).await;

    assert!(handle.select_packaged_worker(worker_script));
    let inv_id = assign_task_on(&mut cli, auth, &mut seq, seed.project_id, WORKER_1, task_id).await;
    let worker_pid = wait_for_marker(&started_marker).await;
    let running =
        wait_for_invocation_state(&mut cli, seed.project_id, inv_id, "running", &mut seq).await;
    assert_eq!(running.state, "running");

    // While worker is actively running, invoke RestoreBackup!
    let restore_cmd = cmd_env(
        auth,
        &mut seq,
        None,
        bkp_id.as_uuid(),
        Revision::INITIAL,
        "RestoreBackup",
        json!({
            "backup_id": bkp_id,
            "expected_manifest_digest": manifest_digest,
            "confirm_exclusive_recovery": true,
            "reason": "barrier must wait for worker drain before snapshotting"
        }),
    );
    let restore_rcpt = cli.send_command(&restore_cmd).await.unwrap();
    assert_eq!(restore_rcpt.state, ReceiptState::Accepted);

    // Worker MUST have received drain signal, exited, and committed its outcome BEFORE RestoreBackup returned & BEFORE snapshot!
    assert!(
        done_marker.exists(),
        "FUN-001: RestoreBackup must broadcast drain signal and wait for active worker exit before returning"
    );
    assert!(
        matches!(
            inspect_process_identity(worker_pid),
            Err(PlatformError::ProcessNotFound { .. })
        ),
        "FUN-001: worker pid {worker_pid} must be reaped before RestoreBackup completes"
    );

    // Another client inspects the live daemon projection -> invocation MUST already be reconciling (not stuck running!) and slot held=1.
    let mut second_cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Gui,
        "fun001-reader",
    ))
    .await
    .unwrap();
    let inv_after = second_cli
        .query(&qry_env(
            &mut seq,
            Some(seed.project_id),
            "GetInvocation",
            json!({"invocation_id": inv_id}),
        ))
        .await
        .unwrap();
    let inv_proj: InvView = serde_json::from_value(inv_after.result).unwrap();
    assert_eq!(
        inv_proj.state, "reconciling",
        "FUN-001: drained worker must commit reconciling BEFORE snapshot"
    );
    assert_eq!(inv_proj.attempts.len(), 1, "zero retry allowed");

    let _ = seed.pool_id;
    let ov_after = second_cli
        .query(&qry_env(&mut seq, None, "GetOverview", json!({})))
        .await
        .unwrap();
    let ov: GetOverviewResponse = serde_json::from_value(ov_after.result).unwrap();
    assert_eq!(ov.mode, DaemonMode::ReadOnlyRecovery);
    assert_eq!(
        ov.active_slots, 1,
        "reconciling invocation must keep slot held"
    );

    // Verify target pre-restore & capsule captured the post-drain state (NOT a stale pre-drain 'running' state!).
    let target_root = data
        .join("restored")
        .join(restore_cmd.command_id.to_string());
    let pre_restore_db = std::fs::read_dir(&target_root)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|s| s.starts_with("pre-restore-") && s.ends_with(".sqlite"))
        })
        .expect("pre-restore sqlite artifact must exist");
    let ro = Connection::open_with_flags(pre_restore_db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let snap_inv_state: String = ro
        .query_row(
            "SELECT state FROM invocations WHERE invocation_id = ?1",
            [inv_id.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        snap_inv_state, "reconciling",
        "FUN-001: pre-restore snapshot must reflect post-drain worker commit, NEVER stale pre-drain running state!"
    );
    let rec_ev_cnt: i64 = ro
        .query_row(
            "SELECT COUNT(*) FROM events WHERE aggregate_id = ?1 AND event_type = 'InvocationReconciling'",
            [inv_id.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rec_ev_cnt, 1);
    drop(ro);

    // Check target restored store capsule & authority change.
    let (target_auth, restored_cov) = blocking(move || {
        let restored = UnleashStore::open(StoreConfig::new(&target_root)).unwrap();
        let a = restored.active_authority_generation().unwrap();
        let cov: String = restored
            .read_snapshot(|conn, _| {
                Ok(conn.query_row(
                    "SELECT coverage FROM restore_imports ORDER BY rowid DESC LIMIT 1",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        restored.shutdown().unwrap();
        (a, cov)
    })
    .await;
    assert_ne!(target_auth, auth);
    assert_eq!(restored_cov, CapsuleCoverage::Complete.as_str());

    drop(second_cli);
    drop(cli);
    handle
        .shutdown_graceful("fun001 barrier test done")
        .await
        .unwrap();
}

#[tokio::test]
async fn fun001_restore_blocks_on_unneutralized_worker_without_early_snapshot() {
    let dir = local_test_dir("fun001-blocked-worker").unwrap();
    let data = dir.path().join("data");
    let rdv = dir.path().join("rdv");
    let started_marker = dir.path().join("hung.started");
    let gate_file = dir.path().join("hung.release");
    let worker_script = dir.path().join("hung_worker.py");
    write_test_worker_script(
        &worker_script,
        ScriptWorkerMode::UnneutralizableUntilGate,
        &started_marker,
        None,
        Some(&gate_file),
    );
    let _pid_guard = PidCleanupGuard {
        marker_file: started_marker.clone(),
        gate_file: Some(gate_file.clone()),
    };

    let seed = blocking({
        let data = data.clone();
        move || seed_workflow_store(&data, true)
    })
    .await;
    let handle = start_in_process_daemon(data.clone(), rdv).await;
    let mut cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "fun001-blk",
    ))
    .await
    .unwrap();
    let auth = cli.hello().authority_generation;
    let mut seq = 0x3000_u128;

    let task_id = setup_zero_call_agent_and_task(&mut cli, &data, &seed, auth, &mut seq).await;
    let (bkp_id, manifest_digest) = request_and_validate_backup(&mut cli, auth, &mut seq).await;

    assert!(handle.select_packaged_worker(worker_script));
    let inv_id = assign_task_on(&mut cli, auth, &mut seq, seed.project_id, WORKER_1, task_id).await;
    let _worker_pid = wait_for_marker(&started_marker).await;
    let _ = wait_for_invocation_state(&mut cli, seed.project_id, inv_id, "running", &mut seq).await;

    let restore_cmd = cmd_env(
        auth,
        &mut seq,
        None,
        bkp_id.as_uuid(),
        Revision::INITIAL,
        "RestoreBackup",
        json!({
            "backup_id": bkp_id,
            "expected_manifest_digest": manifest_digest,
            "confirm_exclusive_recovery": true,
            "reason": "must fail closed when active worker fails to neutralize"
        }),
    );
    let err = cli.send_command(&restore_cmd).await.unwrap_err();
    match err {
        ClientError::Remote(ipc) => {
            assert_eq!(
                ipc.reason_code,
                Some(ReasonCode::RestorationBlocked),
                "expected RestorationBlocked on un-neutralized worker, got {ipc:?}"
            );
        }
        other => panic!("expected remote RestorationBlocked error, got {other:?}"),
    }

    // NEVER create target DB or early pre-source snapshot when blocked!
    let restored_target = data
        .join("restored")
        .join(restore_cmd.command_id.to_string());
    assert!(
        !restored_target.join("unleash-authority.db").exists(),
        "FUN-001: target DB must NOT be created when worker fails to neutralize"
    );
    let pre_delta_dir = data
        .join("restored")
        .join(format!(".pre-source-delta-{}", restore_cmd.command_id));
    assert!(
        !pre_delta_dir.exists(),
        "FUN-001: early source snapshot must NOT exist when blocked"
    );

    let rcpt_resp = cli
        .query(&qry_env(
            &mut seq,
            None,
            "GetCommandReceipt",
            json!({"command_id": restore_cmd.command_id}),
        ))
        .await
        .unwrap();
    let inspected: CommandReceiptInspection = serde_json::from_value(rcpt_resp.result).unwrap();
    assert_eq!(
        inspected.receipt.state,
        ReceiptState::Blocked,
        "FUN-001: GetCommandReceipt must report ReceiptState::Blocked on RestorationBlocked"
    );

    // Let hung test script exit cleanly before shutting down daemon and test dir.
    let _ = std::fs::write(&gate_file, b"release");
    drop(cli);
    let _ = handle
        .shutdown_graceful("unneutralized worker test done")
        .await;
}

#[tokio::test]
async fn fun001_restore_blocks_on_inflight_sqlite_action_dispatch_without_early_snapshot() {
    let dir = local_test_dir("fun001-blocked-dispatch").unwrap();
    let data = dir.path().join("data");
    let rdv = dir.path().join("rdv");
    let seed = blocking({
        let data = data.clone();
        move || seed_workflow_store(&data, false)
    })
    .await;
    let handle = start_in_process_daemon(data.clone(), rdv).await;
    let mut cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "fun001-disp",
    ))
    .await
    .unwrap();
    let auth = cli.hello().authority_generation;
    let mut seq = 0x4000_u128;

    let (bkp_id, manifest_digest) = request_and_validate_backup(&mut cli, auth, &mut seq).await;

    // Seed an active in-flight broker action + unended dispatch in the live SQLite ledger.
    let store_cfg = store_config(&data);
    let act_id = Uuid::from_u128(0xD15A_0001).to_string();
    let act_id_insert = act_id.clone();
    let before_total_dispatches: i64 = blocking(move || {
        let disp_id = Uuid::from_u128(0xD15A_0002).to_string();
        let conn = Connection::open(store_cfg.db_path).unwrap();
        let epoch: i64 = conn
            .query_row("SELECT daemon_epoch FROM daemon_state WHERE singleton = 1", [], |r| r.get(0))
            .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
             VALUES('p-audit', 'system', 'system:audit', 'active', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO actions(
                action_id, origin_kind, control_principal_id, project_id, action_type,
                payload_hash, policy_revision, authority_generation, daemon_epoch, fence,
                state, reconcile_strategy, revision, created_at_ms, updated_at_ms
             ) VALUES (?1, 'control_plane', 'p-audit', ?2, 'external.webhook',
                'sha256:0000000000000000000000000000000000000000000000000000000000000001',
                1, ?3, ?4, 1, 'dispatching', 'observe_then_decide', 1, 100, 100)",
            rusqlite::params![act_id_insert, seed.project_id.to_string(), auth.to_string(), epoch],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO action_dispatches(
                dispatch_id, action_id, ordinal, adapter_id, request_hash,
                started_at_ms, ended_at_ms, transport_state, receipt_hash
             ) VALUES (?1, ?2, 1, 'adapter-audit',
                'sha256:0000000000000000000000000000000000000000000000000000000000000002',
                100, NULL, 'dispatch_committed', NULL)",
            rusqlite::params![disp_id, act_id_insert],
        )
        .unwrap();
        conn.query_row("SELECT COUNT(*) FROM action_dispatches", [], |r| r.get(0))
            .unwrap()
    })
    .await;

    let restore_cmd = cmd_env(
        auth,
        &mut seq,
        None,
        bkp_id.as_uuid(),
        Revision::INITIAL,
        "RestoreBackup",
        json!({
            "backup_id": bkp_id,
            "expected_manifest_digest": manifest_digest,
            "confirm_exclusive_recovery": true,
            "reason": "must block when an external broker dispatch is actively in-flight"
        }),
    );
    let err = cli.send_command(&restore_cmd).await.unwrap_err();
    match err {
        ClientError::Remote(ipc) => {
            assert_eq!(
                ipc.reason_code,
                Some(ReasonCode::RestorationBlocked),
                "expected RestorationBlocked for active SQLite dispatch, got {ipc:?}"
            );
        }
        other => panic!("expected RestorationBlocked error, got {other:?}"),
    }

    assert!(
        !data
            .join("restored")
            .join(restore_cmd.command_id.to_string())
            .join("unleash-authority.db")
            .exists(),
        "FUN-001: no target DB allowed when blocked on in-flight dispatch"
    );
    assert!(
        !data
            .join("restored")
            .join(format!(".pre-source-delta-{}", restore_cmd.command_id))
            .exists(),
        "FUN-001: no early snapshot allowed when blocked on in-flight dispatch"
    );

    // Durable restore_requests='blocked', daemon in read_only_recovery, dispatch not retried.
    let ro = Connection::open_with_flags(
        data.join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let (rr_state, total_disp_cnt, act_disp_cnt, act_state, db_mode): (
        String,
        i64,
        i64,
        String,
        String,
    ) = (
        ro.query_row(
            "SELECT state FROM restore_requests ORDER BY rowid DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap(),
        ro.query_row("SELECT COUNT(*) FROM action_dispatches", [], |r| r.get(0))
            .unwrap(),
        ro.query_row(
            "SELECT COUNT(*) FROM action_dispatches WHERE action_id = ?1",
            [&act_id],
            |r| r.get(0),
        )
        .unwrap(),
        ro.query_row(
            "SELECT state FROM actions WHERE action_id = ?1",
            [&act_id],
            |r| r.get(0),
        )
        .unwrap(),
        ro.query_row(
            "SELECT mode FROM daemon_state WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .unwrap(),
    );
    assert_eq!(rr_state, "blocked");
    assert_eq!(
        total_disp_cnt, before_total_dispatches,
        "RestoreBackup must never add or retry dispatches when blocked"
    );
    assert_eq!(act_disp_cnt, 1, "active dispatch must never be retried");
    assert_eq!(act_state, "dispatching");
    assert_eq!(db_mode, "read_only_recovery");
    let rcpt_db_state: String = ro
        .query_row(
            "SELECT state FROM command_receipts WHERE command_id = ?1",
            [restore_cmd.command_id.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rcpt_db_state, "blocked");
    drop(ro);

    let rcpt_q = cli
        .query(&qry_env(
            &mut seq,
            None,
            "GetCommandReceipt",
            json!({"command_id": restore_cmd.command_id}),
        ))
        .await
        .unwrap();
    let inspected: CommandReceiptInspection = serde_json::from_value(rcpt_q.result).unwrap();
    assert_eq!(
        inspected.receipt.state,
        ReceiptState::Blocked,
        "FUN-001: GetCommandReceipt must report Blocked when SQLite dispatch blocks restore"
    );

    drop(cli);
    handle
        .shutdown_graceful("fun001 dispatch block done")
        .await
        .unwrap();
}

#[tokio::test]
async fn fun001_restore_accepted_from_read_only_recovery_after_blocked_and_rejects_after_handover()
{
    let dir = local_test_dir("fun001-ro-retry-after-block").unwrap();
    let data = dir.path().join("data");
    let rdv = dir.path().join("rdv");
    let seed = blocking({
        let data = data.clone();
        move || seed_workflow_store(&data, false)
    })
    .await;
    let handle = start_in_process_daemon(data.clone(), rdv).await;
    let mut cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "fun001-ro-retry",
    ))
    .await
    .unwrap();
    let auth = cli.hello().authority_generation;
    let mut seq = 0x4500_u128;

    let (bkp_id, manifest_digest) = request_and_validate_backup(&mut cli, auth, &mut seq).await;

    // Seed an active dispatch to force the initial RestoreBackup into RestorationBlocked + ReadOnlyRecovery.
    let db_path = data.join("unleash-authority.db");
    let act_id = Uuid::from_u128(0xD15B_0001).to_string();
    let disp_id = Uuid::from_u128(0xD15B_0002).to_string();
    blocking({
        let db_path = db_path.clone();
        let act_id = act_id.clone();
        let disp_id = disp_id.clone();
        let proj = seed.project_id.to_string();
        move || {
            let conn = Connection::open(db_path).unwrap();
            let epoch: i64 = conn
                .query_row(
                    "SELECT daemon_epoch FROM daemon_state WHERE singleton = 1",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            conn.execute(
                "INSERT OR IGNORE INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                 VALUES('p-audit', 'system', 'system:audit', 'active', 1)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO actions(
                    action_id, origin_kind, control_principal_id, project_id, action_type,
                    payload_hash, policy_revision, authority_generation, daemon_epoch, fence,
                    state, reconcile_strategy, revision, created_at_ms, updated_at_ms
                 ) VALUES (?1, 'control_plane', 'p-audit', ?2, 'external.webhook',
                    'sha256:0000000000000000000000000000000000000000000000000000000000000001',
                    1, ?3, ?4, 1, 'dispatching', 'observe_then_decide', 1, 100, 100)",
                rusqlite::params![act_id, proj, auth.to_string(), epoch],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO action_dispatches(
                    dispatch_id, action_id, ordinal, adapter_id, request_hash,
                    started_at_ms, ended_at_ms, transport_state, receipt_hash
                 ) VALUES (?1, ?2, 1, 'adapter-audit',
                    'sha256:0000000000000000000000000000000000000000000000000000000000000002',
                    100, NULL, 'dispatch_committed', NULL)",
                rusqlite::params![disp_id, act_id],
            )
            .unwrap();
        }
    })
    .await;

    let cmd_blocked = cmd_env(
        auth,
        &mut seq,
        None,
        bkp_id.as_uuid(),
        Revision::INITIAL,
        "RestoreBackup",
        json!({
            "backup_id": bkp_id,
            "expected_manifest_digest": manifest_digest,
            "confirm_exclusive_recovery": true,
            "reason": "initial restore blocked while dispatch active"
        }),
    );
    let err1 = cli.send_command(&cmd_blocked).await.unwrap_err();
    match err1 {
        ClientError::Remote(ipc) => {
            assert_eq!(ipc.reason_code, Some(ReasonCode::RestorationBlocked));
        }
        other => panic!("expected RestorationBlocked, got {other:?}"),
    }
    let st_after_blk = cli
        .query(&qry_env(&mut seq, None, "GetDaemonStatus", json!({})))
        .await
        .unwrap();
    let mode_blk: DaemonMode = serde_json::from_value(st_after_blk.result["mode"].clone()).unwrap();
    assert_eq!(mode_blk, DaemonMode::ReadOnlyRecovery);

    let rcpt1 = cli
        .query(&qry_env(
            &mut seq,
            None,
            "GetCommandReceipt",
            json!({"command_id": cmd_blocked.command_id}),
        ))
        .await
        .unwrap();
    let ins1: CommandReceiptInspection = serde_json::from_value(rcpt1.result).unwrap();
    assert_eq!(ins1.receipt.state, ReceiptState::Blocked);

    // Reconcile action & finalize dispatch, then retry RestoreBackup WITH A NEW COMMAND from ReadOnlyRecovery!
    let rec_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &mut seq,
            Some(seed.project_id),
            Uuid::parse_str(&act_id).unwrap(),
            Revision::new(1),
            "ReconcileAction",
            json!({
                "action_id": act_id,
                "outcome": "confirmed_failure_no_effect",
                "reason": "reconciled offline before retrying restore"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(rec_rcpt.state, ReceiptState::Completed);

    blocking({
        let db_path = db_path.clone();
        let disp_id = disp_id.clone();
        move || {
            let conn = Connection::open(db_path).unwrap();
            conn.execute(
                "UPDATE action_dispatches SET ended_at_ms = 200, transport_state = 'response_failed'
                 WHERE dispatch_id = ?1",
                [disp_id],
            )
            .unwrap();
        }
    })
    .await;

    let cmd_retry = cmd_env(
        auth,
        &mut seq,
        None,
        bkp_id.as_uuid(),
        Revision::INITIAL,
        "RestoreBackup",
        json!({
            "backup_id": bkp_id,
            "expected_manifest_digest": manifest_digest,
            "confirm_exclusive_recovery": true,
            "reason": "retry restore from read_only_recovery once reconciled"
        }),
    );
    let rcpt2 = cli.send_command(&cmd_retry).await.unwrap();
    assert_eq!(rcpt2.state, ReceiptState::Accepted);
    assert!(
        unleash_store::restore::read_restore_barrier_manifest(&data.join("maintenance"))
            .unwrap()
            .is_none()
    );

    // Third RestoreBackup after handed_over MUST still be rejected!
    let cmd_third = cmd_env(
        auth,
        &mut seq,
        None,
        bkp_id.as_uuid(),
        Revision::INITIAL,
        "RestoreBackup",
        json!({
            "backup_id": bkp_id,
            "expected_manifest_digest": manifest_digest,
            "confirm_exclusive_recovery": true,
            "reason": "third restore must be rejected after handover"
        }),
    );
    let err3 = cli.send_command(&cmd_third).await.unwrap_err();
    match err3 {
        ClientError::Remote(ipc) => {
            assert_eq!(ipc.reason_code, Some(ReasonCode::RecoveryInProgress));
        }
        other => panic!("expected RecoveryInProgress after handover, got {other:?}"),
    }

    drop(cli);
    handle
        .shutdown_graceful("fun001 ro retry done")
        .await
        .unwrap();
}

// ============================================================================
// FUN-007 (P2): Immediate InvocationReconciling on channel EOF without global drain
// ============================================================================

#[tokio::test]
async fn fun007_worker_channel_eof_immediately_reconciles_while_daemon_running_and_holds_slot_until_checkpoint()
 {
    let dir = local_test_dir("fun007-eof-immediate").unwrap();
    let data = dir.path().join("data");
    let rdv = dir.path().join("rdv");
    let started_marker = dir.path().join("eof.started");
    let worker_script = dir.path().join("eof_exit0.py");
    write_test_worker_script(
        &worker_script,
        ScriptWorkerMode::EofExit0,
        &started_marker,
        None,
        None,
    );
    let _pid_guard = PidCleanupGuard {
        marker_file: started_marker.clone(),
        gate_file: None,
    };

    let seed = blocking({
        let data = data.clone();
        move || seed_workflow_store(&data, true)
    })
    .await;
    let handle = start_in_process_daemon(data.clone(), rdv).await;
    let mut cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "fun007-eof",
    ))
    .await
    .unwrap();
    let auth = cli.hello().authority_generation;
    let mut seq = 0x5000_u128;

    let task1 = setup_zero_call_agent_and_task(&mut cli, &data, &seed, auth, &mut seq).await;
    let task2 = setup_extra_mission_agent_and_task(
        &mut cli,
        &data,
        &seed,
        auth,
        &mut seq,
        (
            MissionId::from_u128(0xA202_0001),
            unleash_domain::RunId::from_u128(0xA202_0002),
            WORKER_2,
        ),
    )
    .await;

    // Subscribe to events BEFORE assigning task1.
    let mut sub_cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Tui,
        "fun007-sub",
    ))
    .await
    .unwrap();
    let (_, wm) = sub_cli
        .get_state_snapshot(
            RequestId::from_u128(0x5099),
            Some(seed.project_id),
            Map::new(),
        )
        .await
        .unwrap();
    let mut events = sub_cli
        .subscribe_events(&SubscribeEventsRequest {
            stream_id: wm.stream_id,
            after_sequence: wm.sequence,
            project_id: Some(seed.project_id),
            aggregate_id: None,
            batch_limit: 64,
        })
        .await
        .unwrap();

    assert!(handle.select_packaged_worker(worker_script));
    let inv1 = assign_task_on(&mut cli, auth, &mut seq, seed.project_id, WORKER_1, task1).await;
    // Queue task2 on the 1-seat pool to prove zero auto-retry AND slot remains held!
    let inv2 = assign_task_on(&mut cli, auth, &mut seq, seed.project_id, WORKER_2, task2).await;

    let _pid = wait_for_marker(&started_marker).await;

    // WITHOUT calling shutdown_graceful or mark_draining, daemon stays Ready and
    // InvocationReconciling MUST be observable IMMEDIATELY!
    let proj =
        wait_for_invocation_state(&mut cli, seed.project_id, inv1, "reconciling", &mut seq).await;
    assert_eq!(proj.attempts.len(), 1, "zero auto-retry after EOF");
    assert_eq!(proj.attempts[0].state, "reconciling");

    // Verify ListInvocations over IPC sees reconciling immediately too.
    let list_res = cli
        .query(&qry_env(
            &mut seq,
            Some(seed.project_id),
            "ListInvocations",
            json!({}),
        ))
        .await
        .unwrap();
    let list_proj: ListInvocationsResponse = serde_json::from_value(list_res.result).unwrap();
    assert!(
        list_proj
            .items
            .iter()
            .any(|item| item.invocation_id == inv1 && item.state == InvocationState::Reconciling)
    );

    // Verify SubscribeEvents delivered InvocationReconciling.
    let saw_reconciling_event = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(SubscribeEventsFrame::Events { events: batch, .. }) =
                events.next_events_only_timeout_helper_or_next_frame().await
            {
                if batch.iter().any(|ev| {
                    ev.aggregate_id == inv1.as_uuid()
                        && ev.event_type == "InvocationReconciling"
                        && ev.payload.get("reason").and_then(Value::as_str)
                            == Some("worker_control_channel_closed")
                }) {
                    return true;
                }
            } else {
                return false;
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        saw_reconciling_event,
        "FUN-007: SubscribeEvents must observe InvocationReconciling immediately on EOF"
    );

    // Daemon MUST still be Ready, slot held=1, and task2 STILL queued (not admitted!).
    let ov_res = cli
        .query(&qry_env(&mut seq, None, "GetOverview", json!({})))
        .await
        .unwrap();
    let ov: GetOverviewResponse = serde_json::from_value(ov_res.result).unwrap();
    assert_eq!(ov.mode, DaemonMode::Ready);
    assert_eq!(
        ov.active_slots, 1,
        "FUN-007: admission slot MUST remain held in reconciling until checkpoint proofs attest exit/disposal"
    );

    let inv2_proj: InvView = serde_json::from_value(
        cli.query(&qry_env(
            &mut seq,
            Some(seed.project_id),
            "GetInvocation",
            json!({"invocation_id": inv2}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(inv2_proj.state, "queued");
    assert_eq!(inv2_proj.attempts.len(), 0);

    drop(events);
    drop(sub_cli);
    drop(cli);
    handle
        .shutdown_graceful("checkpoint release next")
        .await
        .unwrap();

    // After daemon shutdown (or via store port), prove slot cannot be released prematurely without 4 proofs,
    // and DOES release strictly after record_execution_checkpoint + complete_execution_checkpoint!
    let pool_id = seed.pool_id;
    let proj_revision = proj.revision;
    let attempt_daemon_epoch = proj.attempts[0].daemon_epoch;
    let fence = proj.attempts[0].fence;
    blocking(move || {
        let store = UnleashStore::open(store_config(&data)).unwrap();
        let (res_id, lease_id, boot_identity): (ReservationId, LeaseId, String) = store
            .read_snapshot(|conn, _| {
                let (res_s, att_s): (String, String) = conn.query_row(
                    "SELECT c.reservation_id, o.attempt_id
                     FROM capacity_reservations c
                     JOIN execution_reservation_owners o ON o.reservation_id = c.reservation_id
                     WHERE o.invocation_id = ?1 AND c.state IN ('held', 'reconciling')
                     ORDER BY c.created_at_ms DESC LIMIT 1",
                    [inv1.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let lease_s: String = conn
                    .query_row(
                        "SELECT lease_id FROM resource_leases
                     WHERE owner_id = ?1 AND state != 'released'
                     ORDER BY rowid DESC LIMIT 1",
                        [&att_s],
                        |r| r.get(0),
                    )
                    .or_else(|_| {
                        conn.query_row(
                            "SELECT lease_id FROM resource_leases
                         WHERE owner_id = ?1 AND state != 'released'
                         ORDER BY rowid DESC LIMIT 1",
                            [inv1.to_string()],
                            |r| r.get(0),
                        )
                    })?;
                let boot: String = conn.query_row(
                    "SELECT boot_identity FROM daemon_state WHERE singleton = 1",
                    [],
                    |r| r.get(0),
                )?;
                Ok((res_s.parse()?, lease_s.parse()?, boot))
            })
            .unwrap();

        assert!(
            store
                .complete_execution_checkpoint(res_id, WaitReason::WaitingOwner)
                .is_err(),
            "slot release without 4 neutralization/checkpoint proofs must fail"
        );
        assert_eq!(
            store
                .execution_pool_state(pool_id)
                .unwrap()
                .current_occupation,
            1
        );

        // Record the 4 checkpoint evidence proofs and release cleanly.
        let ev_bytes = br#"{"proof":"neutralized"}"#;
        let ev_hash = Sha256Digest::from_bytes(ev_bytes);
        let prep = store
            .prepare_object(unleash_store::PrepareObjectRequest {
                object_hash: ev_hash,
                byte_length: ev_bytes.len() as u64,
                media_type: "application/json".to_owned(),
                owner_kind: "evidence".to_owned(),
                owner_id: "audit:fun007".to_owned(),
            })
            .unwrap();
        store.write_prepared_object_bytes(&prep, ev_bytes).unwrap();
        store
            .publish_object_reference(unleash_store::PublishObjectReferenceRequest {
                object_hash: ev_hash,
                pin_id: prep.pin_id,
                object_generation: prep.object_generation,
                owner_kind: "evidence".to_owned(),
                owner_id: "audit:fun007".to_owned(),
                source_field: "proof".to_owned(),
            })
            .unwrap();
        let proofs = ExecutionCheckpointObservation {
            reservation_id: res_id,
            unit: unleash_store::AdmissionUnit::Invocation(inv1),
            unit_revision: Revision::new(proj_revision),
            lease_id,
            authority_generation: auth,
            daemon_epoch: DaemonEpoch::new(attempt_daemon_epoch),
            fence: Fence::new(fence),
            boot_identity,
            checkpoint_published: Uuid::from_u128(0xE007_0001),
            local_model_quiescent: Uuid::from_u128(0xE007_0002),
            continuation_neutralized: Uuid::from_u128(0xE007_0003),
            resources_disposed: Uuid::from_u128(0xE007_0004),
        };
        let proof_rows: [(&str, Uuid); 4] = [
            ("checkpoint-published", proofs.checkpoint_published),
            ("local-model-quiescent", proofs.local_model_quiescent),
            ("continuation-neutralized", proofs.continuation_neutralized),
            ("resources-disposed", proofs.resources_disposed),
        ];
        let p_clone = proofs.clone();
        store
            .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
                tx.execute(
                    "INSERT OR IGNORE INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                     VALUES('audit-fun007', 'service', 'service:audit-fun007', 'active', ?1)",
                    [now.as_i64()],
                )?;
                for (role, id) in proof_rows {
                    tx.execute(
                        "INSERT INTO evidence
                          (evidence_id, kind, snapshot_ref, object_hash, producer_id, observed_at_ms, schema_version, availability)
                         VALUES (?1, 'observation', ?2, ?3, 'audit-fun007', ?4, 1, 'available')",
                        rusqlite::params![
                            id.to_string(),
                            p_clone.evidence_binding(role),
                            ev_hash.to_string(),
                            now.as_i64(),
                        ],
                    )?;
                }
                Ok(())
            })
            .unwrap();
        store.record_execution_checkpoint(proofs).unwrap();
        store
            .complete_execution_checkpoint(res_id, WaitReason::WaitingOwner)
            .unwrap();
        assert_eq!(
            store
                .execution_pool_state(pool_id)
                .unwrap()
                .current_occupation,
            0,
            "slot must release to 0 strictly after neutralization/checkpoint proof completion"
        );
        store.shutdown().unwrap();
    })
    .await;
}

#[tokio::test]
async fn fun007_worker_eof_while_child_still_alive_reconciles_immediately_and_neutralizes_child() {
    let dir = local_test_dir("fun007-eof-linger").unwrap();
    let data = dir.path().join("data");
    let rdv = dir.path().join("rdv");
    let started_marker = dir.path().join("linger.started");
    let gate_file = dir.path().join("linger.gate");
    let worker_script = dir.path().join("eof_linger.py");
    write_test_worker_script(
        &worker_script,
        ScriptWorkerMode::EofLinger,
        &started_marker,
        None,
        Some(&gate_file),
    );
    let _pid_guard = PidCleanupGuard {
        marker_file: started_marker.clone(),
        gate_file: Some(gate_file),
    };

    let seed = blocking({
        let data = data.clone();
        move || seed_workflow_store(&data, true)
    })
    .await;
    let handle = start_in_process_daemon(data.clone(), rdv).await;
    let mut cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "fun007-linger",
    ))
    .await
    .unwrap();
    let auth = cli.hello().authority_generation;
    let mut seq = 0x6000_u128;

    let task1 = setup_zero_call_agent_and_task(&mut cli, &data, &seed, auth, &mut seq).await;
    assert!(handle.select_packaged_worker(worker_script));
    let inv1 = assign_task_on(&mut cli, auth, &mut seq, seed.project_id, WORKER_1, task1).await;
    let child_pid = wait_for_marker(&started_marker).await;

    // Despite child process staying alive after closing stdout, daemon MUST immediately reconcile AND neutralize child!
    let proj =
        wait_for_invocation_state(&mut cli, seed.project_id, inv1, "reconciling", &mut seq).await;
    assert_eq!(proj.attempts.len(), 1);

    // Wait briefly for post-reconciling kill+reap so zero orphan child remains.
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if matches!(
                inspect_process_identity(child_pid),
                Err(PlatformError::ProcessNotFound { .. })
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("FUN-007: lingering child after stdout EOF must be terminated & reaped without leaking orphan");

    // Once the lingering child is killed and reaped (SIGKILL), production worker
    // neutralization (B8-WORKER-CHECKPOINT / A01-001) verifies the 4 CAS proofs,
    // transitions the invocation to waiting_durable, and releases the execution slot.
    let neutralized =
        wait_for_invocation_state(&mut cli, seed.project_id, inv1, "waiting_durable", &mut seq)
            .await;
    assert_eq!(neutralized.attempts.len(), 1);

    let ov_res = cli
        .query(&qry_env(&mut seq, None, "GetOverview", json!({})))
        .await
        .unwrap();
    let ov: GetOverviewResponse = serde_json::from_value(ov_res.result).unwrap();
    assert_eq!(ov.mode, DaemonMode::Ready);
    assert_eq!(
        ov.active_slots, 0,
        "slot released after verified post-kill worker neutralization"
    );

    drop(cli);
    let report = handle
        .shutdown_graceful("linger cleanup complete")
        .await
        .unwrap();
    assert_eq!(report.outcome, unleash_domain::StopOutcome::Complete);
}

#[tokio::test]
async fn fun007_worker_crash_exit_code_keeps_daemon_healthy_for_subsequent_worker_and_shutdown() {
    let dir = local_test_dir("fun007-crash-health").unwrap();
    let data = dir.path().join("data");
    let rdv = dir.path().join("rdv");
    let started_1 = dir.path().join("crash1.started");
    let worker_1_script = dir.path().join("eof_crash1.py");
    write_test_worker_script(
        &worker_1_script,
        ScriptWorkerMode::EofExit1,
        &started_1,
        None,
        None,
    );
    let _pid_guard1 = PidCleanupGuard {
        marker_file: started_1.clone(),
        gate_file: None,
    };

    let seed = blocking({
        let data = data.clone();
        move || seed_workflow_store(&data, false)
    })
    .await;
    let handle = start_in_process_daemon(data.clone(), rdv).await;
    let mut cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "fun007-crash",
    ))
    .await
    .unwrap();
    let auth = cli.hello().authority_generation;
    let mut seq = 0x7000_u128;

    let task1 = setup_zero_call_agent_and_task(&mut cli, &data, &seed, auth, &mut seq).await;
    let task2 = setup_extra_mission_agent_and_task(
        &mut cli,
        &data,
        &seed,
        auth,
        &mut seq,
        (
            MissionId::from_u128(0xA202_0001),
            unleash_domain::RunId::from_u128(0xA202_0002),
            WORKER_2,
        ),
    )
    .await;

    assert!(handle.select_packaged_worker(worker_1_script));
    let inv1 = assign_task_on(&mut cli, auth, &mut seq, seed.project_id, WORKER_1, task1).await;
    let _ = wait_for_marker(&started_1).await;
    let proj1 =
        wait_for_invocation_state(&mut cli, seed.project_id, inv1, "reconciling", &mut seq).await;
    assert_eq!(proj1.attempts.len(), 1);

    // Now start a second healthy worker on task2; daemon must NOT be poisoned by task1 exiting with code 1!
    let started_2 = dir.path().join("ok2.started");
    let worker_2_script = dir.path().join("ok2.py");
    write_test_worker_script(
        &worker_2_script,
        ScriptWorkerMode::WaitDrainExit0,
        &started_2,
        None,
        None,
    );
    let _pid_guard2 = PidCleanupGuard {
        marker_file: started_2.clone(),
        gate_file: None,
    };
    assert!(handle.select_packaged_worker(worker_2_script));
    let inv2 = assign_task_on(&mut cli, auth, &mut seq, seed.project_id, WORKER_2, task2).await;
    let _ = wait_for_marker(&started_2).await;
    let proj2 =
        wait_for_invocation_state(&mut cli, seed.project_id, inv2, "running", &mut seq).await;
    assert_eq!(proj2.state, "running");

    drop(cli);
    let report = handle
        .shutdown_graceful("both closed cleanly")
        .await
        .unwrap();
    assert_eq!(report.outcome, unleash_domain::StopOutcome::Complete);
}

// ============================================================================
// SEC-005 (P3): End-to-end upload budget cleanliness across success & error
// ============================================================================

#[tokio::test]
async fn sec005_sequential_uploads_and_failures_never_exhaust_global_upload_budget() {
    let dir = local_test_dir("sec005-ipc-e2e").unwrap();
    let data = dir.path().join("data");
    let rdv = dir.path().join("rdv");
    let seed = blocking({
        let data = data.clone();
        move || seed_workflow_store(&data, false)
    })
    .await;
    let handle = start_in_process_daemon(data, rdv).await;
    let mut cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "sec005-e2e",
    ))
    .await
    .unwrap();
    let auth = cli.hello().authority_generation;
    let mut seq = 0x8000_u128;

    // Repeating 8 x ~5.2 MiB (total ~42 MiB > 32 MiB global limit!) sequential uploads & failures
    // must succeed without ever accumulating leaked reservations (rows <= 2500 << MAX_CSV_ROWS = 10_000).
    let padding = "a".repeat(2100);
    let mut payload_rows = String::from("id,val\n");
    for row_idx in 0_u32..2500 {
        let _ = writeln!(payload_rows, "r{row_idx},{padding}");
    }
    let mut queue = CommandCorrelationQueue::in_memory();

    for i in 0_u128..8 {
        let mut content = payload_rows.clone();
        let _ = writeln!(content, "u{i},200");
        let bytes = content.as_bytes();
        let sha = Sha256Digest::from_bytes(bytes);
        seq += 1;
        let cid = CommandId::from_u128(0x8800_0000 + i);
        let env = CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(seq),
            command_id: cid,
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(seed.project_id),
            aggregate_id: cid.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: String::from("ImportAutomationData"),
            payload: match json!({
                "source": {
                    "kind": "client_upload",
                    "byte_length": bytes.len(),
                    "sha256": sha
                }
            }) {
                Value::Object(m) => m,
                _ => Map::new(),
            },
        };
        let ts = i64::try_from(i).unwrap() * 10;
        queue.enqueue(env, ts + 1).unwrap();
        let (_, rcpt) = cli
            .upload_and_submit(
                &mut queue,
                cid,
                RequestId::from_u128(seq + 100),
                bytes,
                ts + 2,
            )
            .await
            .unwrap();
        assert_eq!(rcpt.state, ReceiptState::Completed);
        seq += 1;
    }

    // One malformed CSV (~5.2 MiB) failing during parse must also release cleanly.
    let mut bad_rows = String::from("id,id\n");
    for row_idx in 0_u32..2500 {
        let _ = writeln!(bad_rows, "x{row_idx},{padding}");
    }
    let bad_bytes = bad_rows.as_bytes();
    let bad_sha = Sha256Digest::from_bytes(bad_bytes);
    let bad_cid = CommandId::from_u128(0x8899_0001);
    let bad_env = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(seq + 1),
        command_id: bad_cid,
        authority_generation: auth,
        actor_ref: None,
        project_id: Some(seed.project_id),
        aggregate_id: bad_cid.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: String::from("ImportAutomationData"),
        payload: match json!({
            "source": {
                "kind": "client_upload",
                "byte_length": bad_bytes.len(),
                "sha256": bad_sha
            }
        }) {
            Value::Object(m) => m,
            _ => Map::new(),
        },
    };
    queue.enqueue(bad_env, 900).unwrap();
    let bad_err = cli
        .upload_and_submit(
            &mut queue,
            bad_cid,
            RequestId::from_u128(seq + 2),
            bad_bytes,
            901,
        )
        .await
        .unwrap_err();
    match bad_err {
        ClientError::Remote(ipc) => {
            assert_eq!(ipc.reason_code, Some(ReasonCode::AutomationInputInvalid));
        }
        other => panic!("expected AutomationInputInvalid, got {other:?}"),
    }

    drop(cli);
    handle.shutdown_graceful("sec005 e2e done").await.unwrap();
}

trait SubscribeExt {
    async fn next_events_only_timeout_helper_or_next_frame(
        &mut self,
    ) -> Option<SubscribeEventsFrame>;
}

impl SubscribeExt for EventStreamReader {
    async fn next_events_only_timeout_helper_or_next_frame(
        &mut self,
    ) -> Option<SubscribeEventsFrame> {
        self.next_frame().await.ok().flatten()
    }
}
