// SPDX-License-Identifier: Apache-2.0
//! W2B Audit Tests — FUN-011 (F004 Direct N+2 Delegation) & FUN-012 (Decision Chain 8-Turn Bound / `DecisionStalled`).
//!
//! Couvre `REQ-ORCH-001`, `REQ-ORCH-002`, `REQ-ORCH-004`, `REQ-ORCH-005`, `REQ-ORCH-006`,
//! `T-F004-001`, `T-F004-002`, `T-F004-006`, `ADR-12` et `INV-012`.
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_lines,
    reason = "Suite d'intégration réelle sur socket UDS et SQLite WAL avec fixtures déterministes"
)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use tempfile::TempDir;
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{
    AuthVerifierPort, AuthenticatedSession, DaemonConfig, DaemonHandle, DaemonStartOutcome,
    PeerUidAuthVerifier, UnleashDaemon,
};
use unleash_domain::{
    ActorId, AgentId, AgentLevel, AgentState, AuthorityGeneration, CommandId, EvidenceId, GoalId,
    InvocationId, MissionId, ProjectId, RequestId, Revision, RunId, Sha256Digest, StepId,
};
use unleash_platform::inspect_process_identity;
use unleash_protocol::dto::{
    ConversationMessageProjection, ListAgentsResponse, ListDecisionsResponse,
    ListInvocationsResponse, SearchEventsQuery,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, HelloRequest, IpcError, ProtocolVersion, QueryEnvelope,
    QueryResponse, ReasonCode, ReceiptState,
};
use unleash_store::decisions::{
    DecisionChainProgressKind, DecisionChainTurnOutcomeRequest, MANAGER_DECISION_CATEGORY,
    is_harness_progress_policy_registered,
};
use unleash_store::{
    AggregateKind, CommandMutation, CommitCommandRequest, PrepareObjectRequest,
    PublishObjectReferenceRequest, StoreConfig, UnleashStore, WriteCriticality,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

const PROJECT_A: ProjectId = ProjectId::from_u128(0x72b0_0001);
const PROJECT_B: ProjectId = ProjectId::from_u128(0x72b0_0002);

const N2_AGENT: AgentId = AgentId::from_u128(0x72b0_0101);
const N1_AGENT: AgentId = AgentId::from_u128(0x72b0_0102);
const N0_EXISTING: AgentId = AgentId::from_u128(0x72b0_0103);
const N1_OTHER: AgentId = AgentId::from_u128(0x72b0_0104);
const N1_PROJECT_B: AgentId = AgentId::from_u128(0x72b0_0105);

const GOAL_1: GoalId = GoalId::from_u128(0x72b0_0201);
const MISSION_AGENT_OWNED: MissionId = MissionId::from_u128(0x72b0_0301);
const MISSION_HUMAN_NO_OWNER: MissionId = MissionId::from_u128(0x72b0_0302);
const MISSION_HUMAN_LEADER_N1: MissionId = MissionId::from_u128(0x72b0_0303);
const MISSION_HUMAN_UNASSIGNED: MissionId = MissionId::from_u128(0x72b0_0304);

const EV_AVAIL: EvidenceId = EvidenceId::from_u128(0x72b0_0401);
const EV_UNAVAIL: EvidenceId = EvidenceId::from_u128(0x72b0_0402);
const EV_FOREIGN: EvidenceId = EvidenceId::from_u128(0x72b0_0403);
const EV_CLAIM: EvidenceId = EvidenceId::from_u128(0x72b0_0404);
const EV_CORRUPT: EvidenceId = EvidenceId::from_u128(0x72b0_0405);

struct HierarchyAuthVerifier;

impl AuthVerifierPort for HierarchyAuthVerifier {
    fn authenticate_peer(
        &self,
        peer: unleash_platform::PeerCredentials,
        hello: &HelloRequest,
    ) -> Result<AuthenticatedSession, IpcError> {
        let mut session = PeerUidAuthVerifier.authenticate_peer(peer, hello)?;
        match hello.client_version.as_str() {
            "agent-n2" => {
                session.actor_ref = format!("agent:{N2_AGENT}");
                session.actor_id = ActorId::new(session.actor_ref.clone()).unwrap();
            }
            "agent-n1" => {
                session.actor_ref = format!("agent:{N1_AGENT}");
                session.actor_id = ActorId::new(session.actor_ref.clone()).unwrap();
            }
            "agent-n0" => {
                session.actor_ref = format!("agent:{N0_EXISTING}");
                session.actor_id = ActorId::new(session.actor_ref.clone()).unwrap();
            }
            "tui-scoped-a" => {
                session.allowed_projects = Some([PROJECT_A].into_iter().collect());
            }
            _ => {}
        }
        Ok(session)
    }
}

struct PidCleanupGuard {
    marker_file: PathBuf,
}

impl Drop for PidCleanupGuard {
    fn drop(&mut self) {
        let Ok(raw) = std::fs::read_to_string(&self.marker_file) else {
            return;
        };
        for line in raw.lines() {
            let Ok(pid) = line.trim().parse::<u32>() else {
                continue;
            };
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
    for candidate in ["/usr/bin/python3", "/usr/local/bin/python3", "/bin/python3"] {
        let p = Path::new(candidate);
        if p.is_file() {
            return p.to_path_buf();
        }
    }
    if let Some(found) = std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join("python3"))
            .find(|full| full.is_file())
    }) {
        return found;
    }
    panic!("python3 required for real daemon wakeup worker test");
}

fn write_control_worker_script(path: &Path, started_log: &Path) {
    write_python_control_worker(path, started_log, false);
}

fn write_eof_hanging_control_worker_script(path: &Path, started_log: &Path) {
    write_python_control_worker_with_tail(
        path,
        started_log,
        "import time\nsys.stdout.buffer.flush()\nos.close(1)\ntime.sleep(10.0)\nsys.exit(1)\n",
    );
}

fn write_nonzero_exit_control_worker_script(path: &Path, started_log: &Path, exit_code: i32) {
    let tail = format!("sys.stdout.buffer.close()\nsys.exit({exit_code})\n");
    write_python_control_worker_with_tail(path, started_log, &tail);
}

fn write_python_control_worker(path: &Path, started_log: &Path, hang_after_eof: bool) {
    let tail = if hang_after_eof {
        "import time\nsys.stdout.buffer.flush()\nos.close(1)\ntime.sleep(10.0)\nsys.exit(1)\n"
    } else {
        "sys.stdout.buffer.close()\nsys.exit(0)\n"
    };
    write_python_control_worker_with_tail(path, started_log, tail);
}

fn write_python_control_worker_with_tail(path: &Path, started_log: &Path, tail: &str) {
    let py = find_python3();
    let script = format!(
        r#"#!{py}
import json, os, struct, sys

LOG = {log:?}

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

write_frame({{"wire_version": wv, "kind": "activated", "pid": pid, "binding": binding}})
with open(LOG, "a") as f:
    f.write(f"{{pid}}\n")
{tail}"#,
        py = py.display(),
        log = started_log.to_string_lossy().as_ref(),
        tail = tail,
    );
    std::fs::write(path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

struct AuditDaemon {
    rdv_guard: TempDir,
    rdv_path: PathBuf,
    data_guard: TempDir,
    daemon: Option<DaemonHandle>,
    socket: PathBuf,
    auth: AuthorityGeneration,
    seq: AtomicU64,
}

impl AuditDaemon {
    async fn start() -> Self {
        let rdv = local_test_dir("w2b-audit-rdv").unwrap();
        std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let data = local_test_dir("w2b-audit-data").unwrap();
        let data_path = data.path().to_path_buf();
        tokio::task::spawn_blocking(move || seed_hierarchy_store(&data_path))
            .await
            .unwrap();
        Self::start_existing(rdv, data).await
    }

    async fn start_existing(rdv: TempDir, data: TempDir) -> Self {
        let rdv_path = rdv.path().to_path_buf();
        let DaemonStartOutcome::Started(daemon) = UnleashDaemon::start(DaemonConfig {
            data_root: Some(data.path().to_path_buf()),
            rendezvous_dir: Some(rdv_path.clone()),
            auth_verifier: Arc::new(HierarchyAuthVerifier),
            ..DaemonConfig::default()
        })
        .await
        .unwrap() else {
            panic!("isolated audit daemon must start cleanly");
        };
        let socket = daemon.socket_path().to_path_buf();
        let admin = UnleashClient::connect(ClientConfig::new(
            socket.clone(),
            ClientKind::Cli,
            "audit-bootstrap",
        ))
        .await
        .unwrap();
        let auth = admin.hello().authority_generation;
        drop(admin);
        Self {
            rdv_guard: rdv,
            rdv_path,
            data_guard: data,
            daemon: Some(daemon),
            socket,
            auth,
            seq: AtomicU64::new(500_000),
        }
    }

    async fn restart_with_store_mutation<F>(mut self, mutate: F) -> Self
    where
        F: FnOnce(&UnleashStore) + Send + 'static,
    {
        if let Some(daemon) = self.daemon.take() {
            daemon
                .shutdown_graceful("w2b-restart-mutate")
                .await
                .unwrap();
        }
        let path = self.data_guard.path().to_path_buf();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(StoreConfig::new(&path)).unwrap();
            mutate(&store);
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
        let DaemonStartOutcome::Started(daemon) = UnleashDaemon::start(DaemonConfig {
            data_root: Some(self.data_guard.path().to_path_buf()),
            rendezvous_dir: Some(self.rdv_path.clone()),
            auth_verifier: Arc::new(HierarchyAuthVerifier),
            ..DaemonConfig::default()
        })
        .await
        .unwrap() else {
            panic!("restarted audit daemon must own its authority");
        };
        let socket = daemon.socket_path().to_path_buf();
        let admin = UnleashClient::connect(ClientConfig::new(
            socket.clone(),
            ClientKind::Cli,
            "audit-rebootstrap",
        ))
        .await
        .unwrap();
        let auth = admin.hello().authority_generation;
        drop(admin);
        Self {
            rdv_guard: self.rdv_guard,
            rdv_path: self.rdv_path,
            data_guard: self.data_guard,
            daemon: Some(daemon),
            socket,
            auth,
            seq: self.seq,
        }
    }

    async fn restart(self) -> Self {
        self.restart_with_store_mutation(|_| {}).await
    }

    async fn connect(&self, kind: ClientKind, version: &str) -> UnleashClient {
        UnleashClient::connect(ClientConfig::new(self.socket.clone(), kind, version))
            .await
            .unwrap()
    }

    fn next_id(&self) -> u128 {
        u128::from(self.seq.fetch_add(1, Ordering::Relaxed))
    }

    fn data_root(&self) -> &Path {
        self.data_guard.path()
    }

    fn cmd(
        &self,
        command_type: &str,
        project_id: Option<ProjectId>,
        aggregate_id: Uuid,
        expected_revision: u64,
        payload: Value,
    ) -> CommandEnvelope {
        let cid = self.next_id();
        CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(self.next_id()),
            command_id: CommandId::from_u128(cid),
            authority_generation: self.auth,
            actor_ref: None,
            project_id,
            aggregate_id,
            expected_revision: Revision::new(expected_revision),
            command_type: command_type.to_owned(),
            payload: serde_json::from_value(payload).unwrap(),
        }
    }

    fn query(
        &self,
        query_type: &str,
        project_id: Option<ProjectId>,
        payload: Value,
    ) -> QueryEnvelope {
        QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(self.next_id()),
            query_type: query_type.to_owned(),
            project_id,
            payload: serde_json::from_value(payload).unwrap(),
        }
    }

    async fn shutdown(mut self) {
        if let Some(daemon) = self.daemon.take() {
            daemon.shutdown_graceful("w2b-audit-done").await.unwrap();
        }
    }
}

fn open_ro(root: &Path) -> Connection {
    Connection::open_with_flags(
        StoreConfig::new(root).db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
}

fn decode_query<T: serde::de::DeserializeOwned>(resp: QueryResponse) -> T {
    serde_json::from_value(resp.result).unwrap()
}

fn expect_remote_error(res: Result<unleash_protocol::CommandReceipt, ClientError>) -> IpcError {
    match res {
        Err(ClientError::Remote(err)) => err,
        other => panic!("expected remote IPC error, got {other:?}"),
    }
}

fn seed_hierarchy_store(root: &Path) {
    let store = UnleashStore::open(StoreConfig::new(root)).unwrap();
    let auth = store.active_authority_generation().unwrap();
    let human_actor = ActorId::new(format!("uid:{}", unleash_platform::effective_uid())).unwrap();

    for (idx, project, name) in [
        (1_u128, PROJECT_A, "Audit Project A"),
        (2_u128, PROJECT_B, "Audit Project B"),
    ] {
        store
            .commit_command(CommitCommandRequest {
                actor_id: human_actor.clone(),
                envelope: CommandEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(idx),
                    command_id: CommandId::from_u128(idx),
                    authority_generation: auth,
                    actor_ref: None,
                    project_id: Some(project),
                    aggregate_id: project.as_uuid(),
                    expected_revision: Revision::INITIAL,
                    command_type: "CreateProject".to_owned(),
                    payload: serde_json::Map::new(),
                },
                target_aggregate: AggregateKind::Project,
                operation_id: None,
                receipt_state: ReceiptState::Completed,
                result_ref: None,
                retention_days_override: None,
                fence_assertion: None,
                mutation: CommandMutation::CreateProject {
                    project_id: project,
                    name: name.to_owned(),
                    weight: 1,
                },
                events: Vec::new(),
                capacity_reservations: Vec::new(),
                budget_reservations: Vec::new(),
            })
            .unwrap();
    }

    for (idx, agent_id, level, parent, creator, project_id) in [
        (
            3_u128,
            N2_AGENT,
            AgentLevel::NPlus2,
            None,
            None,
            Some(PROJECT_A),
        ),
        (
            4_u128,
            N1_AGENT,
            AgentLevel::NPlus1,
            Some(N2_AGENT),
            Some(N2_AGENT),
            Some(PROJECT_A),
        ),
        (
            5_u128,
            N0_EXISTING,
            AgentLevel::N,
            Some(N1_AGENT),
            Some(N1_AGENT),
            Some(PROJECT_A),
        ),
        (
            6_u128,
            N1_OTHER,
            AgentLevel::NPlus1,
            Some(N2_AGENT),
            Some(N2_AGENT),
            Some(PROJECT_A),
        ),
        (
            7_u128,
            N1_PROJECT_B,
            AgentLevel::NPlus1,
            None,
            None,
            Some(PROJECT_B),
        ),
    ] {
        store
            .commit_command(CommitCommandRequest {
                actor_id: human_actor.clone(),
                envelope: CommandEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(idx),
                    command_id: CommandId::from_u128(idx),
                    authority_generation: auth,
                    actor_ref: None,
                    project_id,
                    aggregate_id: agent_id.as_uuid(),
                    expected_revision: Revision::INITIAL,
                    command_type: "CreateAgent".to_owned(),
                    payload: serde_json::Map::new(),
                },
                target_aggregate: AggregateKind::Agent,
                operation_id: None,
                receipt_state: ReceiptState::Completed,
                result_ref: None,
                retention_days_override: None,
                fence_assertion: None,
                mutation: CommandMutation::CreateAgent {
                    agent_id,
                    level,
                    organization_parent_id: parent,
                    created_by_agent_id: creator,
                    project_id,
                    state: AgentState::Dormant,
                },
                events: Vec::new(),
                capacity_reservations: Vec::new(),
                budget_reservations: Vec::new(),
            })
            .unwrap();
    }

    store
        .register_principal(human_actor.as_str(), "user", human_actor.as_str())
        .unwrap();
    for aid in [N2_AGENT, N1_AGENT, N0_EXISTING, N1_OTHER, N1_PROJECT_B] {
        let pref = format!("agent:{aid}");
        store.register_principal(&pref, "agent", &pref).unwrap();
    }

    store
        .commit_command(CommitCommandRequest {
            actor_id: human_actor.clone(),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(20),
                command_id: CommandId::from_u128(20),
                authority_generation: auth,
                actor_ref: None,
                project_id: Some(PROJECT_A),
                aggregate_id: GOAL_1.as_uuid(),
                expected_revision: Revision::INITIAL,
                command_type: "CreateGoal".to_owned(),
                payload: serde_json::Map::new(),
            },
            target_aggregate: AggregateKind::Goal,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::CreateGoal {
                goal_id: GOAL_1,
                project_id: PROJECT_A,
                owner_principal_id: None,
                owner_agent_id: Some(N2_AGENT),
                completion_policy: unleash_domain::CompletionPolicy::OwnerAgent,
                definition_ref: "def.audit.goal".to_owned(),
            },
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        })
        .unwrap();

    for (cmd_id, mission_id, owner_user, owner_agent, leader) in [
        (
            21_u128,
            MISSION_AGENT_OWNED,
            None,
            Some(N2_AGENT),
            Some(N2_AGENT),
        ),
        (
            22_u128,
            MISSION_HUMAN_NO_OWNER,
            Some(human_actor.as_str().to_owned()),
            None,
            None,
        ),
        (
            23_u128,
            MISSION_HUMAN_LEADER_N1,
            Some(human_actor.as_str().to_owned()),
            None,
            Some(N1_AGENT),
        ),
        (
            24_u128,
            MISSION_HUMAN_UNASSIGNED,
            Some(human_actor.as_str().to_owned()),
            None,
            None,
        ),
    ] {
        store
            .commit_command(CommitCommandRequest {
                actor_id: human_actor.clone(),
                envelope: CommandEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(cmd_id),
                    command_id: CommandId::from_u128(cmd_id),
                    authority_generation: auth,
                    actor_ref: None,
                    project_id: Some(PROJECT_A),
                    aggregate_id: mission_id.as_uuid(),
                    expected_revision: Revision::INITIAL,
                    command_type: "AssignMission".to_owned(),
                    payload: serde_json::Map::new(),
                },
                target_aggregate: AggregateKind::Mission,
                operation_id: None,
                receipt_state: ReceiptState::Accepted,
                result_ref: None,
                retention_days_override: None,
                fence_assertion: None,
                mutation: CommandMutation::CreateMission {
                    mission_id,
                    goal_id: Some(GOAL_1),
                    project_id: PROJECT_A,
                    owner_principal_id: owner_user,
                    owner_agent_id: owner_agent,
                    completion_policy: unleash_domain::CompletionPolicy::OwnerAgent,
                    state: unleash_domain::MissionState::Active,
                },
                events: Vec::new(),
                capacity_reservations: Vec::new(),
                budget_reservations: Vec::new(),
            })
            .unwrap();
        if let Some(leader_id) = leader {
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                    tx.execute(
                        "UPDATE missions SET leader_agent_id = ?1 WHERE mission_id = ?2",
                        params![leader_id.to_string(), mission_id.to_string()],
                    )?;
                    Ok(())
                })
                .unwrap();
        }
    }

    let bytes_a = br#"{"bundle":"evidence-integration-1","project":"A"}"#;
    let hash_a = Sha256Digest::from_bytes(bytes_a);
    let handle_a = store
        .prepare_object(PrepareObjectRequest {
            object_hash: hash_a,
            byte_length: bytes_a.len() as u64,
            media_type: "application/json".to_owned(),
            owner_kind: "evidence".to_owned(),
            owner_id: EV_AVAIL.to_string(),
        })
        .unwrap();
    store
        .write_prepared_object_bytes(&handle_a, bytes_a)
        .unwrap();
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            object_hash: hash_a,
            pin_id: handle_a.pin_id,
            object_generation: handle_a.object_generation,
            owner_kind: "evidence".to_owned(),
            owner_id: EV_AVAIL.to_string(),
            source_field: "bundle".to_owned(),
        })
        .unwrap();

    let bytes_b = br#"{"bundle":"foreign","project":"B"}"#;
    let hash_b = Sha256Digest::from_bytes(bytes_b);
    let handle_b = store
        .prepare_object(PrepareObjectRequest {
            object_hash: hash_b,
            byte_length: bytes_b.len() as u64,
            media_type: "application/json".to_owned(),
            owner_kind: "evidence".to_owned(),
            owner_id: EV_FOREIGN.to_string(),
        })
        .unwrap();
    store
        .write_prepared_object_bytes(&handle_b, bytes_b)
        .unwrap();
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            object_hash: hash_b,
            pin_id: handle_b.pin_id,
            object_generation: handle_b.object_generation,
            owner_kind: "evidence".to_owned(),
            owner_id: EV_FOREIGN.to_string(),
            source_field: "bundle".to_owned(),
        })
        .unwrap();

    let bytes_corrupt = br#"{"bundle":"corrupt-evidence","project":"A"}"#;
    let hash_corrupt = Sha256Digest::from_bytes(bytes_corrupt);
    let handle_corrupt = store
        .prepare_object(PrepareObjectRequest {
            object_hash: hash_corrupt,
            byte_length: bytes_corrupt.len() as u64,
            media_type: "application/json".to_owned(),
            owner_kind: "evidence".to_owned(),
            owner_id: EV_CORRUPT.to_string(),
        })
        .unwrap();
    store
        .write_prepared_object_bytes(&handle_corrupt, bytes_corrupt)
        .unwrap();
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            object_hash: hash_corrupt,
            pin_id: handle_corrupt.pin_id,
            object_generation: handle_corrupt.object_generation,
            owner_kind: "evidence".to_owned(),
            owner_id: EV_CORRUPT.to_string(),
            source_field: "bundle".to_owned(),
        })
        .unwrap();
    let corrupt_path = store
        .config()
        .artifacts_dir
        .join(&handle_corrupt.relative_path);
    std::fs::write(&corrupt_path, b"corrupted-cas-bytes").unwrap();

    let mut role_records: Vec<(String, &'static str, &'static str, &'static str)> = Vec::new();
    for (idx, (reg_id, pub_state)) in [
        ("binding-integrator-1", "published"),
        ("binding-leader-1", "published"),
        ("binding-revoked-1", "revoked"),
        ("binding-root-1", "published"),
    ]
    .into_iter()
    .enumerate()
    {
        let role_bytes = if pub_state == "published" {
            let (role_id, level) = match reg_id {
                "binding-integrator-1" => ("integrator", "N"),
                "binding-leader-1" => ("leader", "N+1"),
                _ => ("root", "N+2"),
            };
            json!({
                "title":role_id,"instructions_markdown":json!({
                    "schema_version":"unleash.role.v1","role_id":role_id,"version":1,
                    "scope":{"kind":"project","owner_id":PROJECT_A},"level":level,
                    "entry_skill":{"id":"fixture.control","version":1},
                    "skills":[{"id":"fixture.control","version":1}],
                    "contracts":[{"id":"fixture.control","version":1}]
                }).to_string(),
                "contract":{},"permissions":[],"dependencies":[],"metadata":{}
            })
            .to_string()
            .into_bytes()
        } else {
            format!(r#"{{"role":"{reg_id}","schema":1}}"#).into_bytes()
        };
        let role_hash = Sha256Digest::from_bytes(&role_bytes);
        let role_handle = store
            .prepare_object(PrepareObjectRequest {
                object_hash: role_hash,
                byte_length: role_bytes.len() as u64,
                media_type: "application/json".to_owned(),
                owner_kind: "registry_version".to_owned(),
                owner_id: reg_id.to_owned(),
            })
            .unwrap();
        store
            .write_prepared_object_bytes(&role_handle, &role_bytes)
            .unwrap();
        store
            .publish_object_reference(PublishObjectReferenceRequest {
                object_hash: role_hash,
                pin_id: role_handle.pin_id,
                object_generation: role_handle.object_generation,
                owner_kind: "registry_version".to_owned(),
                owner_id: reg_id.to_owned(),
                source_field: "content_hash".to_owned(),
            })
            .unwrap();
        role_records.push((
            role_hash.as_prefixed_str(),
            reg_id,
            pub_state,
            if idx == 0 {
                "integrator"
            } else if idx == 1 {
                "leader"
            } else if idx == 2 {
                "revoked_role"
            } else {
                "root"
            },
        ));
    }

    let auth_str = auth.to_string();
    let human_str = human_actor.as_str().to_owned();
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let ts = now.as_i64();
            let p_ref = format!("agent:{N2_AGENT}");
            tx.execute(
                "UPDATE projects SET settings_json = ?1 WHERE project_id = ?2",
                params![
                    json!({ "scopes": ["scope-integration-1", "scope-lead-1"] }).to_string(),
                    PROJECT_A.to_string(),
                ],
            )?;
            for (r_idx, (r_hash, reg_id, pub_state, entry_id)) in
                role_records.iter().enumerate()
            {
                let disc_id = Uuid::from_u128(0x72b0_d001 + r_idx as u128).to_string();
                let eval_id = Uuid::from_u128(0x72b0_e101 + r_idx as u128).to_string();
                tx.execute(
                    "INSERT INTO discovery_receipts(discovery_receipt_id,authority_generation,decision,content_hash,created_at_ms)
                     VALUES (?1,?2,'create',?3,?4)",
                    params![disc_id, auth_str, r_hash, ts],
                )?;
                tx.execute(
                    "INSERT INTO registry_entries(entry_kind,scope_kind,scope_owner_key,entry_id,state,revision)
                     VALUES ('role','project',?1,?2,'active',1)",
                    params![PROJECT_A.to_string(), *entry_id],
                )?;
                tx.execute(
                    "INSERT INTO evaluation_reports(evaluation_report_id,subject_kind,subject_id,required_checks,judge_policy,result,content_hash,created_at_ms)
                     VALUES (?1,'role',?2,'[]','test','passed',?3,?4)",
                    params![eval_id, *entry_id, r_hash, ts],
                )?;
                tx.execute(
                    "INSERT INTO registry_versions(registry_version_id,entry_kind,scope_kind,scope_owner_key,entry_id,version,schema_version,content_hash,publication_state,author_principal_id,discovery_receipt_id,evaluation_report_id,published_at_ms)
                     VALUES (?1,'role','project',?2,?3,1,1,?4,?5,?6,?7,?8,?9)",
                    params![
                        *reg_id,
                        PROJECT_A.to_string(),
                        *entry_id,
                        r_hash,
                        *pub_state,
                        human_str,
                        disc_id,
                        eval_id,
                        ts,
                    ],
                )?;
            }
            tx.execute(
                "UPDATE object_records SET project_id = ?1 WHERE object_hash IN (?2, ?3)",
                params![
                    PROJECT_A.to_string(),
                    hash_a.as_prefixed_str(),
                    hash_corrupt.as_prefixed_str(),
                ],
            )?;
            tx.execute(
                "UPDATE object_records SET project_id = ?1 WHERE object_hash = ?2",
                params![PROJECT_B.to_string(), hash_b.as_prefixed_str()],
            )?;
            tx.execute(
                "INSERT INTO evidence(evidence_id, kind, snapshot_ref, object_hash, producer_id, observed_at_ms, schema_version, availability)
                 VALUES (?1, 'observation', 'snap:avail', ?2, ?3, ?4, 1, 'available'),
                        (?5, 'observation', 'snap:unavail', ?2, ?3, ?4, 1, 'unavailable'),
                        (?6, 'observation', 'snap:foreign', ?7, ?3, ?4, 1, 'available'),
                        (?8, 'claim', 'snap:claim', ?2, ?3, ?4, 1, 'available'),
                        (?9, 'observation', 'snap:corrupt', ?10, ?3, ?4, 1, 'available')",
                params![
                    EV_AVAIL.to_string(),
                    hash_a.as_prefixed_str(),
                    p_ref,
                    ts,
                    EV_UNAVAIL.to_string(),
                    EV_FOREIGN.to_string(),
                    hash_b.as_prefixed_str(),
                    EV_CLAIM.to_string(),
                    EV_CORRUPT.to_string(),
                    hash_corrupt.as_prefixed_str(),
                ],
            )?;
            Ok(())
        })
        .unwrap();

    store.shutdown().unwrap();
}

// T-F004-002 / REQ-ORCH-002: a role selected through SearchRoles must be usable as-is.
#[tokio::test]
async fn t_v2_agent_delegation_resolves_public_role_uuid_and_rejects_unavailable_versions() {
    let daemon = AuditDaemon::start().await;
    let mut operator = daemon.connect(ClientKind::Gui, "audit-observer").await;
    let search: Value = decode_query(
        operator
            .query(&daemon.query(
                "SearchRoles",
                Some(PROJECT_A),
                json!({"query":"integrator","status":"published","page_size":50}),
            ))
            .await
            .unwrap(),
    );
    let role_uuid = search
        .get("items")
        .expect("projection contains items")
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item.get("id").expect("projection contains id") == "integrator")
        .unwrap()
        .get("version_id")
        .expect("role contains version_id")
        .as_str()
        .unwrap()
        .to_owned();
    assert!(Uuid::parse_str(&role_uuid).is_ok());
    let target = AgentId::from_u128(0x72b0_9801);
    let mut command = daemon.cmd(
        "CreateAgent",
        Some(PROJECT_A),
        target.as_uuid(),
        0,
        json!({
            "level":"N", "organization_parent_id":N2_AGENT,
            "mission_id":MISSION_AGENT_OWNED, "owner_agent_id":N2_AGENT,
            "scope_ref":"scope-integration-1", "role_binding_ref":role_uuid,
            "objective":"Delegate using the exact public role version selected in the catalogue",
            "evidence_bundle_id":EV_AVAIL.to_string(), "mission_revision":1
        }),
    );
    let receipt = operator.send_command(&command).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Completed);
    command.request_id = RequestId::from_u128(daemon.next_id());
    assert_eq!(
        operator.send_command(&command).await.unwrap().receipt_id,
        receipt.receipt_id
    );
    let stored_role: String = open_ro(daemon.data_root())
        .query_row(
            "SELECT role_version_id FROM mission_assignments WHERE agent_id=?1",
            [target.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored_role, "binding-integrator-1");

    // Public IDs for revoked/foreign/missing versions must fail without any new agent.
    let before: i64 = open_ro(daemon.data_root())
        .query_row("SELECT COUNT(*) FROM agents", [], |row| row.get(0))
        .unwrap();
    for (index, reference) in ["binding-revoked-1", "missing-role-version"]
        .into_iter()
        .enumerate()
    {
        let digest = Sha256Digest::from_bytes(reference.as_bytes());
        let mut bytes = [0_u8; 16];
        bytes.copy_from_slice(&digest.as_raw_bytes()[..16]);
        let public_id = Uuid::from_bytes(bytes);
        let refused = operator
            .send_command(&daemon.cmd(
                "CreateAgent",
                Some(PROJECT_A),
                Uuid::from_u128(0x72b0_9810 + index as u128),
                0,
                json!({
                    "level":"N", "organization_parent_id":N2_AGENT,
                    "mission_id":MISSION_AGENT_OWNED, "owner_agent_id":N2_AGENT,
                    "scope_ref":"scope-integration-1", "role_binding_ref":public_id,
                    "objective":"Unavailable role version must not be delegated",
                    "evidence_bundle_id":EV_AVAIL.to_string(), "mission_revision":1
                }),
            ))
            .await;
        assert_eq!(
            expect_remote_error(refused).code,
            ErrorCode::ContractViolation
        );
    }
    let after: i64 = open_ro(daemon.data_root())
        .query_row("SELECT COUNT(*) FROM agents", [], |row| row.get(0))
        .unwrap();
    assert_eq!(before, after);
    drop(operator);
    daemon.shutdown().await;
}

// T-F004-001 / REQ-ORCH-001: authenticated human bootstrap is a dormant identity.
#[tokio::test]
async fn t_v2_agent_bootstrap_is_human_scoped_idempotent_and_dormant() {
    let daemon = AuditDaemon::start().await;
    let mut operator = daemon.connect(ClientKind::Gui, "audit-observer").await;
    let mut actor = daemon.connect(ClientKind::Cli, "agent-n2").await;
    let mut scoped = daemon.connect(ClientKind::Tui, "tui-scoped-a").await;
    let target = AgentId::from_u128(0x72b0_9850);
    let digest = Sha256Digest::from_bytes(b"binding-root-1");
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest.as_raw_bytes()[..16]);
    let payload = json!({
        "mode":"bootstrap_project_leader","level":"N+2",
        "role_binding_ref":Uuid::from_bytes(bytes),
        "objective":"Coordinate this project's bounded work with the operator"
    });
    let count_before:(i64,i64)=open_ro(daemon.data_root()).query_row(
        "SELECT (SELECT COUNT(*) FROM invocations),(SELECT COUNT(*) FROM capacity_reservations)",
        [], |row|Ok((row.get(0)?,row.get(1)?))
    ).unwrap();
    let forbidden = actor
        .send_command(&daemon.cmd(
            "CreateAgent",
            Some(PROJECT_A),
            target.as_uuid(),
            0,
            payload.clone(),
        ))
        .await;
    assert_eq!(
        expect_remote_error(forbidden).code,
        ErrorCode::CapabilityDenied
    );
    let out_of_scope = scoped
        .send_command(&daemon.cmd(
            "CreateAgent",
            Some(PROJECT_B),
            target.as_uuid(),
            0,
            payload.clone(),
        ))
        .await;
    assert!(matches!(
        expect_remote_error(out_of_scope).code,
        ErrorCode::NotFoundOrHidden | ErrorCode::ScopeDenied
    ));
    let mut command = daemon.cmd("CreateAgent", Some(PROJECT_A), target.as_uuid(), 0, payload);
    let receipt = operator.send_command(&command).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Completed);
    command.request_id = RequestId::from_u128(daemon.next_id());
    assert_eq!(
        operator.send_command(&command).await.unwrap().receipt_id,
        receipt.receipt_id
    );
    let agent: Value = decode_query(
        operator
            .query(&daemon.query("GetAgent", Some(PROJECT_A), json!({"agent_id":target})))
            .await
            .unwrap(),
    );
    assert_eq!(
        agent.get("level").expect("projection contains level"),
        "N+2"
    );
    assert_eq!(
        agent.get("state").expect("projection contains state"),
        "dormant"
    );
    assert_eq!(
        agent
            .get("role_version_id")
            .expect("projection contains role_version_id")
            .as_str()
            .expect("role_version_id is a string"),
        Uuid::from_bytes(bytes).to_string()
    );
    assert!(
        agent
            .get("organization_parent_id")
            .expect("projection contains organization_parent_id")
            .is_null()
    );
    assert!(
        agent
            .get("session_id")
            .expect("projection contains session_id")
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    let count_after:(i64,i64)=open_ro(daemon.data_root()).query_row(
        "SELECT (SELECT COUNT(*) FROM invocations),(SELECT COUNT(*) FROM capacity_reservations)",
        [], |row|Ok((row.get(0)?,row.get(1)?))
    ).unwrap();
    assert_eq!(count_before, count_after);
    drop((operator, actor, scoped));
    daemon.shutdown().await;
}

// T-F017-007 / REQ-SEC-008: agent and governance revisions are independent authorities.
#[tokio::test]
async fn t_v2_agent_governance_roundtrip_has_exact_scope_and_revision() {
    let daemon = AuditDaemon::start().await;
    let mut operator = daemon.connect(ClientKind::Gui, "audit-observer").await;
    let initial: Value = decode_query(
        operator
            .query(&daemon.query("GetAgent", Some(PROJECT_A), json!({"agent_id":N1_AGENT})))
            .await
            .unwrap(),
    );
    assert_eq!(
        initial
            .get("governance")
            .expect("projection contains governance")
            .get("status")
            .expect("governance contains status"),
        "active"
    );
    assert_eq!(
        initial
            .get("governance")
            .expect("projection contains governance")
            .get("revision")
            .expect("governance contains revision"),
        0
    );
    assert_eq!(
        initial
            .get("governance")
            .expect("projection contains governance")
            .get("scope_id")
            .expect("governance contains scope_id")
            .as_str()
            .expect("scope_id is a string"),
        PROJECT_A.to_string()
    );
    let mut agent_caller = daemon.connect(ClientKind::Cli, "agent-n2").await;
    for operation in ["SuspendSubject", "ResumeSubject", "RevokeSubject"] {
        let denied=agent_caller.send_command(&daemon.cmd(operation,Some(PROJECT_A),N1_AGENT.as_uuid(),0,json!({
            "subject_kind":"agent","subject_id":N1_AGENT,"scope_kind":"project",
            "scope_id":PROJECT_A,"reason":"An agent cannot promote itself to policy administrator"
        }))).await;
        assert_eq!(
            expect_remote_error(denied).code,
            ErrorCode::CapabilityDenied
        );
    }
    drop(agent_caller);
    for (revision, operation, status) in [
        (0, "SuspendSubject", "suspended"),
        (1, "ResumeSubject", "active"),
        (2, "RevokeSubject", "revoked"),
    ] {
        operator
            .send_command(&daemon.cmd(
                operation,
                Some(PROJECT_A),
                N1_AGENT.as_uuid(),
                revision,
                json!({
                    "subject_kind":"agent","subject_id":N1_AGENT,"scope_kind":"project",
                    "scope_id":PROJECT_A,"reason":format!("Explicit operator {operation}")
                }),
            ))
            .await
            .unwrap();
        let current: Value = decode_query(
            operator
                .query(&daemon.query("GetAgent", Some(PROJECT_A), json!({"agent_id":N1_AGENT})))
                .await
                .unwrap(),
        );
        assert_eq!(
            current
                .get("revision")
                .expect("projection contains revision"),
            initial
                .get("revision")
                .expect("projection contains revision")
        );
        assert_eq!(
            current
                .get("governance")
                .expect("projection contains governance")
                .get("status")
                .expect("governance contains status"),
            status
        );
        assert_eq!(
            current
                .get("governance")
                .expect("projection contains governance")
                .get("revision")
                .expect("governance contains revision"),
            revision + 1
        );
        let listed: Value = decode_query(
            operator
                .query(&daemon.query("ListAgents", Some(PROJECT_A), json!({"page_size":50})))
                .await
                .unwrap(),
        );
        let item = listed
            .get("items")
            .expect("projection contains items")
            .as_array()
            .unwrap()
            .iter()
            .find(|item| {
                item.get("agent_id")
                    .expect("projection contains agent_id")
                    .as_str()
                    .expect("agent_id is a string")
                    == N1_AGENT.to_string()
            })
            .unwrap();
        assert_eq!(
            item.get("governance")
                .expect("projection contains governance"),
            current
                .get("governance")
                .expect("projection contains governance")
        );
    }
    let revoked_resume = operator
        .send_command(&daemon.cmd(
            "ResumeSubject",
            Some(PROJECT_A),
            N1_AGENT.as_uuid(),
            3,
            json!({
                "subject_kind":"agent","subject_id":N1_AGENT,"scope_kind":"project",
                "scope_id":PROJECT_A,"reason":"A permanent revocation must remain permanent"
            }),
        ))
        .await;
    assert_eq!(
        expect_remote_error(revoked_resume).reason_code,
        Some(ReasonCode::SubjectRevoked)
    );
    drop(operator);
    daemon.shutdown().await;
}

// T-F004-003 / REQ-ORCH-003: an explicit operator decision retains its own provenance.
#[tokio::test]
async fn t_v2_operator_delegation_is_authentic_scoped_and_not_leader_evidence() {
    let daemon = AuditDaemon::start().await;
    let mut operator = daemon.connect(ClientKind::Gui, "audit-observer").await;
    let mut leader = daemon.connect(ClientKind::Cli, "agent-n2").await;
    let target = AgentId::from_u128(0x72b0_9870);
    let digest = Sha256Digest::from_bytes(b"binding-leader-1");
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest.as_raw_bytes()[..16]);
    let payload = json!({
        "mode":"operator_delegation","level":"N+1","organization_parent_id":N2_AGENT,
        "mission_id":MISSION_AGENT_OWNED,"mission_revision":1,"owner_agent_id":N2_AGENT,
        "scope_ref":"scope-integration-1","role_binding_ref":Uuid::from_bytes(bytes),
        "objective":"Operator appoints this mission coordinator explicitly"
    });
    let spoof = leader
        .send_command(&daemon.cmd(
            "CreateAgent",
            Some(PROJECT_A),
            target.as_uuid(),
            0,
            payload.clone(),
        ))
        .await;
    assert_eq!(expect_remote_error(spoof).code, ErrorCode::CapabilityDenied);
    let mut stale = payload.clone();
    *stale
        .get_mut("mission_revision")
        .expect("payload contains mission_revision") = json!(99);
    assert_eq!(
        expect_remote_error(
            operator
                .send_command(&daemon.cmd(
                    "CreateAgent",
                    Some(PROJECT_A),
                    target.as_uuid(),
                    0,
                    stale
                ))
                .await
        )
        .code,
        ErrorCode::RevisionConflict
    );
    let mut forged = payload.clone();
    forged
        .as_object_mut()
        .expect("operator payload is an object")
        .insert("evidence_bundle_id".to_owned(), json!(EV_AVAIL));
    assert_eq!(
        expect_remote_error(
            operator
                .send_command(&daemon.cmd(
                    "CreateAgent",
                    Some(PROJECT_A),
                    target.as_uuid(),
                    0,
                    forged
                ))
                .await
        )
        .code,
        ErrorCode::InvalidArgument
    );
    let mut scoped = daemon.connect(ClientKind::Tui, "tui-scoped-a").await;
    assert!(matches!(
        expect_remote_error(
            scoped
                .send_command(&daemon.cmd(
                    "CreateAgent",
                    Some(PROJECT_B),
                    target.as_uuid(),
                    0,
                    payload.clone()
                ))
                .await
        )
        .code,
        ErrorCode::NotFoundOrHidden | ErrorCode::ScopeDenied
    ));
    let mut wrong_level = payload.clone();
    *wrong_level
        .get_mut("level")
        .expect("payload contains level") = json!("N");
    assert_eq!(
        expect_remote_error(
            operator
                .send_command(&daemon.cmd(
                    "CreateAgent",
                    Some(PROJECT_A),
                    target.as_uuid(),
                    0,
                    wrong_level
                ))
                .await
        )
        .code,
        ErrorCode::ContractViolation
    );
    let mut forged_null = payload.clone();
    forged_null
        .as_object_mut()
        .expect("operator payload is an object")
        .insert("evidence_bundle_id".to_owned(), Value::Null);
    assert_eq!(
        expect_remote_error(
            operator
                .send_command(&daemon.cmd(
                    "CreateAgent",
                    Some(PROJECT_A),
                    target.as_uuid(),
                    0,
                    forged_null
                ))
                .await
        )
        .code,
        ErrorCode::InvalidArgument
    );
    let count_before:(i64,i64)=open_ro(daemon.data_root()).query_row(
        "SELECT (SELECT COUNT(*) FROM invocations),(SELECT COUNT(*) FROM capacity_reservations)",
        [], |row|Ok((row.get(0)?,row.get(1)?))
    ).unwrap();
    let mut command = daemon.cmd("CreateAgent", Some(PROJECT_A), target.as_uuid(), 0, payload);
    let receipt = operator.send_command(&command).await.unwrap();
    command.request_id = RequestId::from_u128(daemon.next_id());
    assert_eq!(
        operator.send_command(&command).await.unwrap().receipt_id,
        receipt.receipt_id
    );
    let agent: Value = decode_query(
        operator
            .query(&daemon.query("GetAgent", Some(PROJECT_A), json!({"agent_id":target})))
            .await
            .unwrap(),
    );
    assert_eq!(
        agent
            .get("role_version_id")
            .expect("projection contains role_version_id")
            .as_str()
            .expect("role_version_id is a string"),
        Uuid::from_bytes(bytes).to_string()
    );
    let count_after:(i64,i64)=open_ro(daemon.data_root()).query_row(
        "SELECT (SELECT COUNT(*) FROM invocations),(SELECT COUNT(*) FROM capacity_reservations)",
        [], |row|Ok((row.get(0)?,row.get(1)?))
    ).unwrap();
    assert_eq!(count_before, count_after);
    let (source, evidence): (String, Option<String>) = open_ro(daemon.data_root())
        .query_row(
            "SELECT json_extract(payload_json,'$.decision_source'),evidence_bundle_id
           FROM domain_decisions WHERE command_receipt_id=(
             SELECT receipt_id FROM command_receipts WHERE command_id=?1)",
            [command.command_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(source, "human_operator");
    assert!(evidence.is_none());
    drop((operator, leader, scoped));
    daemon.shutdown().await;
}

// FUN-011 / T-F004-001 / T-F004-002 / REQ-ORCH-001 / REQ-ORCH-002
#[tokio::test]
async fn fun_011_direct_n2_delegation_creates_dormant_agent_and_enforces_atomic_hierarchy() {
    let mut daemon = AuditDaemon::start().await;
    let mut n2_client = daemon.connect(ClientKind::Cli, "agent-n2").await;
    let mut n1_client = daemon.connect(ClientKind::Cli, "agent-n1").await;
    let mut n0_client = daemon.connect(ClientKind::Cli, "agent-n0").await;
    let mut observer_client = daemon.connect(ClientKind::Gui, "audit-observer").await;
    let mut scoped_client = daemon.connect(ClientKind::Tui, "tui-scoped-a").await;

    let delegated_n_id = AgentId::from_u128(0x72b0_9001);
    let delegated_lead_id = AgentId::from_u128(0x72b0_9002);

    // 1. Positive case: N+2 delegates a specialized N agent directly on MISSION_AGENT_OWNED.
    let mut create_cmd = daemon.cmd(
        "CreateAgent",
        Some(PROJECT_A),
        delegated_n_id.as_uuid(),
        0,
        json!({
            "level": "N",
            "organization_parent_id": N2_AGENT,
            "mission_id": MISSION_AGENT_OWNED,
            "owner_agent_id": N2_AGENT,
            "scope_ref": "scope-integration-1",
            "role_binding_ref": "binding-integrator-1",
            "objective": "Intégrer les deux commits identifiés et rapporter les conflits observés",
            "evidence_bundle_id": EV_AVAIL.to_string(),
            "mission_revision": 1
        }),
    );
    let receipt = n2_client.send_command(&create_cmd).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(receipt.new_revision, Revision::new(1));
    assert!(
        receipt
            .result_ref
            .as_deref()
            .is_some_and(|r| r.starts_with("mission-assignment:")),
        "unexpected CreateAgent result_ref: {:?}",
        receipt.result_ref
    );

    // Exact replay (same command_id, new request_id) yields identical receipt; tampering triggers IdempotencyConflict.
    create_cmd.request_id = RequestId::from_u128(daemon.next_id());
    let replay_receipt = n2_client.send_command(&create_cmd).await.unwrap();
    assert_eq!(replay_receipt.receipt_id, receipt.receipt_id);

    let mut tampered = create_cmd.clone();
    tampered.request_id = RequestId::from_u128(daemon.next_id());
    tampered.payload.insert(
        "objective".to_owned(),
        Value::String("Tampered objective".to_owned()),
    );
    let tamper_err = expect_remote_error(n2_client.send_command(&tampered).await);
    assert_eq!(tamper_err.code, ErrorCode::IdempotencyConflict);

    // Second independent client inspects the new dormant agent, open session, assignment & decision record.
    let agent_view = observer_client
        .query(&daemon.query(
            "GetAgent",
            Some(PROJECT_A),
            json!({ "agent_id": delegated_n_id }),
        ))
        .await
        .unwrap()
        .result;
    assert_eq!(agent_view.get("agent_id"), Some(&json!(delegated_n_id)));
    assert_eq!(agent_view.get("level"), Some(&json!("N")));
    assert_eq!(agent_view.get("state"), Some(&json!("dormant")));
    assert_eq!(
        agent_view.get("organization_parent_id"),
        Some(&json!(N2_AGENT))
    );
    assert_eq!(
        agent_view.get("created_by_agent_id"),
        Some(&json!(N2_AGENT))
    );
    assert!(
        agent_view
            .get("session_id")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty()),
        "delegated dormant agent must have an open session: {agent_view}"
    );

    let list_agents: ListAgentsResponse = decode_query(
        scoped_client
            .query(&daemon.query("ListAgents", Some(PROJECT_A), json!({ "page_size": 50 })))
            .await
            .unwrap(),
    );
    assert!(
        list_agents
            .items
            .iter()
            .any(|a| a.agent_id == delegated_n_id && a.state == AgentState::Dormant)
    );

    {
        let conn = open_ro(daemon.data_root());
        let (role_version_id, scope_id, state): (String, String, String) = conn
            .query_row(
                "SELECT role_version_id, scope_id, state FROM mission_assignments
                  WHERE mission_id = ?1 AND agent_id = ?2 AND state = 'active'",
                params![MISSION_AGENT_OWNED.to_string(), delegated_n_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(role_version_id, "binding-integrator-1");
        assert_eq!(scope_id, "scope-integration-1");
        assert_eq!(state, "active");
    }

    let decisions: ListDecisionsResponse = decode_query(
        observer_client
            .query(&daemon.query(
                "ListDecisions",
                Some(PROJECT_A),
                json!({ "subject_kind": "mission", "subject_id": MISSION_AGENT_OWNED.to_string() }),
            ))
            .await
            .unwrap(),
    );
    assert!(decisions.items.iter().any(|d| {
        d.verdict == "delegate_agent"
            && d.evidence_bundle_id.as_deref() == Some(EV_AVAIL.to_string().as_str())
    }));

    // Also N+2 creates N+1 on MISSION_HUMAN_NO_OWNER cleanly (dormant N+1 under N+2).
    let n1_receipt = n2_client
        .send_command(&daemon.cmd(
            "CreateAgent",
            Some(PROJECT_A),
            delegated_lead_id.as_uuid(),
            0,
            json!({
                "level": "N+1",
                "organization_parent_id": N2_AGENT,
                "mission_id": MISSION_HUMAN_NO_OWNER,
                "owner_agent_id": N2_AGENT,
                "scope_ref": "scope-lead-1",
                "role_binding_ref": "binding-leader-1",
                "objective": "Piloter la mission spécialisée",
                "evidence_bundle_id": EV_AVAIL.to_string(),
                "mission_revision": 1
            }),
        ))
        .await
        .unwrap();
    assert_eq!(n1_receipt.state, ReceiptState::Completed);

    // Snapshot tree counts and revisions BEFORE negative refusal barrage.
    let (agent_count_before, mission_rev_before) = {
        let conn = open_ro(daemon.data_root());
        let agents_cnt: i64 = conn
            .query_row("SELECT COUNT(*) FROM agents", [], |r| r.get(0))
            .unwrap();
        let mission_rev: i64 = conn
            .query_row(
                "SELECT revision FROM missions WHERE mission_id = ?1",
                [MISSION_AGENT_OWNED.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        (agents_cnt, mission_rev)
    };

    // Negative 1: 4th level (`N+3` or creating `N` under `N0_EXISTING`) MUST be refused.
    let err_fourth_level = expect_remote_error(
        n2_client
            .send_command(&daemon.cmd(
                "CreateAgent",
                Some(PROJECT_A),
                AgentId::from_u128(0x72b0_9101).as_uuid(),
                0,
                json!({
                    "level": "N",
                    "organization_parent_id": N0_EXISTING,
                    "mission_id": MISSION_AGENT_OWNED,
                    "owner_agent_id": N2_AGENT,
                    "scope_ref": "scope-integration-1",
                    "role_binding_ref": "binding-integrator-1",
                    "objective": "Création interdite au 4e niveau",
                    "evidence_bundle_id": EV_AVAIL.to_string(),
                    "mission_revision": 1
                }),
            ))
            .await,
    );

    // Negative 2: Self-cycle (`organization_parent_id == aggregate_id`) MUST be refused with DependencyCycle.
    let cyclic_id = AgentId::from_u128(0x72b0_9102);
    let err_cycle = expect_remote_error(
        n2_client
            .send_command(&daemon.cmd(
                "CreateAgent",
                Some(PROJECT_A),
                cyclic_id.as_uuid(),
                0,
                json!({
                    "level": "N",
                    "organization_parent_id": cyclic_id,
                    "mission_id": MISSION_AGENT_OWNED,
                    "owner_agent_id": N2_AGENT,
                    "scope_ref": "scope-integration-1",
                    "role_binding_ref": "binding-integrator-1",
                    "objective": "Auto-cycle organisationnel interdit",
                    "evidence_bundle_id": EV_AVAIL.to_string(),
                    "mission_revision": 1
                }),
            ))
            .await,
    );
    assert_eq!(err_cycle.reason_code, Some(ReasonCode::DependencyCycle));

    // Negative 3: Second conflicting effective owner on MISSION_AGENT_OWNED (already owned by N2_AGENT) MUST be refused.
    let err_wrong_owner = expect_remote_error(
        n2_client
            .send_command(&daemon.cmd(
                "CreateAgent",
                Some(PROJECT_A),
                AgentId::from_u128(0x72b0_9103).as_uuid(),
                0,
                json!({
                    "level": "N",
                    "organization_parent_id": N1_OTHER,
                    "mission_id": MISSION_AGENT_OWNED,
                    "owner_agent_id": N1_OTHER,
                    "scope_ref": "scope-integration-1",
                    "role_binding_ref": "binding-integrator-1",
                    "objective": "Double owner effectif interdit",
                    "evidence_bundle_id": EV_AVAIL.to_string(),
                    "mission_revision": 1
                }),
            ))
            .await,
    );
    assert_ne!(err_cycle.reason_code, err_fourth_level.reason_code);
    assert_ne!(err_cycle.message, err_wrong_owner.message);
    assert_ne!(err_fourth_level.message, err_wrong_owner.message);

    // Negative 4: Stale OR missing mission_revision MUST fail properly.
    let err_stale_rev = expect_remote_error(
        n2_client
            .send_command(&daemon.cmd(
                "CreateAgent",
                Some(PROJECT_A),
                AgentId::from_u128(0x72b0_9104).as_uuid(),
                0,
                json!({
                    "level": "N",
                    "organization_parent_id": N2_AGENT,
                    "mission_id": MISSION_AGENT_OWNED,
                    "owner_agent_id": N2_AGENT,
                    "scope_ref": "scope-integration-1",
                    "role_binding_ref": "binding-integrator-1",
                    "objective": "Révision mission périmée",
                    "evidence_bundle_id": EV_AVAIL.to_string(),
                    "mission_revision": 99
                }),
            ))
            .await,
    );
    assert_eq!(err_stale_rev.code, ErrorCode::RevisionConflict);

    let err_missing_mission_rev = expect_remote_error(
        n2_client
            .send_command(&daemon.cmd(
                "CreateAgent",
                Some(PROJECT_A),
                AgentId::from_u128(0x72b0_910e).as_uuid(),
                0,
                json!({
                    "level": "N",
                    "organization_parent_id": N2_AGENT,
                    "mission_id": MISSION_AGENT_OWNED,
                    "owner_agent_id": N2_AGENT,
                    "scope_ref": "scope-integration-1",
                    "role_binding_ref": "binding-integrator-1",
                    "objective": "mission_revision manquante",
                    "evidence_bundle_id": EV_AVAIL.to_string()
                }),
            ))
            .await,
    );
    assert_eq!(err_missing_mission_rev.code, ErrorCode::InvalidArgument);

    // Negative 5: N-level and N+1-level callers CANNOT delegate or create agents directly (`N+2` required).
    let err_n0_caller = expect_remote_error(
        n0_client
            .send_command(&daemon.cmd(
                "CreateAgent",
                Some(PROJECT_A),
                AgentId::from_u128(0x72b0_9105).as_uuid(),
                0,
                json!({
                    "level": "N",
                    "organization_parent_id": N1_AGENT,
                    "mission_id": MISSION_AGENT_OWNED,
                    "owner_agent_id": N2_AGENT,
                    "scope_ref": "scope-integration-1",
                    "role_binding_ref": "binding-integrator-1",
                    "objective": "Un agent N ne crée jamais d'agent",
                    "evidence_bundle_id": EV_AVAIL.to_string(),
                    "mission_revision": 1
                }),
            ))
            .await,
    );
    assert_eq!(err_n0_caller.code, ErrorCode::CapabilityDenied);

    let err_n1_caller = expect_remote_error(
        n1_client
            .send_command(&daemon.cmd(
                "CreateAgent",
                Some(PROJECT_A),
                AgentId::from_u128(0x72b0_910f).as_uuid(),
                0,
                json!({
                    "level": "N",
                    "organization_parent_id": N1_AGENT,
                    "mission_id": MISSION_AGENT_OWNED,
                    "owner_agent_id": N2_AGENT,
                    "scope_ref": "scope-integration-1",
                    "role_binding_ref": "binding-integrator-1",
                    "objective": "Un agent N+1 ne crée pas d'agent en délégation N+2",
                    "evidence_bundle_id": EV_AVAIL.to_string(),
                    "mission_revision": 1
                }),
            ))
            .await,
    );
    assert_eq!(err_n1_caller.code, ErrorCode::CapabilityDenied);

    // Negative 6: Missing required fields MUST prevent creation.
    let err_missing_obj = expect_remote_error(
        n2_client
            .send_command(&daemon.cmd(
                "CreateAgent",
                Some(PROJECT_A),
                AgentId::from_u128(0x72b0_9106).as_uuid(),
                0,
                json!({
                    "level": "N",
                    "organization_parent_id": N2_AGENT,
                    "mission_id": MISSION_AGENT_OWNED,
                    "owner_agent_id": N2_AGENT,
                    "scope_ref": "scope-integration-1",
                    "role_binding_ref": "binding-integrator-1",
                    "evidence_bundle_id": EV_AVAIL.to_string(),
                    "mission_revision": 1
                }),
            ))
            .await,
    );
    assert_eq!(err_missing_obj.code, ErrorCode::InvalidArgument);

    // Negative 7: Unavailable, foreign-project, claim-only, and CAS-corrupted evidence MUST be refused.
    let err_unavail_ev = expect_remote_error(
        n2_client
            .send_command(&daemon.cmd(
                "CreateAgent",
                Some(PROJECT_A),
                AgentId::from_u128(0x72b0_9107).as_uuid(),
                0,
                json!({
                    "level": "N",
                    "organization_parent_id": N2_AGENT,
                    "mission_id": MISSION_AGENT_OWNED,
                    "owner_agent_id": N2_AGENT,
                    "scope_ref": "scope-integration-1",
                    "role_binding_ref": "binding-integrator-1",
                    "objective": "Bundle indisponible",
                    "evidence_bundle_id": EV_UNAVAIL.to_string(),
                    "mission_revision": 1
                }),
            ))
            .await,
    );
    assert_eq!(err_unavail_ev.code, ErrorCode::ContractViolation);

    let err_foreign_ev = expect_remote_error(
        n2_client
            .send_command(&daemon.cmd(
                "CreateAgent",
                Some(PROJECT_A),
                AgentId::from_u128(0x72b0_9108).as_uuid(),
                0,
                json!({
                    "level": "N",
                    "organization_parent_id": N2_AGENT,
                    "mission_id": MISSION_AGENT_OWNED,
                    "owner_agent_id": N2_AGENT,
                    "scope_ref": "scope-integration-1",
                    "role_binding_ref": "binding-integrator-1",
                    "objective": "Bundle projet B interdit",
                    "evidence_bundle_id": EV_FOREIGN.to_string(),
                    "mission_revision": 1
                }),
            ))
            .await,
    );
    assert_eq!(err_foreign_ev.code, ErrorCode::NotFoundOrHidden);

    let err_claim_ev = expect_remote_error(
        n2_client
            .send_command(&daemon.cmd(
                "CreateAgent",
                Some(PROJECT_A),
                AgentId::from_u128(0x72b0_9109).as_uuid(),
                0,
                json!({
                    "level": "N",
                    "organization_parent_id": N2_AGENT,
                    "mission_id": MISSION_AGENT_OWNED,
                    "owner_agent_id": N2_AGENT,
                    "scope_ref": "scope-integration-1",
                    "role_binding_ref": "binding-integrator-1",
                    "objective": "Simple claim insuffisant",
                    "evidence_bundle_id": EV_CLAIM.to_string(),
                    "mission_revision": 1
                }),
            ))
            .await,
    );
    assert_eq!(err_claim_ev.code, ErrorCode::ContractViolation);
    assert_eq!(
        err_claim_ev.reason_code,
        Some(ReasonCode::EvidenceUnavailable)
    );

    let err_corrupt_ev = expect_remote_error(
        n2_client
            .send_command(&daemon.cmd(
                "CreateAgent",
                Some(PROJECT_A),
                AgentId::from_u128(0x72b0_910a).as_uuid(),
                0,
                json!({
                    "level": "N",
                    "organization_parent_id": N2_AGENT,
                    "mission_id": MISSION_AGENT_OWNED,
                    "owner_agent_id": N2_AGENT,
                    "scope_ref": "scope-integration-1",
                    "role_binding_ref": "binding-integrator-1",
                    "objective": "Octets CAS altérés",
                    "evidence_bundle_id": EV_CORRUPT.to_string(),
                    "mission_revision": 1
                }),
            ))
            .await,
    );
    assert_eq!(err_corrupt_ev.code, ErrorCode::ContractViolation);
    assert_eq!(
        err_corrupt_ev.reason_code,
        Some(ReasonCode::EvidenceUnavailable)
    );

    // Negative 8: Bogus or revoked role_binding_ref and invalid scope_ref MUST be refused.
    let err_bad_role = expect_remote_error(
        n2_client
            .send_command(&daemon.cmd(
                "CreateAgent",
                Some(PROJECT_A),
                AgentId::from_u128(0x72b0_910b).as_uuid(),
                0,
                json!({
                    "level": "N",
                    "organization_parent_id": N2_AGENT,
                    "mission_id": MISSION_AGENT_OWNED,
                    "owner_agent_id": N2_AGENT,
                    "scope_ref": "scope-integration-1",
                    "role_binding_ref": "binding-revoked-1",
                    "objective": "Rôle révoqué refusé",
                    "evidence_bundle_id": EV_AVAIL.to_string(),
                    "mission_revision": 1
                }),
            ))
            .await,
    );
    assert_eq!(err_bad_role.code, ErrorCode::ContractViolation);

    let err_bad_scope = expect_remote_error(
        n2_client
            .send_command(&daemon.cmd(
                "CreateAgent",
                Some(PROJECT_A),
                AgentId::from_u128(0x72b0_910c).as_uuid(),
                0,
                json!({
                    "level": "N",
                    "organization_parent_id": N2_AGENT,
                    "mission_id": MISSION_AGENT_OWNED,
                    "owner_agent_id": N2_AGENT,
                    "scope_ref": "scope-nonexistent-999",
                    "role_binding_ref": "binding-integrator-1",
                    "objective": "Scope inconnu refusé",
                    "evidence_bundle_id": EV_AVAIL.to_string(),
                    "mission_revision": 1
                }),
            ))
            .await,
    );
    assert_eq!(err_bad_scope.code, ErrorCode::ContractViolation);

    // Negative 9: Detached owner outside lineage MUST be refused cleanly.
    let err_detached_owner = expect_remote_error(
        n2_client
            .send_command(&daemon.cmd(
                "CreateAgent",
                Some(PROJECT_A),
                AgentId::from_u128(0x72b0_910d).as_uuid(),
                0,
                json!({
                    "level": "N",
                    "organization_parent_id": N2_AGENT,
                    "mission_id": MISSION_HUMAN_UNASSIGNED,
                    "owner_agent_id": N1_OTHER,
                    "scope_ref": "scope-integration-1",
                    "role_binding_ref": "binding-integrator-1",
                    "objective": "Owner hors lignée refusé",
                    "evidence_bundle_id": EV_AVAIL.to_string(),
                    "mission_revision": 1
                }),
            ))
            .await,
    );
    assert_eq!(err_detached_owner.code, ErrorCode::CapabilityDenied);

    // Verify ZERO mutation on tree or revisions after all refusals!
    {
        let conn = open_ro(daemon.data_root());
        let agents_cnt: i64 = conn
            .query_row("SELECT COUNT(*) FROM agents", [], |r| r.get(0))
            .unwrap();
        let mission_rev: i64 = conn
            .query_row(
                "SELECT revision FROM missions WHERE mission_id = ?1",
                [MISSION_AGENT_OWNED.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(agents_cnt, agent_count_before);
        assert_eq!(mission_rev, mission_rev_before);
    }

    // Negative 10: SubjectKind::Agent suspension check on organization_parent_id (`N1_OTHER`) MUST block delegation.
    drop((
        n2_client,
        n1_client,
        n0_client,
        observer_client,
        scoped_client,
    ));
    daemon = daemon
        .restart_with_store_mutation(|store| {
            store
                .execute_in_writer_tx(WriteCriticality::Normal, |tx, now| {
                    let ts = now.as_i64();
                    tx.execute(
                        "INSERT INTO subject_suspensions(
                            suspension_id, subject_kind, subject_id, scope_kind, scope_id,
                            status, reason, guard_propagation_state, acted_by_actor,
                            revision, created_at_ms, updated_at_ms
                         ) VALUES(?1, 'agent', ?2, 'project', ?3, 'suspended', 'Audit suspension parent', 'local_only', 'system:harness', 1, ?4, ?4)",
                        params![
                            Uuid::from_u128(0x72b0_f501).to_string(),
                            N1_OTHER.to_string(),
                            PROJECT_A.to_string(),
                            ts,
                        ],
                    )?;
                    Ok(())
                })
                .unwrap();
        })
        .await;
    let mut n2_after_susp = daemon.connect(ClientKind::Cli, "agent-n2").await;
    let err_suspended_parent = expect_remote_error(
        n2_after_susp
            .send_command(&daemon.cmd(
                "CreateAgent",
                Some(PROJECT_A),
                AgentId::from_u128(0x72b0_9110).as_uuid(),
                0,
                json!({
                    "level": "N",
                    "organization_parent_id": N1_OTHER,
                    "mission_id": MISSION_AGENT_OWNED,
                    "owner_agent_id": N2_AGENT,
                    "scope_ref": "scope-integration-1",
                    "role_binding_ref": "binding-integrator-1",
                    "objective": "Parent suspendu refusé",
                    "evidence_bundle_id": EV_AVAIL.to_string(),
                    "mission_revision": 1
                }),
            ))
            .await,
    );
    assert_eq!(err_suspended_parent.code, ErrorCode::CapabilityDenied);
    assert_eq!(
        err_suspended_parent.reason_code,
        Some(ReasonCode::SubjectSuspended)
    );

    drop(n2_after_susp);
    daemon.shutdown().await;
}

struct LiveWakeupTurnSpec<'a> {
    worker_log: &'a Path,
    conv_id: Uuid,
    recipient: AgentId,
    expected_worker_count: usize,
    verify_redelivery: bool,
}

async fn send_wakeup_turn_and_wait_live_settlement(
    daemon: &AuditDaemon,
    admin: &mut UnleashClient,
    rev_cursor: &mut u64,
    spec: LiveWakeupTurnSpec<'_>,
) -> InvocationId {
    let mut msg_cmd = daemon.cmd(
        "SendHumanMessage",
        Some(PROJECT_A),
        spec.conv_id,
        *rev_cursor,
        json!({
            "conversation_id": spec.conv_id.to_string(),
            "mission_id": MISSION_HUMAN_LEADER_N1,
            "recipient_agent_id": spec.recipient,
            "audience": "direct",
            "body": format!("Manager turn rev {}", *rev_cursor)
        }),
    );
    let rec = admin.send_command(&msg_cmd).await.unwrap();
    *rev_cursor += 1;

    if spec.verify_redelivery {
        msg_cmd.request_id = RequestId::from_u128(daemon.next_id());
        let replay = admin.send_command(&msg_cmd).await.unwrap();
        assert_eq!(replay.receipt_id, rec.receipt_id);
    }

    let msg_id = rec
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("message:")
        .unwrap()
        .to_owned();

    let msg_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut found_inv: Option<InvocationId> = None;
    while tokio::time::Instant::now() < msg_deadline {
        let msg: ConversationMessageProjection = decode_query(
            admin
                .query(&daemon.query(
                    "GetMessage",
                    Some(PROJECT_A),
                    json!({ "message_id": msg_id }),
                ))
                .await
                .unwrap(),
        );
        if let Some(inv) = msg.scheduled_invocation_id {
            found_inv = Some(inv);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let Some(inv) = found_inv else {
        panic!("SendHumanMessage + scheduler_wakeup must link scheduled_invocation_id");
    };

    let settle_deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut inv_completed = false;
    while tokio::time::Instant::now() < settle_deadline {
        let inv_proj = admin
            .query(&daemon.query(
                "GetInvocation",
                Some(PROJECT_A),
                json!({ "invocation_id": inv }),
            ))
            .await
            .unwrap()
            .result;
        if inv_proj.get("state").and_then(Value::as_str) == Some("completed") {
            inv_completed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        inv_completed,
        "live control wakeup invocation {inv} must settle to 'completed' without daemon restart"
    );

    let w_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < w_deadline {
        if let Ok(raw) = std::fs::read_to_string(spec.worker_log)
            && raw.lines().count() >= spec.expected_worker_count
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let count = std::fs::read_to_string(spec.worker_log)
        .unwrap()
        .lines()
        .count();
    let expected = spec.expected_worker_count;
    assert!(count >= expected, "worker_starts must reach {expected}");
    inv
}

// FUN-012 / T-F004-006 / ADR-12 / INV-012
#[tokio::test]
async fn fun_012_eight_turn_no_progress_bound_stalls_on_ninth_and_survives_restart() {
    let script_dir = local_test_dir("w2b-ctrl-worker").unwrap();
    let worker_script = script_dir.path().join("ctrl_worker.py");
    let worker_log = script_dir.path().join("worker_starts.log");
    write_control_worker_script(&worker_script, &worker_log);
    let _pid_guard = PidCleanupGuard {
        marker_file: worker_log.clone(),
    };

    let daemon = AuditDaemon::start().await;
    let conv_id = Uuid::from_u128(0x72b0_c001);
    let mut rev_cursor = 0_u64;

    assert!(
        daemon
            .daemon
            .as_ref()
            .unwrap()
            .select_packaged_worker(worker_script.clone())
    );
    let mut admin = daemon.connect(ClientKind::Cli, "audit-cli").await;

    // 8 live alternating (N+1, N+2) turns settled exclusively by the running daemon (no restart!).
    for idx in 0_usize..8_usize {
        let recipient = if idx % 2 == 0 { N1_AGENT } else { N2_AGENT };
        let _inv = send_wakeup_turn_and_wait_live_settlement(
            &daemon,
            &mut admin,
            &mut rev_cursor,
            LiveWakeupTurnSpec {
                worker_log: &worker_log,
                conv_id,
                recipient,
                expected_worker_count: idx + 1,
                verify_redelivery: true,
            },
        )
        .await;
    }

    assert!(
        is_harness_progress_policy_registered(),
        "unleash-harness DecisionProgressPolicyPort must be registered in daemon runtime"
    );

    // Verify `decision_chains` tracked all 8 non-progress live turns & released reserved_turns!
    {
        let conn = open_ro(daemon.data_root());
        let (state, consecutive, cumulative, reserved): (String, i64, i64, i64) = conn
            .query_row(
                "SELECT state, consecutive_turns, cumulative_turns, reserved_turns
                   FROM decision_chains
                  WHERE subject_kind = 'mission' AND subject_id = ?1",
                [MISSION_HUMAN_LEADER_N1.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(state, "open");
        assert_eq!(consecutive, 8);
        assert_eq!(cumulative, 8);
        assert_eq!(reserved, 0);
    }

    // Turn 9: MUST be refused, mark decision_chains = 'stalled', emit DecisionStalled event & blocking alert, and spawn 0 workers!
    let turn9_rec = admin
        .send_command(&daemon.cmd(
            "SendHumanMessage",
            Some(PROJECT_A),
            conv_id,
            rev_cursor,
            json!({
                "conversation_id": conv_id.to_string(),
                "mission_id": MISSION_HUMAN_LEADER_N1,
                "recipient_agent_id": N1_AGENT,
                "audience": "direct",
                "body": "9th turn without progress MUST stall"
            }),
        ))
        .await
        .unwrap();
    rev_cursor += 1;
    let msg9_id = turn9_rec
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("message:")
        .unwrap()
        .to_owned();
    let msg9: ConversationMessageProjection = decode_query(
        admin
            .query(&daemon.query(
                "GetMessage",
                Some(PROJECT_A),
                json!({ "message_id": msg9_id }),
            ))
            .await
            .unwrap(),
    );
    assert_eq!(msg9.scheduled_invocation_id, None);
    assert!(!msg9.needs_processing);

    let stalled_events = admin
        .query(
            &daemon.query(
                "SearchEvents",
                Some(PROJECT_A),
                serde_json::to_value(SearchEventsQuery {
                    event_type: Some("DecisionStalled".to_owned()),
                    ..Default::default()
                })
                .unwrap(),
            ),
        )
        .await
        .unwrap()
        .result;
    let items = stalled_events
        .get("items")
        .and_then(Value::as_array)
        .unwrap();
    assert!(
        !items.is_empty(),
        "DecisionStalled event expected: {stalled_events}"
    );

    let alerts = admin
        .query(&daemon.query(
            "ListAlerts",
            Some(PROJECT_A),
            json!({ "blocking_only": true }),
        ))
        .await
        .unwrap()
        .result;
    let alert_items = alerts.get("items").and_then(Value::as_array).unwrap();
    assert!(
        alert_items.iter().any(|a| {
            a.get("blocking") == Some(&Value::Bool(true))
                && a.get("reason_code").and_then(Value::as_str) == Some("NO_PROGRESS_LIMIT")
        }),
        "blocking alert with NO_PROGRESS_LIMIT expected: {alerts}"
    );

    let worker_starts = std::fs::read_to_string(&worker_log)
        .unwrap()
        .lines()
        .count();
    assert_eq!(worker_starts, 8);

    // Restart daemon cleanly strictly to verify durability across restart!
    drop(admin);
    let daemon = daemon.restart().await;
    let mut reader = daemon.connect(ClientKind::Gui, "post-restart-reader").await;
    let stalled_after = reader
        .query(
            &daemon.query(
                "SearchEvents",
                Some(PROJECT_A),
                serde_json::to_value(SearchEventsQuery {
                    event_type: Some("DecisionStalled".to_owned()),
                    ..Default::default()
                })
                .unwrap(),
            ),
        )
        .await
        .unwrap()
        .result;
    assert!(
        !stalled_after
            .get("items")
            .and_then(Value::as_array)
            .unwrap()
            .is_empty()
    );
    let invs_after: ListInvocationsResponse = decode_query(
        reader
            .query(&daemon.query(
                "ListInvocations",
                Some(PROJECT_A),
                json!({ "agent_id": N1_AGENT, "page_size": 50 }),
            ))
            .await
            .unwrap(),
    );
    assert!(invs_after.items.len() <= 8);

    // 10th SendHumanMessage post-restart must stay stalled!
    let turn10_rec = reader
        .send_command(&daemon.cmd(
            "SendHumanMessage",
            Some(PROJECT_A),
            conv_id,
            rev_cursor,
            json!({
                "conversation_id": conv_id.to_string(),
                "mission_id": MISSION_HUMAN_LEADER_N1,
                "recipient_agent_id": N2_AGENT,
                "audience": "direct",
                "body": "10th turn post-restart stays stalled"
            }),
        ))
        .await
        .unwrap();
    let msg10_id = turn10_rec
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("message:")
        .unwrap()
        .to_owned();
    let msg10: ConversationMessageProjection = decode_query(
        reader
            .query(&daemon.query(
                "GetMessage",
                Some(PROJECT_A),
                json!({ "message_id": msg10_id }),
            ))
            .await
            .unwrap(),
    );
    assert_eq!(msg10.scheduled_invocation_id, None);
    assert!(!msg10.needs_processing);

    drop(reader);
    daemon.shutdown().await;
}

// FUN-012 / ADR-12: live daemon progress reset via RecordMissionDecision(rework), ReviseMission re-arm,
// and terminal RecordMissionDecision(accept) closing the decision chain cleanly.
#[tokio::test]
async fn fun_012_admissible_progress_and_human_revision_rearm_without_resetting_cumulative_cost() {
    let script_dir = local_test_dir("w2b-ctrl-rearm").unwrap();
    let worker_script = script_dir.path().join("ctrl_worker.py");
    let worker_log = script_dir.path().join("worker_starts.log");
    write_control_worker_script(&worker_script, &worker_log);
    let _pid_guard = PidCleanupGuard {
        marker_file: worker_log.clone(),
    };

    let daemon = AuditDaemon::start().await;
    let conv_id = Uuid::from_u128(0x72b0_c101);
    let mut rev_cursor = 0_u64;
    let mut workers_seen = 0_usize;

    assert!(
        daemon
            .daemon
            .as_ref()
            .unwrap()
            .select_packaged_worker(worker_script.clone())
    );
    let mut admin = daemon.connect(ClientKind::Cli, "audit-cli").await;

    // 3 live non-progress turns -> consecutive = 3, cumulative = 3
    for _ in 0..3 {
        workers_seen += 1;
        let _inv = send_wakeup_turn_and_wait_live_settlement(
            &daemon,
            &mut admin,
            &mut rev_cursor,
            LiveWakeupTurnSpec {
                worker_log: &worker_log,
                conv_id,
                recipient: N1_AGENT,
                expected_worker_count: workers_seen,
                verify_redelivery: false,
            },
        )
        .await;
    }

    // Real IPC RecordMissionDecision(rework) provides verified admissible progress -> consecutive = 0, cumulative stays 3!
    let rework_rec = admin
        .send_command(&daemon.cmd(
            "RecordMissionDecision",
            Some(PROJECT_A),
            MISSION_HUMAN_LEADER_N1.as_uuid(),
            1,
            json!({
                "verdict": "rework",
                "owner_epoch": 0,
                "reviewed_revision": 1,
                "confirmed_explicitly": true,
                "reason": "Rework verified by human owner after 3 leader turns"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(rework_rec.state, ReceiptState::Completed);

    {
        let conn = open_ro(daemon.data_root());
        let (state, consec, cum, last_ev): (String, i64, i64, Option<String>) = conn
            .query_row(
                "SELECT state, consecutive_turns, cumulative_turns, last_progress_event_id
                   FROM decision_chains
                  WHERE subject_kind='mission' AND subject_id=?1",
                [MISSION_HUMAN_LEADER_N1.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(state, "open");
        assert_eq!(consec, 0);
        assert_eq!(cum, 3);
        assert!(last_ev.is_some());
    }

    // 8 more live alternating non-progress turns reach the limit -> cumulative = 11, consecutive = 8.
    for idx in 0..8 {
        workers_seen += 1;
        let rec = if idx % 2 == 0 { N2_AGENT } else { N1_AGENT };
        let _inv = send_wakeup_turn_and_wait_live_settlement(
            &daemon,
            &mut admin,
            &mut rev_cursor,
            LiveWakeupTurnSpec {
                worker_log: &worker_log,
                conv_id,
                recipient: rec,
                expected_worker_count: workers_seen,
                verify_redelivery: false,
            },
        )
        .await;
    }

    let stalled_rec = admin
        .send_command(&daemon.cmd(
            "SendHumanMessage",
            Some(PROJECT_A),
            conv_id,
            rev_cursor,
            json!({
                "conversation_id": conv_id.to_string(),
                "mission_id": MISSION_HUMAN_LEADER_N1,
                "recipient_agent_id": N1_AGENT,
                "audience": "direct",
                "body": "Must stall after re-armed 8 live turns"
            }),
        ))
        .await
        .unwrap();
    rev_cursor += 1;
    let stalled_msg_id = stalled_rec
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("message:")
        .unwrap();
    let stalled_msg: ConversationMessageProjection = decode_query(
        admin
            .query(&daemon.query(
                "GetMessage",
                Some(PROJECT_A),
                json!({ "message_id": stalled_msg_id }),
            ))
            .await
            .unwrap(),
    );
    assert_eq!(stalled_msg.scheduled_invocation_id, None);
    assert!(!stalled_msg.needs_processing);

    // Human intervenes via ReviseMission (mission is now rev 2 after RecordMissionDecision) -> atomic re-arm!
    let revise_rec = admin
        .send_command(&daemon.cmd(
            "ReviseMission",
            Some(PROJECT_A),
            MISSION_HUMAN_LEADER_N1.as_uuid(),
            2,
            json!({
                "completion_policy": "human",
                "reason": "Clarify acceptance scope and unblock manager decision chain"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(revise_rec.state, ReceiptState::Completed);

    {
        let conn = open_ro(daemon.data_root());
        let (state, consec, cum): (String, i64, i64) = conn
            .query_row(
                "SELECT state, consecutive_turns, cumulative_turns FROM decision_chains WHERE subject_kind='mission' AND subject_id=?1",
                [MISSION_HUMAN_LEADER_N1.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(state, "open");
        assert_eq!(consec, 0);
        assert_eq!(cum, 11);
    }

    let alerts_after = admin
        .query(&daemon.query(
            "ListAlerts",
            Some(PROJECT_A),
            json!({ "blocking_only": true }),
        ))
        .await
        .unwrap()
        .result;
    let blocking_after = alerts_after
        .get("items")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .any(|a| {
            a.get("reason_code").and_then(Value::as_str) == Some("NO_PROGRESS_LIMIT")
                && a.get("blocking") == Some(&Value::Bool(true))
        });
    assert!(
        !blocking_after,
        "blocking NO_PROGRESS_LIMIT alert must resolve after ReviseMission: {alerts_after}"
    );

    // Post-rearm SendHumanMessage + wakeup runs live normally (turn 12)!
    workers_seen += 1;
    let _inv_12 = send_wakeup_turn_and_wait_live_settlement(
        &daemon,
        &mut admin,
        &mut rev_cursor,
        LiveWakeupTurnSpec {
            worker_log: &worker_log,
            conv_id,
            recipient: N1_AGENT,
            expected_worker_count: workers_seen,
            verify_redelivery: false,
        },
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(&worker_log)
            .unwrap()
            .lines()
            .count(),
        12
    );

    // Terminal RecordMissionDecision(accept) MUST close the decision chain cleanly!
    let accept_rec = admin
        .send_command(&daemon.cmd(
            "RecordMissionDecision",
            Some(PROJECT_A),
            MISSION_HUMAN_LEADER_N1.as_uuid(),
            3,
            json!({
                "verdict": "accept",
                "owner_epoch": 0,
                "reviewed_revision": 3,
                "reason": "Terminal mission acceptance closes decision chain"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(accept_rec.state, ReceiptState::Completed);

    {
        let conn = open_ro(daemon.data_root());
        let (mission_state, chain_state): (String, String) = conn
            .query_row(
                "SELECT m.state, dc.state
                   FROM missions m
                   JOIN decision_chains dc ON dc.subject_kind = 'mission' AND dc.subject_id = m.mission_id
                  WHERE m.mission_id = ?1",
                [MISSION_HUMAN_LEADER_N1.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(mission_state, "succeeded");
        assert_eq!(chain_state, "closed");
    }

    let closed_events = admin
        .query(
            &daemon.query(
                "SearchEvents",
                Some(PROJECT_A),
                serde_json::to_value(SearchEventsQuery {
                    event_type: Some("DecisionChainClosed".to_owned()),
                    ..Default::default()
                })
                .unwrap(),
            ),
        )
        .await
        .unwrap()
        .result;
    assert!(
        !closed_events
            .get("items")
            .and_then(Value::as_array)
            .unwrap()
            .is_empty(),
        "DecisionChainClosed event expected on terminal mission acceptance"
    );

    drop(admin);
    daemon.shutdown().await;
}

// Negative & edge checks for FUN-012:
// - Synthetic/unknown or HumanMessageSent progress_event_id MUST be rejected without zeroing consecutive_turns or clearing last_progress_event_id.
// - Parked queued control invocation (`wait_reason = 'waiting_owner'`) MUST be cleared atomically on ReviseGoal and execute live.
#[tokio::test]
async fn fun_012_progress_validation_and_waiting_owner_unparking_via_revise_goal() {
    let script_dir = local_test_dir("w2b-ctrl-unpark").unwrap();
    let worker_script = script_dir.path().join("ctrl_worker.py");
    let worker_log = script_dir.path().join("worker_starts.log");
    write_control_worker_script(&worker_script, &worker_log);
    let _pid_guard = PidCleanupGuard {
        marker_file: worker_log.clone(),
    };

    let mut daemon = AuditDaemon::start().await;
    let conv_id = Uuid::from_u128(0x72b0_c301);
    let mut rev_cursor = 0_u64;

    assert!(
        daemon
            .daemon
            .as_ref()
            .unwrap()
            .select_packaged_worker(worker_script.clone())
    );
    let mut admin = daemon.connect(ClientKind::Cli, "audit-cli").await;

    // Step A: Run 7 live non-progress turns -> consecutive = 7, state = 'open'.
    for idx in 0_usize..7_usize {
        let recipient = if idx % 2 == 0 { N1_AGENT } else { N2_AGENT };
        let _inv = send_wakeup_turn_and_wait_live_settlement(
            &daemon,
            &mut admin,
            &mut rev_cursor,
            LiveWakeupTurnSpec {
                worker_log: &worker_log,
                conv_id,
                recipient,
                expected_worker_count: idx + 1,
                verify_redelivery: false,
            },
        )
        .await;
    }

    // Also emit 1 valid rework progress first to set a non-NULL last_progress_event_id, then do 1 non-progress turn -> consec = 1.
    let rework_rec = admin
        .send_command(&daemon.cmd(
            "RecordMissionDecision",
            Some(PROJECT_A),
            MISSION_HUMAN_LEADER_N1.as_uuid(),
            1,
            json!({
                "verdict": "rework",
                "owner_epoch": 0,
                "reviewed_revision": 1,
                "confirmed_explicitly": true,
                "reason": "Seed real last_progress_event_id"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(rework_rec.state, ReceiptState::Completed);

    let inv_after_rework = send_wakeup_turn_and_wait_live_settlement(
        &daemon,
        &mut admin,
        &mut rev_cursor,
        LiveWakeupTurnSpec {
            worker_log: &worker_log,
            conv_id,
            recipient: N1_AGENT,
            expected_worker_count: 8,
            verify_redelivery: false,
        },
    )
    .await;

    // Fetch a real HumanMessageSent event_id from events table to prove non-admissible event type rejection.
    let (human_msg_ev_id, saved_progress_id): (Uuid, String) = {
        let conn = open_ro(daemon.data_root());
        let ev_str: String = conn
            .query_row(
                "SELECT event_id FROM events WHERE event_type = 'HumanMessageSent' ORDER BY sequence DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let last_prog: String = conn
            .query_row(
                "SELECT last_progress_event_id FROM decision_chains WHERE subject_kind='mission' AND subject_id=?1",
                [MISSION_HUMAN_LEADER_N1.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        (Uuid::parse_str(&ev_str).unwrap(), last_prog)
    };

    drop(admin);
    daemon = daemon
        .restart_with_store_mutation(move |store| {
            // Synthetic missing UUID MUST fail cleanly and keep consecutive=1 and last_progress_event_id unchanged!
            let synth_inv = InvocationId::from_u128(0x72b0_9991);
            let err_missing = store
                .record_decision_chain_turn_outcome(DecisionChainTurnOutcomeRequest {
                    subject_kind: "mission".to_owned(),
                    subject_id: MISSION_HUMAN_LEADER_N1.to_string(),
                    category: MANAGER_DECISION_CATEGORY.to_owned(),
                    project_id: Some(PROJECT_A),
                    invocation_id: synth_inv,
                    cost_micros: 100,
                    progress_event_id: Some(Uuid::from_u128(0x72b0_dead_beef)),
                    progress_kind: Some(DecisionChainProgressKind::StepTransitionWithEvidence),
                    finalize_invocation_as_completed: false,
                })
                .unwrap_err();
            assert_eq!(
                err_missing.error_code(),
                ErrorCode::NotFoundOrHidden,
                "unexpected error for synthetic progress_event_id: {err_missing}"
            );

            // HumanMessageSent disguised as StepTransitionWithEvidence MUST be rejected!
            let err_wrong_kind = store
                .record_decision_chain_turn_outcome(DecisionChainTurnOutcomeRequest {
                    subject_kind: "mission".to_owned(),
                    subject_id: MISSION_HUMAN_LEADER_N1.to_string(),
                    category: MANAGER_DECISION_CATEGORY.to_owned(),
                    project_id: Some(PROJECT_A),
                    invocation_id: InvocationId::from_u128(0x72b0_9992),
                    cost_micros: 100,
                    progress_event_id: Some(human_msg_ev_id),
                    progress_kind: Some(DecisionChainProgressKind::StepTransitionWithEvidence),
                    finalize_invocation_as_completed: false,
                })
                .unwrap_err();
            assert_eq!(err_wrong_kind.error_code(), ErrorCode::ContractViolation);

            let rec_check = store
                .get_decision_chain_for_subject(
                    "mission",
                    &MISSION_HUMAN_LEADER_N1.to_string(),
                    MANAGER_DECISION_CATEGORY,
                )
                .unwrap()
                .unwrap();
            assert_eq!(rec_check.consecutive_turns, 1);
            assert_eq!(
                rec_check
                    .last_progress_event_id
                    .map(|id| id.to_string())
                    .as_deref(),
                Some(saved_progress_id.as_str())
            );
            let _ = inv_after_rework;
        })
        .await;

    // Step B: Saturate 5/5 slots while chain reaches 8 consecutive turns -> queued wakeup hits admission stall (`waiting_owner`),
    // then ReviseGoal re-arms child mission chain AND clears `waiting_owner`, executing the unparked wakeup live!
    assert!(
        daemon
            .daemon
            .as_ref()
            .unwrap()
            .select_packaged_worker(worker_script.clone())
    );
    let mut admin = daemon.connect(ClientKind::Cli, "audit-cli").await;
    for idx in 1_usize..8_usize {
        let recipient = if idx % 2 == 0 { N1_AGENT } else { N2_AGENT };
        let _inv = send_wakeup_turn_and_wait_live_settlement(
            &daemon,
            &mut admin,
            &mut rev_cursor,
            LiveWakeupTurnSpec {
                worker_log: &worker_log,
                conv_id,
                recipient,
                expected_worker_count: 8 + idx,
                verify_redelivery: false,
            },
        )
        .await;
    }

    // Now consecutive_turns == 8, state == 'open'. If a control invocation was queued right before turn 8
    // finished (or under waiting_owner), admission sets `wait_reason = 'waiting_owner'`. Let's verify ReviseGoal
    // clears parked `waiting_owner` queued wakeup atomically and schedules it!
    drop(admin);
    daemon = daemon
        .restart_with_store_mutation(|store| {
            let pool = store.global_execution_pool_id().unwrap();
            let bytes = br#"{"schema_version":1,"kind":"parked_wakeup_fixture"}"#;
            let hash = Sha256Digest::from_bytes(bytes);
            let handle = store
                .prepare_object(PrepareObjectRequest {
                    object_hash: hash,
                    byte_length: bytes.len() as u64,
                    media_type: "application/json".to_owned(),
                    owner_kind: "evidence".to_owned(),
                    owner_id: "parked-wakeup-test".to_owned(),
                })
                .unwrap();
            store.write_prepared_object_bytes(&handle, bytes).unwrap();
            store
                .publish_object_reference(PublishObjectReferenceRequest {
                    object_hash: hash,
                    pin_id: handle.pin_id,
                    object_generation: handle.object_generation,
                    owner_kind: "evidence".to_owned(),
                    owner_id: "parked-wakeup-test".to_owned(),
                    source_field: "bundle".to_owned(),
                })
                .unwrap();
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let at = now.as_i64();
                    let chain_id: String = tx.query_row(
                        "SELECT decision_chain_id FROM decision_chains WHERE subject_kind='mission' AND subject_id=?1",
                        [MISSION_HUMAN_LEADER_N1.to_string()],
                        |r| r.get(0),
                    )?;
                    let inv_id = Uuid::from_u128(0x72b0_9888).to_string();
                    let ev_id = Uuid::from_u128(0x72b0_9889).to_string();
                    let sess_id: String = tx.query_row(
                        "SELECT session_id FROM sessions WHERE agent_id = ?1 AND state = 'open' LIMIT 1",
                        [N1_AGENT.to_string()],
                        |r| r.get(0),
                    )?;
                    tx.execute(
                        "INSERT INTO context_manifests(manifest_id,session_id,base_session_revision,content_hash,schema_version,created_at_ms)
                         VALUES(?1,?2,0,?3,1,?4)",
                        params![inv_id, sess_id, hash.as_prefixed_str(), at],
                    )?;
                    let bundle_hash = Sha256Digest::from_bytes(b"parked_wakeup_bundle_hash");
                    tx.execute(
                        "INSERT INTO effective_bundles(bundle_hash,schema_version,role_version_id,requested_model_profile_version_id,allowed_model_policy_hash,initial_context_manifest_id,scope_id,scope_revision,content_object_hash)
                         VALUES(?1,1,'role.manager@1','model.manager@1',?2,?3,?4,0,?2)",
                        params![
                            bundle_hash.as_prefixed_str(),
                            hash.as_prefixed_str(),
                            inv_id,
                            MISSION_HUMAN_LEADER_N1.to_string(),
                        ],
                    )?;
                    tx.execute(
                        "INSERT INTO events(event_id,stream_id,aggregate_type,aggregate_id,aggregate_revision,event_ordinal,event_type,schema_version,project_id,actor_ref,actor_id,occurred_at_ms,recorded_at_ms,payload_json,payload_state,payload_hash,sensitivity,causation_kind,causation_id,correlation_id)
                         SELECT ?1,stream_id,'invocation',?2,1,0,'ManagerWakeupQueued',1,?3,'system:manager-wakeup','system:manager-wakeup',?4,?4,?5,'full',?6,'project','external',?2,?1 FROM daemon_state WHERE singleton=1",
                        params![
                            ev_id,
                            inv_id,
                            PROJECT_A.to_string(),
                            at,
                            json!({
                                "decision_chain_id": chain_id,
                                "subject_kind": "mission",
                                "subject_id": MISSION_HUMAN_LEADER_N1,
                                "recipient_agent_id": N1_AGENT,
                            }).to_string(),
                            hash.as_prefixed_str(),
                        ],
                    )?;
                    tx.execute(
                        "INSERT INTO invocations(invocation_id,agent_id,session_id,trigger_event_id,effective_bundle_hash,context_manifest_id,state,wait_reason,admission_class,revision,created_at_ms,queued_at_ms)
                         VALUES(?1,?2,?3,?4,?5,?1,'queued',NULL,'control',1,?6,?6)",
                        params![
                            inv_id,
                            N1_AGENT.to_string(),
                            sess_id,
                            ev_id,
                            bundle_hash.as_prefixed_str(),
                            at,
                        ],
                    )?;
                    let _ = pool;
                    Ok(())
                })
                .unwrap();
            let _ = store.observe_manager_wakeup_eligibility(InvocationId::from_u128(0x72b0_9888)).unwrap();
        })
        .await;

    // Start daemon: scheduler tries to admit 0x72b0_9888 at consecutive=8 -> admission parks it with wait_reason = 'waiting_owner'!
    assert!(
        daemon
            .daemon
            .as_ref()
            .unwrap()
            .select_packaged_worker(worker_script.clone())
    );
    let parked_inv = InvocationId::from_u128(0x72b0_9888);
    let mut admin = daemon.connect(ClientKind::Cli, "audit-cli").await;
    let park_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut is_parked = false;
    while tokio::time::Instant::now() < park_deadline {
        let proj = admin
            .query(&daemon.query(
                "GetInvocation",
                Some(PROJECT_A),
                json!({ "invocation_id": parked_inv }),
            ))
            .await
            .unwrap()
            .result;
        if proj.get("state").and_then(Value::as_str) == Some("queued")
            && proj.get("wait_reason").and_then(Value::as_str) == Some("waiting_owner")
        {
            is_parked = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        is_parked,
        "control invocation hitting 8-turn limit at admission must park with wait_reason='waiting_owner'"
    );

    // Now ReviseGoal atomically re-arms child mission chain, clears wait_reason='waiting_owner', and wakes scheduler -> runs to completed!
    let revise_goal_rec = admin
        .send_command(&daemon.cmd(
            "ReviseGoal",
            Some(PROJECT_A),
            GOAL_1.as_uuid(),
            1,
            json!({
                "reason": "Human goal revision clears waiting_owner across child missions"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(revise_goal_rec.state, ReceiptState::Completed);

    let unpark_deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut completed_after_unpark = false;
    while tokio::time::Instant::now() < unpark_deadline {
        let proj = admin
            .query(&daemon.query(
                "GetInvocation",
                Some(PROJECT_A),
                json!({ "invocation_id": parked_inv }),
            ))
            .await
            .unwrap()
            .result;
        if proj.get("state").and_then(Value::as_str) == Some("completed") {
            completed_after_unpark = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        completed_after_unpark,
        "ReviseGoal must unpark waiting_owner and execute parked control wakeup live to completed"
    );

    let cleared_events = admin
        .query(
            &daemon.query(
                "SearchEvents",
                Some(PROJECT_A),
                serde_json::to_value(SearchEventsQuery {
                    event_type: Some("InvocationWaitCleared".to_owned()),
                    ..Default::default()
                })
                .unwrap(),
            ),
        )
        .await
        .unwrap()
        .result;
    assert!(
        !cleared_events
            .get("items")
            .and_then(Value::as_array)
            .unwrap()
            .is_empty(),
        "InvocationWaitCleared event expected when ReviseGoal unparks waiting_owner"
    );

    drop(admin);
    daemon.shutdown().await;
}

// INV-012: Manager wakeup invocations MUST compete inside the same 5-slot global execution pool
// (never creating a hidden 6th slot) and proceed cleanly once a slot frees.
#[tokio::test]
async fn fun_012_manager_wakeup_respects_global_five_slot_admission_cap_inv_012() {
    let script_dir = local_test_dir("w2b-ctrl-inv012").unwrap();
    let worker_script = script_dir.path().join("ctrl_worker.py");
    let worker_log = script_dir.path().join("worker_starts.log");
    write_control_worker_script(&worker_script, &worker_log);
    let _pid_guard = PidCleanupGuard {
        marker_file: worker_log.clone(),
    };

    let mut daemon = AuditDaemon::start().await;
    // Saturate all 5 global execution pool slots before sending SendHumanMessage.
    daemon = daemon
        .restart_with_store_mutation(|store| {
            let pool = store.global_execution_pool_id().unwrap();
            let data: Vec<Vec<u8>> = (1..=5)
                .map(|i| format!(r#"{{"slot":{i}}}"#).into_bytes())
                .collect();
            let mut digests = Vec::new();
            for (idx, bytes) in data.iter().enumerate() {
                let hash = Sha256Digest::from_bytes(bytes);
                let owner_id = format!("slot-fixture-{idx}");
                let handle = store
                    .prepare_object(PrepareObjectRequest {
                        object_hash: hash,
                        byte_length: bytes.len() as u64,
                        media_type: "application/json".to_owned(),
                        owner_kind: "evidence".to_owned(),
                        owner_id: owner_id.clone(),
                    })
                    .unwrap();
                store.write_prepared_object_bytes(&handle, bytes).unwrap();
                store
                    .publish_object_reference(PublishObjectReferenceRequest {
                        object_hash: hash,
                        pin_id: handle.pin_id,
                        object_generation: handle.object_generation,
                        owner_kind: "evidence".to_owned(),
                        owner_id,
                        source_field: "bundle".to_owned(),
                    })
                    .unwrap();
                digests.push(hash.as_prefixed_str());
            }
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let at = now.as_i64();
                    let proj = PROJECT_A.to_string();
                    let actor = "system:slot-bench";
                    tx.execute(
                        "INSERT OR IGNORE INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                         VALUES(?1, 'system', ?1, 'active', ?2)",
                        params![actor, at],
                    )?;
                    for (idx, digest) in digests.into_iter().enumerate() {
                        let slot_id = Uuid::from_u128(0x72b0_f000 + idx as u128 + 1).to_string();
                        tx.execute(
                            "INSERT INTO agents(agent_id,level,project_id,state,revision)
                             VALUES(?1,'N',?2,'eligible',0)",
                            params![slot_id, proj],
                        )?;
                        tx.execute(
                            "INSERT INTO sessions(session_id,agent_id,revision,state,created_at_ms)
                             VALUES(?1,?1,0,'open',?2)",
                            params![slot_id, at],
                        )?;
                        tx.execute(
                            "INSERT INTO context_manifests(manifest_id,session_id,base_session_revision,
                                content_hash,schema_version,created_at_ms) VALUES(?1,?1,0,?2,1,?3)",
                            params![slot_id, digest, at],
                        )?;
                        tx.execute(
                            "INSERT INTO effective_bundles(bundle_hash,schema_version,role_version_id,
                                requested_model_profile_version_id,allowed_model_policy_hash,
                                initial_context_manifest_id,scope_id,scope_revision,content_object_hash)
                             VALUES(?2,1,'fixture-role','fixture-profile',?2,?1,'capacity-fixture',0,?2)",
                            params![slot_id, digest],
                        )?;
                        tx.execute(
                            "INSERT INTO events(event_id,stream_id,aggregate_type,aggregate_id,aggregate_revision,
                                event_ordinal,event_type,schema_version,project_id,actor_ref,actor_id,
                                occurred_at_ms,recorded_at_ms,payload_json,payload_state,payload_hash,sensitivity,
                                causation_kind,causation_id,correlation_id)
                             SELECT ?1,stream_id,'invocation',?1,1,0,'InvocationQueued',1,?2,?3,?3,?4,?4,
                                '{}','full',?5,'restricted','external',?1,?1 FROM daemon_state WHERE singleton=1",
                            params![slot_id, proj, actor, at, digest],
                        )?;
                        tx.execute(
                            "INSERT INTO invocations(invocation_id,agent_id,session_id,trigger_event_id,
                                effective_bundle_hash,context_manifest_id,state,admission_class,revision,created_at_ms)
                             VALUES(?1,?1,?1,?1,?2,?1,'admitted','work',1,?3)",
                            params![slot_id, digest, at],
                        )?;
                        tx.execute(
                            "INSERT INTO capacity_reservations(reservation_id,pool_id,owner_type,owner_id,
                                admission_class,amount,state,authority_generation,daemon_epoch,created_at_ms)
                             SELECT ?1,?2,'agent_invocation',?1,'work',1,'held',authority_generation,daemon_epoch,?3
                             FROM daemon_state WHERE singleton=1",
                            params![slot_id, pool.to_string(), at],
                        )?;
                        tx.execute(
                            "INSERT INTO execution_reservation_owners(reservation_id,invocation_id) VALUES(?1,?1)",
                            [slot_id],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
        })
        .await;

    assert!(
        daemon
            .daemon
            .as_ref()
            .unwrap()
            .select_packaged_worker(worker_script.clone())
    );
    let mut admin = daemon.connect(ClientKind::Cli, "audit-cli").await;
    let conv_id = Uuid::from_u128(0x72b0_c201);
    let rec = admin
        .send_command(&daemon.cmd(
            "SendHumanMessage",
            Some(PROJECT_A),
            conv_id,
            0,
            json!({
                "conversation_id": conv_id.to_string(),
                "mission_id": MISSION_HUMAN_LEADER_N1,
                "recipient_agent_id": N1_AGENT,
                "audience": "direct",
                "body": "Wakeup while 5/5 slots held"
            }),
        ))
        .await
        .unwrap();
    let msg_id = rec
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("message:")
        .unwrap()
        .to_owned();

    // Wait for wakeup consumption to link scheduled_invocation_id while admission remains queued at 5/5!
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut queued_inv: Option<InvocationId> = None;
    while tokio::time::Instant::now() < deadline {
        let msg: ConversationMessageProjection = decode_query(
            admin
                .query(&daemon.query(
                    "GetMessage",
                    Some(PROJECT_A),
                    json!({ "message_id": msg_id }),
                ))
                .await
                .unwrap(),
        );
        if let Some(inv) = msg.scheduled_invocation_id {
            queued_inv = Some(inv);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let Some(queued_inv) = queued_inv else {
        panic!("SendHumanMessage must enqueue queued manager wakeup");
    };
    tokio::time::sleep(Duration::from_millis(150)).await;

    // INV-012 check: held reservations MUST stay <= 5, wakeup stays queued, 0 workers spawned!
    {
        let conn = open_ro(daemon.data_root());
        let held_slots: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(amount), 0) FROM capacity_reservations WHERE state IN ('held', 'reconciling')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(held_slots, 5);
        let inv_state: String = conn
            .query_row(
                "SELECT state FROM invocations WHERE invocation_id = ?1",
                [queued_inv.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(inv_state, "queued");
    }
    assert!(!worker_log.exists());
    drop(admin);

    // Release slot 1 and verify the waiting manager wakeup gets admitted cleanly without breaching 5 slots!
    daemon = daemon
        .restart_with_store_mutation(|store| {
            store
                .execute_in_writer_tx(WriteCriticality::Normal, |tx, now| {
                    let slot_1 = Uuid::from_u128(0x72b0_f001).to_string();
                    tx.execute(
                        "UPDATE capacity_reservations SET state = 'released', released_at_ms = ?1 WHERE reservation_id = ?2",
                        params![now.as_i64(), slot_1],
                    )?;
                    tx.execute(
                        "UPDATE invocations SET state = 'completed', terminal_at_ms = ?1 WHERE invocation_id = ?2",
                        params![now.as_i64(), slot_1],
                    )?;
                    Ok(())
                })
                .unwrap();
        })
        .await;

    assert!(
        daemon
            .daemon
            .as_ref()
            .unwrap()
            .select_packaged_worker(worker_script.clone())
    );
    let mut verifier = daemon.connect(ClientKind::Cli, "audit-cli").await;
    let s_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut completed_after_slot = false;
    while tokio::time::Instant::now() < s_deadline {
        let proj = verifier
            .query(&daemon.query(
                "GetInvocation",
                Some(PROJECT_A),
                json!({ "invocation_id": queued_inv }),
            ))
            .await
            .unwrap()
            .result;
        if proj.get("state").and_then(Value::as_str) == Some("completed") {
            completed_after_slot = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        completed_after_slot,
        "released capacity slot must allow waiting control wakeup {queued_inv} to settle to completed"
    );
    assert_eq!(
        std::fs::read_to_string(&worker_log)
            .unwrap()
            .lines()
            .count(),
        1
    );
    {
        let conn = open_ro(daemon.data_root());
        let held_slots: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(amount), 0) FROM capacity_reservations WHERE state IN ('held', 'reconciling')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(held_slots, 4);
    }
    drop(verifier);
    daemon.shutdown().await;
}

fn seed_stalled_mission_and_goal_with_parked_wakeup(
    store: &UnleashStore,
    inv_u128: u128,
    ev_u128: u128,
    set_stalled_alert: bool,
) -> InvocationId {
    let bytes = format!(r#"{{"parked_fixture":"{inv_u128}"}}"#).into_bytes();
    let hash = Sha256Digest::from_bytes(&bytes);
    let handle = store
        .prepare_object(PrepareObjectRequest {
            object_hash: hash,
            byte_length: bytes.len() as u64,
            media_type: "application/json".to_owned(),
            owner_kind: "evidence".to_owned(),
            owner_id: format!("step-rearm-{inv_u128}"),
        })
        .unwrap();
    store.write_prepared_object_bytes(&handle, &bytes).unwrap();
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            object_hash: hash,
            pin_id: handle.pin_id,
            object_generation: handle.object_generation,
            owner_kind: "evidence".to_owned(),
            owner_id: format!("step-rearm-{inv_u128}"),
            source_field: "bundle".to_owned(),
        })
        .unwrap();

    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let at = now.as_i64();
            let inv_id = Uuid::from_u128(inv_u128).to_string();
            let ev_id = Uuid::from_u128(ev_u128).to_string();
            let mission_chain_id: String = tx
                .query_row(
                    "SELECT decision_chain_id FROM decision_chains WHERE subject_kind='mission' AND subject_id=?1",
                    [MISSION_HUMAN_LEADER_N1.to_string()],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or_else(|| {
                    let cid = Uuid::from_u128(0x72b0_9101).to_string();
                    tx.execute(
                        "INSERT INTO decision_chains(decision_chain_id, subject_kind, subject_id, category, policy_version,
                            consecutive_turns, cumulative_turns, reserved_turns, state, revision)
                         VALUES(?1, 'mission', ?2, ?3, 'unleash.decision_progress.v1', 8, 8, 0, 'stalled', 9)",
                        params![cid, MISSION_HUMAN_LEADER_N1.to_string(), MANAGER_DECISION_CATEGORY],
                    )
                    .unwrap();
                    cid
                });
            tx.execute(
                "UPDATE decision_chains
                    SET consecutive_turns = 8,
                        state = 'stalled',
                        revision = revision + 1
                  WHERE decision_chain_id = ?1",
                [&mission_chain_id],
            )?;

            let goal_chain_id: String = tx
                .query_row(
                    "SELECT decision_chain_id FROM decision_chains WHERE subject_kind='goal' AND subject_id=?1",
                    [GOAL_1.to_string()],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or_else(|| {
                    let cid = Uuid::from_u128(0x72b0_9102).to_string();
                    tx.execute(
                        "INSERT INTO decision_chains(decision_chain_id, subject_kind, subject_id, category, policy_version,
                            consecutive_turns, cumulative_turns, reserved_turns, state, revision)
                         VALUES(?1, 'goal', ?2, ?3, 'unleash.decision_progress.v1', 8, 8, 0, 'stalled', 9)",
                        params![cid, GOAL_1.to_string(), MANAGER_DECISION_CATEGORY],
                    )
                    .unwrap();
                    cid
                });
            tx.execute(
                "UPDATE decision_chains
                    SET consecutive_turns = 8,
                        state = 'stalled',
                        revision = revision + 1
                  WHERE decision_chain_id = ?1",
                [&goal_chain_id],
            )?;

            if set_stalled_alert {
                for chain_id in [&mission_chain_id, &goal_chain_id] {
                    tx.execute(
                        "INSERT OR REPLACE INTO alerts(alert_id, kind, severity, state, blocking, project_id,
                            subject_kind, subject_id, title, summary, reason_code, evidence_ref,
                            allowed_operations_json, revision, created_at_ms, updated_at_ms, resolved_at_ms)
                         VALUES(?1, 'decision_stalled', 'blocking', 'active', 1, ?2,
                            'decision_chain', ?3, 'Stalled chain', 'No admissible progress within 8 turns',
                            'NO_PROGRESS_LIMIT', ?4, '[]', 1, ?5, ?5, NULL)",
                        params![
                            format!("decision-stalled:{chain_id}"),
                            PROJECT_A.to_string(),
                            chain_id,
                            format!("decision_chain:{chain_id}"),
                            at,
                        ],
                    )?;
                }
            }

            tx.execute(
                "UPDATE agents
                    SET state = 'eligible',
                        revision = revision + 1
                  WHERE agent_id = ?1 AND state = 'dormant'",
                [N1_AGENT.to_string()],
            )?;

            let sess_id: String = tx.query_row(
                "SELECT session_id FROM sessions WHERE agent_id = ?1 AND state = 'open' LIMIT 1",
                [N1_AGENT.to_string()],
                |r| r.get(0),
            )?;
            tx.execute(
                "INSERT INTO context_manifests(manifest_id,session_id,base_session_revision,content_hash,schema_version,created_at_ms)
                 VALUES(?1,?2,0,?3,1,?4)",
                params![inv_id, sess_id, hash.as_prefixed_str(), at],
            )?;
            let bundle_hash = Sha256Digest::from_bytes(format!("parked-step-bundle-{inv_u128}").as_bytes());
            tx.execute(
                "INSERT INTO effective_bundles(bundle_hash,schema_version,role_version_id,requested_model_profile_version_id,
                    allowed_model_policy_hash,initial_context_manifest_id,scope_id,scope_revision,content_object_hash)
                 VALUES(?1,1,'role.manager@1','model.manager@1',?2,?3,?4,0,?2)",
                params![
                    bundle_hash.as_prefixed_str(),
                    hash.as_prefixed_str(),
                    inv_id,
                    MISSION_HUMAN_LEADER_N1.to_string(),
                ],
            )?;
            tx.execute(
                "INSERT INTO events(event_id,stream_id,aggregate_type,aggregate_id,aggregate_revision,event_ordinal,event_type,
                    schema_version,project_id,actor_ref,actor_id,occurred_at_ms,recorded_at_ms,payload_json,payload_state,
                    payload_hash,sensitivity,causation_kind,causation_id,correlation_id)
                 SELECT ?1,stream_id,'invocation',?2,1,0,'ManagerWakeupQueued',1,?3,'system:manager-wakeup','system:manager-wakeup',
                    ?4,?4,?5,'full',?6,'project','external',?2,?1 FROM daemon_state WHERE singleton=1",
                params![
                    ev_id,
                    inv_id,
                    PROJECT_A.to_string(),
                    at,
                    json!({
                        "decision_chain_id": mission_chain_id,
                        "subject_kind": "mission",
                        "subject_id": MISSION_HUMAN_LEADER_N1,
                        "recipient_agent_id": N1_AGENT,
                    })
                    .to_string(),
                    hash.as_prefixed_str(),
                ],
            )?;
            tx.execute(
                "INSERT INTO invocations(invocation_id,agent_id,session_id,trigger_event_id,effective_bundle_hash,
                    context_manifest_id,state,wait_reason,admission_class,revision,created_at_ms,queued_at_ms)
                 VALUES(?1,?2,?3,?4,?5,?1,'queued','waiting_owner','control',1,?6,?6)",
                params![
                    inv_id,
                    N1_AGENT.to_string(),
                    sess_id,
                    ev_id,
                    bundle_hash.as_prefixed_str(),
                    at,
                ],
            )?;
            Ok(())
        })
        .unwrap();
    let inv = InvocationId::from_u128(inv_u128);
    let _ = store.observe_manager_wakeup_eligibility(inv).unwrap();
    inv
}

// FUN-012 Single-TX Fix 1: RequestCorrection AND AcceptStep over real daemon IPC
// atomically reset stalled mission+goal decision chains (consecutive_turns=0, state='open'),
// resolve NO_PROGRESS_LIMIT alerts, and unpark `waiting_owner` invocations to run to completed.
#[tokio::test]
async fn fun_012_request_correction_and_accept_step_ipc_atomically_rearm_and_unpark_waiting_owner()
{
    let script_dir = local_test_dir("w2b-step-rearm-worker").unwrap();
    let worker_script = script_dir.path().join("ctrl_worker.py");
    let worker_log = script_dir.path().join("worker_starts.log");
    write_control_worker_script(&worker_script, &worker_log);
    let _pid_guard = PidCleanupGuard {
        marker_file: worker_log.clone(),
    };

    let run_id = RunId::from_u128(0x72b0_a100);
    let step_corr = StepId::from_u128(0x72b0_a101);
    let step_accept = StepId::from_u128(0x72b0_a102);
    let ev_run_step = EvidenceId::from_u128(0x72b0_a103);

    let mut daemon = AuditDaemon::start().await;
    daemon = daemon
        .restart_with_store_mutation(move |store| {
            let wf_bytes = br#"{"schema_version":1,"nodes":[]}"#;
            let wf_hash = Sha256Digest::from_bytes(wf_bytes);
            let h1 = store
                .prepare_object(PrepareObjectRequest {
                    object_hash: wf_hash,
                    byte_length: wf_bytes.len() as u64,
                    media_type: "application/json".to_owned(),
                    owner_kind: "workflow".to_owned(),
                    owner_id: "wf-audit-step".to_owned(),
                })
                .unwrap();
            store.write_prepared_object_bytes(&h1, wf_bytes).unwrap();
            store
                .publish_object_reference(PublishObjectReferenceRequest {
                    object_hash: wf_hash,
                    pin_id: h1.pin_id,
                    object_generation: h1.object_generation,
                    owner_kind: "workflow".to_owned(),
                    owner_id: "wf-audit-step".to_owned(),
                    source_field: "bundle".to_owned(),
                })
                .unwrap();

            let ev_bytes = br#"{"observation":"step_evidence","ok":true}"#;
            let ev_hash = Sha256Digest::from_bytes(ev_bytes);
            let h2 = store
                .prepare_object(PrepareObjectRequest {
                    object_hash: ev_hash,
                    byte_length: ev_bytes.len() as u64,
                    media_type: "application/json".to_owned(),
                    owner_kind: "evidence".to_owned(),
                    owner_id: ev_run_step.to_string(),
                })
                .unwrap();
            store.write_prepared_object_bytes(&h2, ev_bytes).unwrap();
            store
                .publish_object_reference(PublishObjectReferenceRequest {
                    object_hash: ev_hash,
                    pin_id: h2.pin_id,
                    object_generation: h2.object_generation,
                    owner_kind: "evidence".to_owned(),
                    owner_id: ev_run_step.to_string(),
                    source_field: "bundle".to_owned(),
                })
                .unwrap();

            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let ts = now.as_i64();
                    let sess_id: String = tx.query_row(
                        "SELECT session_id FROM sessions WHERE agent_id = ?1 LIMIT 1",
                        [N0_EXISTING.to_string()],
                        |r| r.get(0),
                    )?;
                    let manifest_id = Uuid::from_u128(0x72b0_a104).to_string();
                    let bundle_hash = Sha256Digest::from_bytes(b"wf-audit-bundle-hash");
                    tx.execute(
                        "UPDATE object_records SET project_id = ?1 WHERE object_hash IN (?2, ?3)",
                        params![
                            PROJECT_A.to_string(),
                            wf_hash.as_prefixed_str(),
                            ev_hash.as_prefixed_str(),
                        ],
                    )?;
                    tx.execute(
                        "INSERT INTO context_manifests(manifest_id, session_id, base_session_revision, content_hash, schema_version, created_at_ms)
                         VALUES(?1, ?2, 0, ?3, 1, ?4)",
                        params![manifest_id, sess_id, wf_hash.as_prefixed_str(), ts],
                    )?;
                    tx.execute(
                        "INSERT INTO workflow_versions(workflow_version_id, schema_version, visibility, content_hash, created_at_ms, publication_project_id)
                         VALUES('wf-audit-v1', 1, 'published', ?1, ?2, ?3)",
                        params![wf_hash.as_prefixed_str(), ts, PROJECT_A.to_string()],
                    )?;
                    tx.execute(
                        "INSERT INTO effective_bundles(bundle_hash, schema_version, role_version_id, workflow_version_id,
                            requested_model_profile_version_id, allowed_model_policy_hash, initial_context_manifest_id,
                            scope_id, scope_revision, content_object_hash)
                         VALUES(?1, 1, 'role:v1', 'wf-audit-v1', 'profile:v1', ?2, ?3, 'scope:1', 1, ?2)",
                        params![
                            bundle_hash.as_prefixed_str(),
                            wf_hash.as_prefixed_str(),
                            manifest_id,
                        ],
                    )?;
                    tx.execute(
                        "INSERT INTO workflow_runs(run_id, mission_id, workflow_version_id, purpose, selection_reason,
                            effective_bundle_hash, state, revision, started_at_ms)
                         VALUES(?1, ?2, 'wf-audit-v1', 'operational', 'step rearm fixture', ?3, 'running', 1, ?4)",
                        params![
                            run_id.to_string(),
                            MISSION_HUMAN_LEADER_N1.to_string(),
                            bundle_hash.as_prefixed_str(),
                            ts,
                        ],
                    )?;
                    tx.execute(
                        "INSERT INTO step_instances(step_id, run_id, definition_node_id, iteration_vector, step_attempt, state, revision)
                         VALUES(?1, ?3, 'node-corr', '[]', 1, 'awaiting_decision', 1),
                               (?2, ?3, 'node-accept', '[]', 1, 'awaiting_decision', 1)",
                        params![step_corr.to_string(), step_accept.to_string(), run_id.to_string()],
                    )?;
                    tx.execute(
                        "INSERT INTO evidence(evidence_id, kind, run_id, snapshot_ref, object_hash, producer_id, observed_at_ms, schema_version, availability)
                         VALUES(?1, 'observation', ?2, 'snap:step', ?3, ?4, ?5, 1, 'available')",
                        params![
                            ev_run_step.to_string(),
                            run_id.to_string(),
                            ev_hash.as_prefixed_str(),
                            format!("agent:{N2_AGENT}"),
                            ts,
                        ],
                    )?;
                    Ok(())
                })
                .unwrap();

            let parked = seed_stalled_mission_and_goal_with_parked_wakeup(
                store,
                0x72b0_9911,
                0x72b0_9912,
                true,
            );
            let _ = parked;
        })
        .await;
    let parked_corr = InvocationId::from_u128(0x72b0_9911);

    assert!(
        daemon
            .daemon
            .as_ref()
            .unwrap()
            .select_packaged_worker(worker_script.clone())
    );
    let mut admin = daemon.connect(ClientKind::Cli, "audit-cli").await;

    // 1. IPC RequestCorrection MUST atomically re-arm BOTH mission & goal chains + unpark waiting_owner!
    let corr_rec = admin
        .send_command(&daemon.cmd(
            "RequestCorrection",
            Some(PROJECT_A),
            step_corr.as_uuid(),
            1,
            json!({
                "run_id": run_id,
                "step_id": step_corr,
                "instructions": "Fix step output per contract",
                "evidence_ids": [ev_run_step],
                "reason": "Contract mismatch observed"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(corr_rec.state, ReceiptState::Completed);

    // Wait for parked_corr to complete live (it must unpark immediately and consume 1 worker run -> completed!).
    let dl1 = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut corr_unparked_completed = false;
    while tokio::time::Instant::now() < dl1 {
        let proj = admin
            .query(&daemon.query(
                "GetInvocation",
                Some(PROJECT_A),
                json!({ "invocation_id": parked_corr }),
            ))
            .await
            .unwrap()
            .result;
        if proj.get("state").and_then(Value::as_str) == Some("completed") {
            corr_unparked_completed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        corr_unparked_completed,
        "RequestCorrection must atomically re-arm and unpark waiting_owner to completed"
    );

    {
        let conn = open_ro(daemon.data_root());
        for (sk, sid) in [
            ("mission", MISSION_HUMAN_LEADER_N1.to_string()),
            ("goal", GOAL_1.to_string()),
        ] {
            let (st, cum, last_prog): (String, i64, Option<String>) = conn
                .query_row(
                    "SELECT state, cumulative_turns, last_progress_event_id
                       FROM decision_chains WHERE subject_kind = ?1 AND subject_id = ?2",
                    params![sk, sid],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!(
                st, "open",
                "{sk} chain must be re-armed by RequestCorrection"
            );
            assert!(cum >= 8, "{sk} cumulative_turns never resets");
            assert!(
                last_prog.is_some(),
                "{sk} last_progress_event_id must be recorded"
            );
        }
        let active_alerts: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM alerts WHERE reason_code = 'NO_PROGRESS_LIMIT' AND state IN ('active', 'acknowledged')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(active_alerts, 0);
    }

    drop(admin);

    // 2. Put both chains back into stalled with a fresh waiting_owner wakeup, then issue IPC AcceptStep!
    daemon = daemon
        .restart_with_store_mutation(|store| {
            let _ = seed_stalled_mission_and_goal_with_parked_wakeup(
                store,
                0x72b0_9921,
                0x72b0_9922,
                true,
            );
        })
        .await;
    let parked_accept = InvocationId::from_u128(0x72b0_9921);

    assert!(
        daemon
            .daemon
            .as_ref()
            .unwrap()
            .select_packaged_worker(worker_script.clone())
    );
    let mut admin = daemon.connect(ClientKind::Cli, "audit-cli").await;
    let accept_rec = admin
        .send_command(&daemon.cmd(
            "AcceptStep",
            Some(PROJECT_A),
            step_accept.as_uuid(),
            1,
            json!({
                "run_id": run_id,
                "step_id": step_accept,
                "step_attempt": 1,
                "evidence_ids": [ev_run_step],
                "reason": "Verified passing contract output"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(accept_rec.state, ReceiptState::Completed);

    // Check atomicity immediately after AcceptStep returns (BEFORE or right as unparked wakeup settles):
    // StepAccepted MUST have cleared waiting_owner + rearmed both chains + resolved alerts in the single AcceptStep tx!
    {
        let conn = open_ro(daemon.data_root());
        let step_accept_ev_id: String = conn
            .query_row(
                "SELECT event_id FROM events WHERE event_type = 'StepAccepted' ORDER BY sequence DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        for (sk, sid) in [
            ("mission", MISSION_HUMAN_LEADER_N1.to_string()),
            ("goal", GOAL_1.to_string()),
        ] {
            let (st, last_prog): (String, Option<String>) = conn
                .query_row(
                    "SELECT state, last_progress_event_id
                       FROM decision_chains WHERE subject_kind = ?1 AND subject_id = ?2",
                    params![sk, sid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(st, "open", "{sk} chain must be re-armed by AcceptStep");
            assert_eq!(
                last_prog.as_deref(),
                Some(step_accept_ev_id.as_str()),
                "{sk} last_progress_event_id must point to StepAccepted event"
            );
        }
        let active_alerts: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM alerts WHERE reason_code = 'NO_PROGRESS_LIMIT' AND state IN ('active', 'acknowledged')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(active_alerts, 0);
        let cleared_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM events WHERE event_type = 'InvocationWaitCleared' AND aggregate_id = ?1",
                [parked_accept.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            cleared_count >= 1,
            "AcceptStep tx must emit InvocationWaitCleared for parked wakeup"
        );
    }

    let dl2 = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut accept_unparked_completed = false;
    while tokio::time::Instant::now() < dl2 {
        let proj = admin
            .query(&daemon.query(
                "GetInvocation",
                Some(PROJECT_A),
                json!({ "invocation_id": parked_accept }),
            ))
            .await
            .unwrap()
            .result;
        if proj.get("state").and_then(Value::as_str) == Some("completed") {
            accept_unparked_completed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        accept_unparked_completed,
        "AcceptStep must unpark waiting_owner and execute control wakeup live to completed"
    );

    drop(admin);
    daemon.shutdown().await;
}

// FUN-012 Fix 2: A crashed / killed control worker (EOF-timeout kill OR non-zero exit_code)
// MUST settle as `failed` (`InvocationFailed`), never `completed`, while still advancing
// `consecutive_turns` and releasing capacity.
#[tokio::test]
async fn fun_012_eof_timeout_kill_and_nonzero_exit_code_settle_control_worker_as_failed() {
    let script_dir = local_test_dir("w2b-eof-crash-worker").unwrap();
    let hang_script = script_dir.path().join("ctrl_hang_eof.py");
    let worker_log = script_dir.path().join("crash_starts.log");
    write_eof_hanging_control_worker_script(&hang_script, &worker_log);
    let _pid_guard = PidCleanupGuard {
        marker_file: worker_log.clone(),
    };

    let daemon = AuditDaemon::start().await;
    assert!(
        daemon
            .daemon
            .as_ref()
            .unwrap()
            .select_packaged_worker(hang_script.clone())
    );
    let mut admin = daemon.connect(ClientKind::Cli, "audit-cli").await;
    let conv_id = Uuid::from_u128(0x72b0_c501);

    let msg_rec = admin
        .send_command(&daemon.cmd(
            "SendHumanMessage",
            Some(PROJECT_A),
            conv_id,
            0,
            json!({
                "conversation_id": conv_id.to_string(),
                "mission_id": MISSION_HUMAN_LEADER_N1,
                "recipient_agent_id": N1_AGENT,
                "audience": "direct",
                "body": "Crash via EOF hang timeout"
            }),
        ))
        .await
        .unwrap();
    let msg_id = msg_rec
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("message:")
        .unwrap()
        .to_owned();

    let inv_deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut crashed_inv: Option<InvocationId> = None;
    let mut crashed_state = String::new();
    while tokio::time::Instant::now() < inv_deadline {
        if crashed_inv.is_none() {
            let msg: ConversationMessageProjection = decode_query(
                admin
                    .query(&daemon.query(
                        "GetMessage",
                        Some(PROJECT_A),
                        json!({ "message_id": msg_id }),
                    ))
                    .await
                    .unwrap(),
            );
            crashed_inv = msg.scheduled_invocation_id;
        }
        if let Some(inv) = crashed_inv {
            let proj = admin
                .query(&daemon.query(
                    "GetInvocation",
                    Some(PROJECT_A),
                    json!({ "invocation_id": inv }),
                ))
                .await
                .unwrap()
                .result;
            let st = proj.get("state").and_then(Value::as_str).unwrap_or("");
            if matches!(st, "completed" | "failed" | "cancelled") {
                crashed_state = st.to_owned();
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let crashed_inv = crashed_inv.expect("SendHumanMessage must schedule wakeup");
    assert_eq!(
        crashed_state, "failed",
        "EOF-timeout-killed control worker MUST settle as 'failed', NEVER 'completed'"
    );

    {
        let conn = open_ro(daemon.data_root());
        let exit_observed: bool = conn
            .query_row(
                "SELECT json_extract(payload_json, '$.process_exit_observed') = 0
                   FROM events
                  WHERE aggregate_id = ?1 AND event_type = 'InvocationReconciling'
                  ORDER BY sequence DESC LIMIT 1",
                [crashed_inv.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(exit_observed);
        let failed_ev: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM events WHERE aggregate_id = ?1 AND event_type = 'InvocationFailed'",
                [crashed_inv.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(failed_ev, 1);
        let attempt_state: String = conn
            .query_row(
                "SELECT state FROM invocation_attempts WHERE invocation_id = ?1 ORDER BY ordinal DESC LIMIT 1",
                [crashed_inv.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(attempt_state, "failed");
        let held_slots: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(amount), 0) FROM capacity_reservations WHERE state IN ('held', 'reconciling')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(held_slots, 0);
        let (consecutive, cumulative, reserved): (i64, i64, i64) = conn
            .query_row(
                "SELECT consecutive_turns, cumulative_turns, reserved_turns
                   FROM decision_chains WHERE subject_kind = 'mission' AND subject_id = ?1",
                [MISSION_HUMAN_LEADER_N1.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((consecutive, cumulative, reserved), (1, 1, 0));
    }

    drop(admin);

    // Part 2: Prove `exit_code: 1` in `InvocationReconciling` settles as `failed`, while `exit_code: 0` settles as `completed`.
    let daemon = daemon
        .restart_with_store_mutation(|store| {
            assert!(is_harness_progress_policy_registered());
            let policy = unleash_store::decisions::active_progress_policy();
            for (idx, code, expected_state, expected_event) in [
                (0_usize, 1_i64, "failed", "InvocationFailed"),
                (1_usize, 0_i64, "completed", "InvocationCompleted"),
            ] {
                let inv = InvocationId::from_u128(0x72b0_8700 + idx as u128);
                let wake_ev = Uuid::from_u128(0x72b0_8800 + idx as u128);
                let rec_ev = Uuid::from_u128(0x72b0_8900 + idx as u128);
                let obj_bytes = format!(r#"{{"exit_fixture":{idx}}}"#).into_bytes();
                let obj_hash = Sha256Digest::from_bytes(&obj_bytes);
                let handle = store
                    .prepare_object(PrepareObjectRequest {
                        object_hash: obj_hash,
                        byte_length: obj_bytes.len() as u64,
                        media_type: "application/json".to_owned(),
                        owner_kind: "evidence".to_owned(),
                        owner_id: format!("exit-fixture-{idx}"),
                    })
                    .unwrap();
                store.write_prepared_object_bytes(&handle, &obj_bytes).unwrap();
                store
                    .publish_object_reference(PublishObjectReferenceRequest {
                        object_hash: obj_hash,
                        pin_id: handle.pin_id,
                        object_generation: handle.object_generation,
                        owner_kind: "evidence".to_owned(),
                        owner_id: format!("exit-fixture-{idx}"),
                        source_field: "bundle".to_owned(),
                    })
                    .unwrap();

                store
                    .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                        let ts = now.as_i64();
                        let chain_id: String = tx.query_row(
                            "SELECT decision_chain_id FROM decision_chains WHERE subject_kind='mission' AND subject_id=?1",
                            [MISSION_HUMAN_LEADER_N1.to_string()],
                            |r| r.get(0),
                        )?;
                        let sess_id: String = tx.query_row(
                            "SELECT session_id FROM sessions WHERE agent_id = ?1 LIMIT 1",
                            [N1_AGENT.to_string()],
                            |r| r.get(0),
                        )?;
                        let bundle_hash = Sha256Digest::from_bytes(format!("exit-bundle-{idx}").as_bytes());
                        tx.execute(
                            "INSERT INTO context_manifests(manifest_id,session_id,base_session_revision,content_hash,schema_version,created_at_ms)
                             VALUES(?1,?2,0,?3,1,?4)",
                            params![inv.to_string(), sess_id, obj_hash.as_prefixed_str(), ts],
                        )?;
                        tx.execute(
                            "INSERT INTO effective_bundles(bundle_hash,schema_version,role_version_id,requested_model_profile_version_id,
                                allowed_model_policy_hash,initial_context_manifest_id,scope_id,scope_revision,content_object_hash)
                             VALUES(?1,1,'role.manager@1','model.manager@1',?2,?3,?4,0,?2)",
                            params![bundle_hash.as_prefixed_str(), obj_hash.as_prefixed_str(), inv.to_string(), MISSION_HUMAN_LEADER_N1.to_string()],
                        )?;
                        tx.execute(
                            "INSERT INTO events(event_id,stream_id,aggregate_type,aggregate_id,aggregate_revision,event_ordinal,event_type,
                                schema_version,project_id,actor_ref,actor_id,occurred_at_ms,recorded_at_ms,payload_json,payload_state,
                                payload_hash,sensitivity,causation_kind,causation_id,correlation_id)
                             SELECT ?1,stream_id,'invocation',?2,1,0,'ManagerWakeupQueued',1,?3,'system:manager-wakeup','system:manager-wakeup',
                                ?4,?4,?5,'full',?6,'project','external',?2,?1 FROM daemon_state WHERE singleton=1",
                            params![
                                wake_ev.to_string(),
                                inv.to_string(),
                                PROJECT_A.to_string(),
                                ts,
                                json!({ "decision_chain_id": chain_id, "subject_kind": "mission", "subject_id": MISSION_HUMAN_LEADER_N1 }).to_string(),
                                obj_hash.as_prefixed_str(),
                            ],
                        )?;
                        tx.execute(
                            "INSERT INTO invocations(invocation_id,agent_id,session_id,trigger_event_id,effective_bundle_hash,
                                context_manifest_id,state,wait_reason,admission_class,revision,created_at_ms,queued_at_ms)
                             VALUES(?1,?2,?3,?4,?5,?1,'reconciling',NULL,'control',2,?6,?6)",
                            params![inv.to_string(), N1_AGENT.to_string(), sess_id, wake_ev.to_string(), bundle_hash.as_prefixed_str(), ts],
                        )?;
                        tx.execute(
                            "INSERT INTO events(event_id,stream_id,aggregate_type,aggregate_id,aggregate_revision,event_ordinal,event_type,
                                schema_version,project_id,actor_ref,actor_id,occurred_at_ms,recorded_at_ms,payload_json,payload_state,
                                payload_hash,sensitivity,causation_kind,causation_id,correlation_id)
                             SELECT ?1,stream_id,'invocation',?2,2,0,'InvocationReconciling',1,?3,'system:worker','system:worker',
                                ?4,?4,?5,'full',?6,'project','external',?2,?1 FROM daemon_state WHERE singleton=1",
                            params![
                                rec_ev.to_string(),
                                inv.to_string(),
                                PROJECT_A.to_string(),
                                ts,
                                json!({ "reason": "worker_control_channel_closed", "process_exit_observed": true, "exit_code": code }).to_string(),
                                obj_hash.as_prefixed_str(),
                            ],
                        )?;
                        Ok(())
                    })
                    .unwrap();

                let settled = store
                    .settle_control_wakeup_on_channel_closed_with(inv, false, policy)
                    .unwrap();
                assert!(settled.is_some());

                store
                    .read_snapshot(move |conn, _| {
                        let st: String = conn.query_row(
                            "SELECT state FROM invocations WHERE invocation_id = ?1",
                            [inv.to_string()],
                            |r| r.get(0),
                        )?;
                        assert_eq!(st, expected_state);
                        let ev_cnt: i64 = conn.query_row(
                            "SELECT COUNT(*) FROM events WHERE aggregate_id = ?1 AND event_type = ?2",
                            params![inv.to_string(), expected_event],
                            |r| r.get(0),
                        )?;
                        assert_eq!(ev_cnt, 1);
                        Ok(())
                    })
                    .unwrap();
            }
        })
        .await;

    daemon.shutdown().await;
}

// FUN-012 int14: A real OS control worker exiting immediately with `exit(1)` after stdout EOF
// MUST record `process_exit_observed = true`, `exit_code = 1`, `abnormal_exit = true` in
// `InvocationReconciling` and settle as `failed` (`InvocationFailed`), NEVER `completed`.
#[tokio::test]
async fn fun_012_live_os_nonzero_exit_code_settles_control_worker_as_failed() {
    let script_dir = local_test_dir("w2b-live-exit1-worker").unwrap();
    let exit1_script = script_dir.path().join("ctrl_exit1.py");
    let worker_log = script_dir.path().join("exit1_starts.log");
    write_nonzero_exit_control_worker_script(&exit1_script, &worker_log, 1);
    let _pid_guard = PidCleanupGuard {
        marker_file: worker_log.clone(),
    };

    let daemon = AuditDaemon::start().await;
    assert!(
        daemon
            .daemon
            .as_ref()
            .unwrap()
            .select_packaged_worker(exit1_script.clone())
    );
    let mut admin = daemon.connect(ClientKind::Cli, "audit-cli").await;
    let conv_id = Uuid::from_u128(0x72b0_c601);

    let msg_rec = admin
        .send_command(&daemon.cmd(
            "SendHumanMessage",
            Some(PROJECT_A),
            conv_id,
            0,
            json!({
                "conversation_id": conv_id.to_string(),
                "mission_id": MISSION_HUMAN_LEADER_N1,
                "recipient_agent_id": N1_AGENT,
                "audience": "direct",
                "body": "Crash immediately with OS exit(1)"
            }),
        ))
        .await
        .unwrap();
    let msg_id = msg_rec
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("message:")
        .unwrap()
        .to_owned();

    let inv_deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut crashed_inv: Option<InvocationId> = None;
    let mut crashed_state = String::new();
    while tokio::time::Instant::now() < inv_deadline {
        if crashed_inv.is_none() {
            let msg: ConversationMessageProjection = decode_query(
                admin
                    .query(&daemon.query(
                        "GetMessage",
                        Some(PROJECT_A),
                        json!({ "message_id": msg_id }),
                    ))
                    .await
                    .unwrap(),
            );
            crashed_inv = msg.scheduled_invocation_id;
        }
        if let Some(inv) = crashed_inv {
            let proj = admin
                .query(&daemon.query(
                    "GetInvocation",
                    Some(PROJECT_A),
                    json!({ "invocation_id": inv }),
                ))
                .await
                .unwrap()
                .result;
            let st = proj.get("state").and_then(Value::as_str).unwrap_or("");
            if matches!(st, "completed" | "failed" | "cancelled") {
                crashed_state = st.to_owned();
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let crashed_inv = crashed_inv.expect("SendHumanMessage must schedule wakeup");
    assert_eq!(
        crashed_state, "failed",
        "real OS exit(1) control worker MUST settle as 'failed', NEVER 'completed'"
    );

    let conn = open_ro(daemon.data_root());
    let (exit_observed, exit_code, abnormal): (bool, Option<i64>, Option<bool>) = conn
        .query_row(
            "SELECT json_extract(payload_json, '$.process_exit_observed') = 1,
                    json_extract(payload_json, '$.exit_code'),
                    json_extract(payload_json, '$.abnormal_exit') = 1
               FROM events
              WHERE aggregate_id = ?1 AND event_type = 'InvocationReconciling'
              ORDER BY sequence DESC LIMIT 1",
            [crashed_inv.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert!(exit_observed);
    assert_eq!(exit_code, Some(1));
    assert_eq!(abnormal, Some(true));
    let failed_ev: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM events WHERE aggregate_id = ?1 AND event_type = 'InvocationFailed'",
            [crashed_inv.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(failed_ev, 1);

    drop(admin);
    daemon.shutdown().await;
}

async fn read_agent_rev_ipc(daemon: &AuditDaemon, client: &mut UnleashClient, aid: AgentId) -> u64 {
    let q = daemon.query("GetAgent", Some(PROJECT_A), json!({ "agent_id": aid }));
    client
        .query(&q)
        .await
        .unwrap()
        .result
        .get("revision")
        .and_then(Value::as_u64)
        .unwrap()
}

// FUN-011 Fix 3: Verify IPC RequestAgentReassignment enforces cycle, rank/depth,
// and succeeds when project-scoped N+2 sits under projectless global N+2 root.
#[tokio::test]
async fn fun_011_reparent_ipc_hierarchy_cycle_depth_and_global_n2_cap() {
    let mut daemon = AuditDaemon::start().await;
    let n2_global = AgentId::from_u128(0x72b0_0199);
    let m_leader_n0 = MissionId::from_u128(0x72b0_0391);
    let m_leader_n1_other = MissionId::from_u128(0x72b0_0392);
    let m_leader_n1_agent = MissionId::from_u128(0x72b0_0393);

    daemon = daemon
        .restart_with_store_mutation(move |store| {
            let auth = store.active_authority_generation().unwrap();
            let human_actor =
                ActorId::new(format!("uid:{}", unleash_platform::effective_uid())).unwrap();
            store
                .commit_command(CommitCommandRequest {
                    actor_id: human_actor.clone(),
                    envelope: CommandEnvelope {
                        protocol_version: ProtocolVersion,
                        request_id: RequestId::from_u128(901),
                        command_id: CommandId::from_u128(901),
                        authority_generation: auth,
                        actor_ref: None,
                        project_id: None,
                        aggregate_id: n2_global.as_uuid(),
                        expected_revision: Revision::INITIAL,
                        command_type: "CreateAgent".to_owned(),
                        payload: serde_json::Map::new(),
                    },
                    target_aggregate: AggregateKind::Agent,
                    operation_id: None,
                    receipt_state: ReceiptState::Completed,
                    result_ref: None,
                    retention_days_override: None,
                    fence_assertion: None,
                    mutation: CommandMutation::CreateAgent {
                        agent_id: n2_global,
                        level: AgentLevel::NPlus2,
                        organization_parent_id: None,
                        created_by_agent_id: None,
                        project_id: None,
                        state: AgentState::Active,
                    },
                    events: Vec::new(),
                    capacity_reservations: Vec::new(),
                    budget_reservations: Vec::new(),
                })
                .unwrap();

            for (idx, mid, leader) in [
                (902_u128, m_leader_n0, N0_EXISTING),
                (903_u128, m_leader_n1_other, N1_OTHER),
                (904_u128, m_leader_n1_agent, N1_AGENT),
            ] {
                store
                    .commit_command(CommitCommandRequest {
                        actor_id: human_actor.clone(),
                        envelope: CommandEnvelope {
                            protocol_version: ProtocolVersion,
                            request_id: RequestId::from_u128(idx),
                            command_id: CommandId::from_u128(idx),
                            authority_generation: auth,
                            actor_ref: None,
                            project_id: Some(PROJECT_A),
                            aggregate_id: mid.as_uuid(),
                            expected_revision: Revision::INITIAL,
                            command_type: "AssignMission".to_owned(),
                            payload: serde_json::Map::new(),
                        },
                        target_aggregate: AggregateKind::Mission,
                        operation_id: None,
                        receipt_state: ReceiptState::Accepted,
                        result_ref: None,
                        retention_days_override: None,
                        fence_assertion: None,
                        mutation: CommandMutation::CreateMission {
                            mission_id: mid,
                            goal_id: Some(GOAL_1),
                            project_id: PROJECT_A,
                            owner_principal_id: Some(human_actor.as_str().to_owned()),
                            owner_agent_id: None,
                            completion_policy: unleash_domain::CompletionPolicy::Human,
                            state: unleash_domain::MissionState::Active,
                        },
                        events: Vec::new(),
                        capacity_reservations: Vec::new(),
                        budget_reservations: Vec::new(),
                    })
                    .unwrap();
                store
                    .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                        tx.execute(
                            "UPDATE missions SET leader_agent_id = ?1 WHERE mission_id = ?2",
                            params![leader.to_string(), mid.to_string()],
                        )?;
                        Ok(())
                    })
                    .unwrap();
            }

            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                    tx.execute(
                        "UPDATE agents SET organization_parent_id = ?1 WHERE agent_id = ?2",
                        params![n2_global.to_string(), N2_AGENT.to_string()],
                    )?;
                    Ok(())
                })
                .unwrap();
        })
        .await;

    let mut admin = daemon.connect(ClientKind::Cli, "audit-cli").await;

    // 1. Cycle via IPC: N2_AGENT -> m_leader_n0 (leader N0_EXISTING, whose parent is N1_AGENT -> N2_AGENT) => DependencyCycle
    let n2_rev = read_agent_rev_ipc(&daemon, &mut admin, N2_AGENT).await;
    let cycle_err = expect_remote_error(
        admin
            .send_command(&daemon.cmd(
                "RequestAgentReassignment",
                Some(PROJECT_A),
                N2_AGENT.as_uuid(),
                n2_rev,
                json!({
                    "destination_mission_id": m_leader_n0,
                    "reason": "Cycle attempt via IPC"
                }),
            ))
            .await,
    );
    assert_eq!(cycle_err.code, ErrorCode::ContractViolation);
    assert_eq!(cycle_err.reason_code, Some(ReasonCode::DependencyCycle));

    // 2. Depth/leaf violation via IPC: N1_OTHER under leaf N0_EXISTING (N) => InvalidArgument (4th level / leaf parent forbidden)
    let n1_other_rev = read_agent_rev_ipc(&daemon, &mut admin, N1_OTHER).await;
    let depth_err = expect_remote_error(
        admin
            .send_command(&daemon.cmd(
                "RequestAgentReassignment",
                Some(PROJECT_A),
                N1_OTHER.as_uuid(),
                n1_other_rev,
                json!({
                    "destination_mission_id": m_leader_n0,
                    "reason": "Reparent under leaf N forbidden"
                }),
            ))
            .await,
    );
    assert_eq!(depth_err.code, ErrorCode::InvalidArgument);

    // 3. Invalid rank via IPC: N1_OTHER (N+1) under N1_AGENT (N+1) => InvalidArgument
    let rank_err = expect_remote_error(
        admin
            .send_command(&daemon.cmd(
                "RequestAgentReassignment",
                Some(PROJECT_A),
                N1_OTHER.as_uuid(),
                n1_other_rev,
                json!({
                    "destination_mission_id": m_leader_n1_agent,
                    "reason": "Equal rank parent forbidden"
                }),
            ))
            .await,
    );
    assert_eq!(rank_err.code, ErrorCode::InvalidArgument);

    // 4. Valid reparent under global N+2 cap: move N0_EXISTING (N) from N1_AGENT to N1_OTHER (N+1 -> N2_AGENT -> N2_GLOBAL)
    let n0_rev = read_agent_rev_ipc(&daemon, &mut admin, N0_EXISTING).await;
    let valid_rec = admin
        .send_command(&daemon.cmd(
            "RequestAgentReassignment",
            Some(PROJECT_A),
            N0_EXISTING.as_uuid(),
            n0_rev,
            json!({
                "destination_mission_id": m_leader_n1_other,
                "reason": "Valid reparent under global N+2 cap"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(valid_rec.state, ReceiptState::Accepted);

    drop(admin);
    daemon.shutdown().await;
}

#[tokio::test]
async fn t_v2_delegation_consumes_published_scope_and_refuses_stale_or_foreign_scope() {
    let daemon = AuditDaemon::start().await;
    let mut operator = daemon.connect(ClientKind::Gui, "audit-observer").await;
    let project: Value = decode_query(
        operator
            .query(&daemon.query("GetProject", Some(PROJECT_A), json!({})))
            .await
            .unwrap(),
    );
    let project_revision = project
        .get("revision")
        .expect("projection contains revision")
        .as_u64()
        .unwrap();
    let mission = MissionId::from_u128(0x72b0_9880);
    let assign = operator
        .send_command(&daemon.cmd(
            "AssignMission",
            Some(PROJECT_A),
            mission.as_uuid(),
            0,
            json!({
                "completion_policy":"human","state":"active",
                "scopes":{"implementation":{"kind":"project","revision":project_revision}}
            }),
        ))
        .await
        .unwrap();
    let scope = assign
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("mission-scope:")
        .unwrap();
    let n1 = AgentId::from_u128(0x72b0_9881);
    let payload = json!({
        "mode":"operator_delegation","level":"N+1","organization_parent_id":N2_AGENT,
        "mission_id":mission,"mission_revision":1,"owner_agent_id":N2_AGENT,
        "scope_ref":scope,"role_binding_ref":"binding-leader-1","objective":"Coordinate the exact published mission scope"
    });
    operator
        .send_command(&daemon.cmd(
            "CreateAgent",
            Some(PROJECT_A),
            n1.as_uuid(),
            0,
            payload.clone(),
        ))
        .await
        .unwrap();

    let mut revised = serde_json::Map::new();
    for field in [
        "name",
        "description",
        "weight",
        "primary_root_path",
        "sources",
        "repositories",
        "settings_json",
    ] {
        revised.insert(
            field.to_owned(),
            project
                .get(field)
                .expect("GetProject contains copied metadata field")
                .clone(),
        );
    }
    revised.insert(
        "description".to_owned(),
        json!("A public revision invalidates the previously retained project scope"),
    );
    // ReviseProject public exige des paramètres vides, contrairement au seed SQL ancien.
    revised.insert("settings_json".to_owned(), json!({}));
    operator
        .send_command(&daemon.cmd(
            "ReviseProject",
            Some(PROJECT_A),
            PROJECT_A.as_uuid(),
            project_revision,
            Value::Object(revised),
        ))
        .await
        .unwrap();
    let n = AgentId::from_u128(0x72b0_9882);
    let mut child = payload;
    *child.get_mut("level").expect("payload contains level") = json!("N");
    *child
        .get_mut("organization_parent_id")
        .expect("payload contains organization_parent_id") = json!(n1);
    *child
        .get_mut("role_binding_ref")
        .expect("payload contains role_binding_ref") = json!("binding-integrator-1");
    assert_eq!(
        expect_remote_error(
            operator
                .send_command(&daemon.cmd(
                    "CreateAgent",
                    Some(PROJECT_A),
                    n.as_uuid(),
                    0,
                    child.clone()
                ))
                .await
        )
        .code,
        ErrorCode::RevisionConflict
    );

    let fresh = MissionId::from_u128(0x72b0_9883);
    let assigned = operator
        .send_command(&daemon.cmd(
            "AssignMission",
            Some(PROJECT_A),
            fresh.as_uuid(),
            0,
            json!({
                "completion_policy":"human","state":"active",
                "scopes":{"implementation":{"kind":"project","revision":project_revision+1}}
            }),
        ))
        .await
        .unwrap();
    *child
        .get_mut("scope_ref")
        .expect("payload contains scope_ref") = json!(
        assigned
            .result_ref
            .as_deref()
            .unwrap()
            .strip_prefix("mission-scope:")
            .unwrap()
    );
    assert_eq!(
        expect_remote_error(
            operator
                .send_command(&daemon.cmd(
                    "CreateAgent",
                    Some(PROJECT_A),
                    n.as_uuid(),
                    0,
                    child.clone()
                ))
                .await
        )
        .code,
        ErrorCode::ContractViolation
    );
    *child
        .get_mut("mission_id")
        .expect("payload contains mission_id") = json!(fresh);
    operator
        .send_command(&daemon.cmd("CreateAgent", Some(PROJECT_A), n.as_uuid(), 0, child))
        .await
        .unwrap();
    let agent: Value = decode_query(
        operator
            .query(&daemon.query("GetAgent", Some(PROJECT_A), json!({"agent_id":n})))
            .await
            .unwrap(),
    );
    assert_eq!(agent.get("level").expect("projection contains level"), "N");
    assert_eq!(
        agent
            .get("organization_parent_id")
            .expect("projection contains organization_parent_id")
            .as_str()
            .expect("organization_parent_id is a string"),
        n1.to_string()
    );
    drop(operator);
    daemon.shutdown().await;
}
