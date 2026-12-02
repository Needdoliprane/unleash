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

use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use tempfile::TempDir;
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{
    AuthVerifierPort, AuthenticatedSession, DaemonConfig, DaemonHandle, DaemonStartOutcome,
    PeerUidAuthVerifier, UnleashDaemon,
};
use unleash_domain::{
    ActorId, AgentId, AgentLevel, AgentState, AuthorityGeneration, CommandId, EvidenceId, GoalId,
    InvocationId, MissionId, ProjectId, RequestId, Revision, Sha256Digest,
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

const EV_AVAIL: EvidenceId = EvidenceId::from_u128(0x72b0_0401);
const EV_UNAVAIL: EvidenceId = EvidenceId::from_u128(0x72b0_0402);
const EV_FOREIGN: EvidenceId = EvidenceId::from_u128(0x72b0_0403);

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
sys.stdout.buffer.close()
sys.exit(0)
"#,
        py = py.display(),
        log = started_log.to_string_lossy().as_ref(),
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

    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let ts = now.as_i64();
            let p_ref = format!("agent:{N2_AGENT}");
            tx.execute(
                "UPDATE object_records SET project_id = ?1 WHERE object_hash = ?2",
                params![PROJECT_A.to_string(), hash_a.as_prefixed_str()],
            )?;
            tx.execute(
                "UPDATE object_records SET project_id = ?1 WHERE object_hash = ?2",
                params![PROJECT_B.to_string(), hash_b.as_prefixed_str()],
            )?;
            tx.execute(
                "INSERT INTO evidence(evidence_id, kind, snapshot_ref, object_hash, producer_id, observed_at_ms, schema_version, availability)
                 VALUES (?1, 'observation', 'snap:avail', ?2, ?3, ?4, 1, 'available'),
                        (?5, 'observation', 'snap:unavail', ?2, ?3, ?4, 1, 'unavailable'),
                        (?6, 'observation', 'snap:foreign', ?7, ?3, ?4, 1, 'available')",
                params![
                    EV_AVAIL.to_string(),
                    hash_a.as_prefixed_str(),
                    p_ref,
                    ts,
                    EV_UNAVAIL.to_string(),
                    EV_FOREIGN.to_string(),
                    hash_b.as_prefixed_str(),
                ],
            )?;
            Ok(())
        })
        .unwrap();

    store.shutdown().unwrap();
}

// FUN-011 / T-F004-001 / T-F004-002 / REQ-ORCH-001 / REQ-ORCH-002
#[tokio::test]
async fn fun_011_direct_n2_delegation_creates_dormant_agent_and_enforces_atomic_hierarchy() {
    let daemon = AuditDaemon::start().await;
    let mut n2_client = daemon.connect(ClientKind::Cli, "agent-n2").await;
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
                    "scope_ref": "scope-bad-depth",
                    "role_binding_ref": "binding-worker",
                    "objective": "Création interdite au 4e niveau",
                    "evidence_bundle_id": EV_AVAIL.to_string()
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
                    "scope_ref": "scope-cycle",
                    "role_binding_ref": "binding-worker",
                    "objective": "Auto-cycle organisationnel interdit",
                    "evidence_bundle_id": EV_AVAIL.to_string()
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
                    "scope_ref": "scope-wrong-owner",
                    "role_binding_ref": "binding-worker",
                    "objective": "Double owner effectif interdit",
                    "evidence_bundle_id": EV_AVAIL.to_string()
                }),
            ))
            .await,
    );
    assert_ne!(err_cycle.reason_code, err_fourth_level.reason_code);
    assert_ne!(err_cycle.message, err_wrong_owner.message);
    assert_ne!(err_fourth_level.message, err_wrong_owner.message);

    // Negative 4: Stale mission_revision MUST fail with RevisionConflict.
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
                    "scope_ref": "scope-stale",
                    "role_binding_ref": "binding-worker",
                    "objective": "Révision mission périmée",
                    "evidence_bundle_id": EV_AVAIL.to_string(),
                    "mission_revision": 99
                }),
            ))
            .await,
    );
    assert_eq!(err_stale_rev.code, ErrorCode::RevisionConflict);

    // Negative 5: N-level caller CANNOT delegate or create agents.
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
                    "scope_ref": "scope-n0",
                    "role_binding_ref": "binding-worker",
                    "objective": "Un agent N ne crée jamais d'agent",
                    "evidence_bundle_id": EV_AVAIL.to_string()
                }),
            ))
            .await,
    );
    assert_eq!(err_n0_caller.code, ErrorCode::CapabilityDenied);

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
                    "scope_ref": "scope-no-obj",
                    "role_binding_ref": "binding-worker",
                    "evidence_bundle_id": EV_AVAIL.to_string()
                }),
            ))
            .await,
    );
    assert_eq!(err_missing_obj.code, ErrorCode::InvalidArgument);

    // Negative 7: Unavailable / foreign evidence bundle MUST be refused.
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
                    "scope_ref": "scope-ev",
                    "role_binding_ref": "binding-worker",
                    "objective": "Bundle indisponible",
                    "evidence_bundle_id": EV_UNAVAIL.to_string()
                }),
            ))
            .await,
    );
    assert_eq!(err_unavail_ev.code, ErrorCode::ContractViolation);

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

    drop((n2_client, n0_client, observer_client, scoped_client));
    daemon.shutdown().await;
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

    let mut daemon = AuditDaemon::start().await;
    let conv_id = Uuid::from_u128(0x72b0_c001);
    let mut rev_cursor = 0_u64;

    // 4 rounds of alternating (N+1, N+2) turns = 8 consecutive non-progress turns through real IPC + scheduler_wakeup!
    for round in 0_usize..4_usize {
        assert!(
            daemon
                .daemon
                .as_ref()
                .unwrap()
                .select_packaged_worker(worker_script.clone())
        );
        let mut admin = daemon.connect(ClientKind::Cli, "audit-cli").await;
        let mut scheduled_invs = Vec::new();
        for (offset, recipient) in [(0_usize, N1_AGENT), (1_usize, N2_AGENT)] {
            let turn_num = round * 2 + offset + 1;
            let mut msg_cmd = daemon.cmd(
                "SendHumanMessage",
                Some(PROJECT_A),
                conv_id,
                rev_cursor,
                json!({
                    "conversation_id": conv_id.to_string(),
                    "mission_id": MISSION_HUMAN_LEADER_N1,
                    "recipient_agent_id": recipient,
                    "audience": "direct",
                    "body": format!("Manager turn {turn_num} without progress")
                }),
            );
            let rec = admin.send_command(&msg_cmd).await.unwrap();
            rev_cursor += 1;

            // Redeliver exact command_id to verify idempotent no double-count / no reset.
            msg_cmd.request_id = RequestId::from_u128(daemon.next_id());
            let replay = admin.send_command(&msg_cmd).await.unwrap();
            assert_eq!(replay.receipt_id, rec.receipt_id);

            let msg_id = rec
                .result_ref
                .as_deref()
                .unwrap()
                .strip_prefix("message:")
                .unwrap()
                .to_owned();

            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            let mut found_inv: Option<InvocationId> = None;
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
                    found_inv = Some(inv);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let Some(inv) = found_inv else {
                panic!(
                    "SendHumanMessage + scheduler_wakeup must link scheduled_invocation_id on turns 1..=8"
                );
            };
            scheduled_invs.push((inv, recipient));

            let expected_workers = turn_num;
            let w_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            while tokio::time::Instant::now() < w_deadline {
                if let Ok(raw) = std::fs::read_to_string(&worker_log)
                    && raw.lines().count() >= expected_workers
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        drop(admin);
        // Settle the 2 control turns without admissible progress via store restart mutation.
        daemon = daemon
            .restart_with_store_mutation(move |store| {
                // Verify decision_chains reserved both turns, then record non-progress turn outcomes.
                for (inv_id, _agent) in &scheduled_invs {
                    let rec = store
                        .record_decision_chain_turn_outcome(DecisionChainTurnOutcomeRequest {
                            subject_kind: "mission".to_owned(),
                            subject_id: MISSION_HUMAN_LEADER_N1.to_string(),
                            category: MANAGER_DECISION_CATEGORY.to_owned(),
                            project_id: Some(PROJECT_A),
                            invocation_id: *inv_id,
                            cost_micros: 1_250,
                            progress_event_id: None,
                            progress_kind: None,
                            finalize_invocation_as_completed: true,
                        })
                        .unwrap();
                    assert_eq!(rec.state, "open");
                }
            })
            .await;
    }

    // Verify `decision_chains` tracked all 8 non-progress turns and cumulative cost across N+1/N+2 alternation.
    {
        let conn = open_ro(daemon.data_root());
        let (state, consecutive, cumulative): (String, i64, i64) = conn
            .query_row(
                "SELECT state, consecutive_turns, cumulative_turns FROM decision_chains WHERE subject_kind = 'mission' AND subject_id = ?1",
                [MISSION_HUMAN_LEADER_N1.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(state, "open");
        assert_eq!(consecutive, 8);
        assert_eq!(cumulative, 8);
        let chain_rec = open_store_readonly_check(&conn, MISSION_HUMAN_LEADER_N1);
        assert_eq!(chain_rec, 10_000);
    }

    assert!(
        daemon
            .daemon
            .as_ref()
            .unwrap()
            .select_packaged_worker(worker_script.clone())
    );
    let mut admin = daemon.connect(ClientKind::Cli, "audit-cli").await;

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

    // Restart daemon cleanly & check durability across restart!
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

fn open_store_readonly_check(conn: &Connection, mission_id: MissionId) -> u64 {
    conn.query_row(
        "SELECT COALESCE(
            (SELECT CAST(json_extract(e.payload_json, '$.cumulative_cost_micros') AS INTEGER)
               FROM events e
               JOIN decision_chains dc ON dc.decision_chain_id = e.aggregate_id
              WHERE e.aggregate_type = 'decision_chain'
                AND dc.subject_kind = 'mission'
                AND dc.subject_id = ?1
                AND json_extract(e.payload_json, '$.cumulative_cost_micros') IS NOT NULL
              ORDER BY e.sequence DESC
              LIMIT 1),
            0
         )",
        [mission_id.to_string()],
        |r| r.get::<_, i64>(0),
    )
    .unwrap()
    .cast_unsigned()
}

async fn run_one_wakeup_turn_and_settle(
    daemon: AuditDaemon,
    (worker_script, worker_log): (&Path, &Path),
    conv_id: Uuid,
    rev_cursor: &mut u64,
    recipient: AgentId,
    expected_worker_count: usize,
    progress: Option<(Uuid, DecisionChainProgressKind)>,
) -> AuditDaemon {
    assert!(
        daemon
            .daemon
            .as_ref()
            .unwrap()
            .select_packaged_worker(worker_script.to_path_buf())
    );
    let mut admin = daemon.connect(ClientKind::Cli, "audit-cli").await;
    let rec = admin
        .send_command(&daemon.cmd(
            "SendHumanMessage",
            Some(PROJECT_A),
            conv_id,
            *rev_cursor,
            json!({
                "conversation_id": conv_id.to_string(),
                "mission_id": MISSION_HUMAN_LEADER_N1,
                "recipient_agent_id": recipient,
                "audience": "direct",
                "body": format!("Turn rev {}", *rev_cursor)
            }),
        ))
        .await
        .unwrap();
    *rev_cursor += 1;
    let msg_id = rec
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("message:")
        .unwrap()
        .to_owned();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut found_inv: Option<InvocationId> = None;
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
            found_inv = Some(inv);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let Some(inv) = found_inv else {
        panic!("expected scheduled_invocation_id");
    };

    let w_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < w_deadline {
        if let Ok(raw) = std::fs::read_to_string(worker_log)
            && raw.lines().count() >= expected_worker_count
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(admin);

    daemon
        .restart_with_store_mutation(move |store| {
            let (progress_event_id, progress_kind) = match progress {
                Some((ev, kind)) => (Some(ev), Some(kind)),
                None => (None, None),
            };
            store
                .record_decision_chain_turn_outcome(DecisionChainTurnOutcomeRequest {
                    subject_kind: "mission".to_owned(),
                    subject_id: MISSION_HUMAN_LEADER_N1.to_string(),
                    category: MANAGER_DECISION_CATEGORY.to_owned(),
                    project_id: Some(PROJECT_A),
                    invocation_id: inv,
                    cost_micros: 1_250,
                    progress_event_id,
                    progress_kind,
                    finalize_invocation_as_completed: true,
                })
                .unwrap();
        })
        .await
}

// FUN-012 / ADR-12: non-admissible never resets, admissible re-arms consecutive_turns without zeroing cumulative cost,
// and ReviseMission re-arms stalled chains cleanly while preserving cumulative counters.
#[tokio::test]
async fn fun_012_admissible_progress_and_human_revision_rearm_without_resetting_cumulative_cost() {
    let script_dir = local_test_dir("w2b-ctrl-rearm").unwrap();
    let worker_script = script_dir.path().join("ctrl_worker.py");
    let worker_log = script_dir.path().join("worker_starts.log");
    write_control_worker_script(&worker_script, &worker_log);
    let _pid_guard = PidCleanupGuard {
        marker_file: worker_log.clone(),
    };

    let mut daemon = AuditDaemon::start().await;
    let conv_id = Uuid::from_u128(0x72b0_c101);
    let mut rev_cursor = 0_u64;
    let mut workers_seen = 0_usize;

    // 3 non-progress turns -> consecutive = 3, cumulative = 3, cost = 3_750
    for _ in 0..3 {
        workers_seen += 1;
        daemon = run_one_wakeup_turn_and_settle(
            daemon,
            (&worker_script, &worker_log),
            conv_id,
            &mut rev_cursor,
            N1_AGENT,
            workers_seen,
            None,
        )
        .await;
    }

    // Turn 4 with NonAdmissible progress -> MUST NOT reset consecutive_turns!
    workers_seen += 1;
    daemon = run_one_wakeup_turn_and_settle(
        daemon,
        (&worker_script, &worker_log),
        conv_id,
        &mut rev_cursor,
        N2_AGENT,
        workers_seen,
        Some((
            Uuid::from_u128(0x72b0_e001),
            DecisionChainProgressKind::NonAdmissible,
        )),
    )
    .await;
    {
        let conn = open_ro(daemon.data_root());
        let (consec, cum): (i64, i64) = conn
            .query_row(
                "SELECT consecutive_turns, cumulative_turns FROM decision_chains WHERE subject_kind='mission' AND subject_id=?1",
                [MISSION_HUMAN_LEADER_N1.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(consec, 4);
        assert_eq!(cum, 4);
    }

    // Turn 5 with admissible StepTransitionWithEvidence -> consecutive = 0, cumulative = 5, cost = 6_250!
    workers_seen += 1;
    daemon = run_one_wakeup_turn_and_settle(
        daemon,
        (&worker_script, &worker_log),
        conv_id,
        &mut rev_cursor,
        N1_AGENT,
        workers_seen,
        Some((
            Uuid::from_u128(0x72b0_e002),
            DecisionChainProgressKind::StepTransitionWithEvidence,
        )),
    )
    .await;
    {
        let conn = open_ro(daemon.data_root());
        let (consec, cum): (i64, i64) = conn
            .query_row(
                "SELECT consecutive_turns, cumulative_turns FROM decision_chains WHERE subject_kind='mission' AND subject_id=?1",
                [MISSION_HUMAN_LEADER_N1.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(consec, 0);
        assert_eq!(cum, 5);
        assert_eq!(
            open_store_readonly_check(&conn, MISSION_HUMAN_LEADER_N1),
            6_250
        );
    }

    // 8 more non-progress turns reach the limit -> stall on next turn.
    for idx in 0..8 {
        workers_seen += 1;
        let rec = if idx % 2 == 0 { N2_AGENT } else { N1_AGENT };
        daemon = run_one_wakeup_turn_and_settle(
            daemon,
            (&worker_script, &worker_log),
            conv_id,
            &mut rev_cursor,
            rec,
            workers_seen,
            None,
        )
        .await;
    }

    assert!(
        daemon
            .daemon
            .as_ref()
            .unwrap()
            .select_packaged_worker(worker_script.clone())
    );
    let mut admin = daemon.connect(ClientKind::Cli, "audit-cli").await;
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
                "body": "Must stall after re-armed 8 turns"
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

    // Human intervenes via ReviseMission -> re-arms chain to open, resolves alert, preserves cumulative_turns=13 & cost=16_250.
    let revise_rec = admin
        .send_command(&daemon.cmd(
            "ReviseMission",
            Some(PROJECT_A),
            MISSION_HUMAN_LEADER_N1.as_uuid(),
            1,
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
        assert_eq!(cum, 13);
        assert_eq!(
            open_store_readonly_check(&conn, MISSION_HUMAN_LEADER_N1),
            16_250
        );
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

    // Post-rearm SendHumanMessage + wakeup runs normally (turn 14)!
    drop(admin);
    workers_seen += 1;
    daemon = run_one_wakeup_turn_and_settle(
        daemon,
        (&worker_script, &worker_log),
        conv_id,
        &mut rev_cursor,
        N1_AGENT,
        workers_seen,
        None,
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(&worker_log)
            .unwrap()
            .lines()
            .count(),
        14
    );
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
    let w_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < w_deadline {
        if let Ok(raw) = std::fs::read_to_string(&worker_log)
            && !raw.lines().collect::<Vec<_>>().is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        std::fs::read_to_string(&worker_log)
            .unwrap()
            .lines()
            .count(),
        1
    );
    daemon.shutdown().await;
}
