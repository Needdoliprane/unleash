// SPDX-License-Identifier: Apache-2.0
//! T-V1-IPC-3B-B: end-to-end integration tests on a real Unix daemon socket
//! covering all 34 `missions_conv` operations (20 queries + 14 commands).
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing,
    reason = "Setup and assertions in an isolated real-daemon UDS test suite"
)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{
    AuthVerifierPort, AuthenticatedSession, DaemonConfig, DaemonHandle, DaemonStartOutcome,
    PeerUidAuthVerifier, UnleashDaemon,
};
use unleash_domain::{
    ActorId, AgentId, AgentLevel, AgentState, AuthorityGeneration, CommandId, CompletionPolicy,
    DaemonMode, DraftId, EvidenceId, GoalId, GoalState, InvocationId, ManifestId, MissionId,
    MissionState, ProjectId, ReceiptId, RequestId, Revision, RunId, Sha256Digest, StepId,
};
use unleash_platform::effective_uid;
use unleash_protocol::dto::{
    ConnectorAccessMode, ConnectorOwnerType, ConversationDetailResponse,
    ConversationMessageProjection, DecisionProjection, DependencyProjection, DependencyState,
    GoalProjection, GuidedSetupDraftProjection, GuidedSetupValidationProjection,
    GuidedSetupValidationStatus, InvocationManifestProjection, ListAgentsResponse,
    ListAssignmentsResponse, ListConversationsResponse, ListDecisionsResponse,
    ListDependenciesResponse, ListGoalsResponse, ListGuidedTemplatesResponse,
    ListInvocationsResponse, ListMissionsResponse, MessageAudience, MissionProjection,
    RevisionPolicy, SearchConversationsResponse, SetupPreviewProjection,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, EventCausationKind, HelloRequest, IpcError,
    ProtocolVersion, QueryEnvelope, QueryResponse, ReasonCode, ReceiptState, Sensitivity,
};
use unleash_store::conversations::{
    ConversationSubjectKind, InterruptionTarget, MessageAudience as StoreMessageAudience,
    RequestInterruptionRequest, SendHumanMessageRequest,
};
use unleash_store::{
    AggregateKind, CommandMutation, CommitCommandRequest, EventAppendSpec, PrepareObjectRequest,
    PublishObjectReferenceRequest, StoreConfig, UnleashStore, WriteCriticality,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

const PROJECT_A: ProjectId = ProjectId::from_u128(0x3bb0_0001);
const PROJECT_B: ProjectId = ProjectId::from_u128(0x3bb0_0002);

const N2_GLOBAL: AgentId = AgentId::from_u128(0x3bb0_0101);
const N2_A: AgentId = AgentId::from_u128(0x3bb0_0102);
const N1_A: AgentId = AgentId::from_u128(0x3bb0_0103);
const N0_A: AgentId = AgentId::from_u128(0x3bb0_0104);
const N1_B: AgentId = AgentId::from_u128(0x3bb0_0105);

const INV_A_ACTIVE: InvocationId = InvocationId::from_u128(0x3bb0_0201);
const INV_A_DONE: InvocationId = InvocationId::from_u128(0x3bb0_0202);
const INV_B_DONE: InvocationId = InvocationId::from_u128(0x3bb0_0203);

const ATT_A_RUNNING: Uuid = Uuid::from_u128(0x3bb0_0301);
const ATT_A_ENDED: Uuid = Uuid::from_u128(0x3bb0_0302);
const ATT_B_ENDED: Uuid = Uuid::from_u128(0x3bb0_0303);

const MANIFEST_A_CTX: ManifestId = ManifestId::from_u128(0x3bb0_0401);
const MANIFEST_B_CTX: ManifestId = ManifestId::from_u128(0x3bb0_0402);
const CALL_MANIFEST_A: ManifestId = ManifestId::from_u128(0x3bb0_0403);
const CALL_MANIFEST_B: ManifestId = ManifestId::from_u128(0x3bb0_0404);
const MODEL_CALL_A_UUID: Uuid = Uuid::from_u128(0x3bb0_0405);
const MODEL_CALL_B_UUID: Uuid = Uuid::from_u128(0x3bb0_0406);

const STEP_A_OK: StepId = StepId::from_u128(0x3bb0_0501);
const STEP_A_UNKNOWN: StepId = StepId::from_u128(0x3bb0_0502);
const RUN_A_OP: RunId = RunId::from_u128(0x3bb0_0511);
const EV_A_CORR: EvidenceId = EvidenceId::from_u128(0x3bb0_0521);
const EV_A_UNAVAIL: EvidenceId = EvidenceId::from_u128(0x3bb0_0522);
const EV_B_FOREIGN: EvidenceId = EvidenceId::from_u128(0x3bb0_0523);
const CP_A_OK: &str = "cp-3bb-a-ok";
const CP_B_FOREIGN: &str = "cp-3bb-b-foreign";

const MISSION_B: MissionId = MissionId::from_u128(0x3bb0_0601);
const GOAL_B: GoalId = GoalId::from_u128(0x3bb0_0602);
const DEP_B: Uuid = Uuid::from_u128(0x3bb0_0603);
const CONV_B: Uuid = Uuid::from_u128(0x3bb0_0604);
const MSG_B: Uuid = Uuid::from_u128(0x3bb0_0605);
const DECISION_B: Uuid = Uuid::from_u128(0x3bb0_0606);

struct ProjectScopedVerifier;

impl AuthVerifierPort for ProjectScopedVerifier {
    fn authenticate_peer(
        &self,
        peer: unleash_platform::PeerCredentials,
        hello: &HelloRequest,
    ) -> Result<AuthenticatedSession, IpcError> {
        let mut session = PeerUidAuthVerifier.authenticate_peer(peer, hello)?;
        if hello.client_kind == ClientKind::Tui {
            session.allowed_projects = Some([PROJECT_A].into_iter().collect());
        }
        if hello.client_version == "fresh-unregistered-actor" {
            let fresh = "uid:fresh-unregistered-3bb";
            fresh.clone_into(&mut session.actor_ref);
            session.actor_id = ActorId::new(fresh).unwrap();
        }
        Ok(session)
    }
}

struct TestDaemon {
    rdv_guard: TempDir,
    data_guard: TempDir,
    daemon: DaemonHandle,
    socket: PathBuf,
    auth: AuthorityGeneration,
    seq: AtomicU64,
}

impl TestDaemon {
    async fn start_with_seed(seed_mode: SeedMode) -> Self {
        let rdv = local_test_dir("ipc-3bb-rdv").unwrap();
        std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let data = local_test_dir("ipc-3bb-data").unwrap();
        let data_path = data.path().to_path_buf();
        tokio::task::spawn_blocking(move || seed_store(&data_path, seed_mode))
            .await
            .unwrap();

        let DaemonStartOutcome::Started(daemon) = UnleashDaemon::start(DaemonConfig {
            data_root: Some(data.path().to_path_buf()),
            rendezvous_dir: Some(rdv.path().to_path_buf()),
            auth_verifier: Arc::new(ProjectScopedVerifier),
            ..DaemonConfig::default()
        })
        .await
        .unwrap() else {
            panic!("isolated test daemon must own its private authority");
        };
        let socket = daemon.socket_path().to_path_buf();
        let admin = UnleashClient::connect(ClientConfig::new(
            socket.clone(),
            ClientKind::Cli,
            "3bb-bootstrap",
        ))
        .await
        .unwrap();
        let auth = admin.hello().authority_generation;
        drop(admin);

        Self {
            rdv_guard: rdv,
            data_guard: data,
            daemon,
            socket,
            auth,
            seq: AtomicU64::new(100_000),
        }
    }

    async fn connect(&self, kind: ClientKind) -> UnleashClient {
        UnleashClient::connect(ClientConfig::new(
            self.socket.clone(),
            kind,
            "ipc-3bb-suite",
        ))
        .await
        .unwrap()
    }

    fn data_root(&self) -> &Path {
        self.data_guard.path()
    }

    fn next_id(&self) -> u128 {
        u128::from(self.seq.fetch_add(1, Ordering::Relaxed))
    }

    fn query(
        &self,
        query_type: &str,
        project_id: Option<ProjectId>,
        payload: Value,
    ) -> QueryEnvelope {
        let Value::Object(map) = payload else {
            panic!("query payload must be a JSON object");
        };
        QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(self.next_id()),
            query_type: query_type.to_owned(),
            project_id,
            payload: map,
        }
    }

    fn cmd(
        &self,
        command_type: &str,
        project_id: Option<ProjectId>,
        aggregate_id: Uuid,
        expected_revision: u64,
        payload: Value,
    ) -> CommandEnvelope {
        let Value::Object(map) = payload else {
            panic!("command payload must be a JSON object");
        };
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
            payload: map,
        }
    }

    async fn shutdown(self) {
        self.daemon
            .shutdown_graceful("ipc-3bb-test-complete")
            .await
            .unwrap();
    }

    async fn restart_with_store_mutation<F>(self, mutate: F) -> Self
    where
        F: FnOnce(&UnleashStore) + Send + 'static,
    {
        self.daemon
            .shutdown_graceful("ipc-3bb-test-mutate")
            .await
            .unwrap();
        let data_path = self.data_guard.path().to_path_buf();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(StoreConfig::new(&data_path)).unwrap();
            mutate(&store);
            store.shutdown().unwrap();
        })
        .await
        .unwrap();

        let DaemonStartOutcome::Started(daemon) = UnleashDaemon::start(DaemonConfig {
            data_root: Some(self.data_guard.path().to_path_buf()),
            rendezvous_dir: Some(self.rdv_guard.path().to_path_buf()),
            auth_verifier: Arc::new(ProjectScopedVerifier),
            ..DaemonConfig::default()
        })
        .await
        .unwrap() else {
            panic!("isolated test daemon must reacquire its private authority");
        };
        let socket = daemon.socket_path().to_path_buf();
        let admin = UnleashClient::connect(ClientConfig::new(
            socket.clone(),
            ClientKind::Cli,
            "3bb-bootstrap",
        ))
        .await
        .unwrap();
        let auth = admin.hello().authority_generation;
        drop(admin);
        Self {
            rdv_guard: self.rdv_guard,
            data_guard: self.data_guard,
            daemon,
            socket,
            auth,
            seq: self.seq,
        }
    }
}

fn read_only_query_i64(data_root: &Path, sql: &str, param: &str) -> i64 {
    let db_path = StoreConfig::new(data_root).db_path;
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.query_row(sql, [param], |r| r.get(0)).unwrap()
}

fn read_only_count(data_root: &Path, sql: &str) -> i64 {
    let db_path = StoreConfig::new(data_root).db_path;
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn read_only_count_runs(data_root: &Path) -> i64 {
    read_only_count(data_root, "SELECT COUNT(*) FROM workflow_runs")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SeedMode {
    VirginGuidedSetup,
    FullFixture,
}

struct SeedCtx<'a> {
    store: &'a UnleashStore,
    auth: AuthorityGeneration,
    actor: &'a ActorId,
}

impl SeedCtx<'_> {
    fn commit(
        &self,
        seq: u128,
        cmd_type: &str,
        agg_kind: AggregateKind,
        project_id: Option<ProjectId>,
        aggregate_id: Uuid,
        mutation: CommandMutation,
    ) -> ReceiptId {
        let out = self
            .store
            .commit_command(CommitCommandRequest {
                actor_id: self.actor.clone(),
                envelope: CommandEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(seq),
                    command_id: CommandId::from_u128(seq),
                    authority_generation: self.auth,
                    actor_ref: None,
                    project_id,
                    aggregate_id,
                    expected_revision: Revision::INITIAL,
                    command_type: cmd_type.to_owned(),
                    payload: Map::new(),
                },
                target_aggregate: agg_kind,
                operation_id: None,
                receipt_state: ReceiptState::Completed,
                result_ref: None,
                retention_days_override: None,
                fence_assertion: None,
                mutation,
                events: Vec::new(),
                capacity_reservations: Vec::new(),
                budget_reservations: Vec::new(),
            })
            .unwrap();
        out.receipt().receipt_id
    }
}

fn publish_cas(store: &UnleashStore, owner_id: &str, bytes: &[u8]) -> Sha256Digest {
    let hash = Sha256Digest::from_bytes(bytes);
    let handle = store
        .prepare_object(PrepareObjectRequest {
            object_hash: hash,
            byte_length: bytes.len() as u64,
            media_type: "application/json".to_owned(),
            owner_kind: "evidence".to_owned(),
            owner_id: owner_id.to_owned(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&handle, bytes).unwrap();
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            object_hash: hash,
            pin_id: handle.pin_id,
            object_generation: handle.object_generation,
            owner_kind: "evidence".to_owned(),
            owner_id: owner_id.to_owned(),
            source_field: "fixture".to_owned(),
        })
        .unwrap();
    hash
}

fn seed_store(root: &Path, mode: SeedMode) {
    let store = UnleashStore::open(StoreConfig::new(root)).unwrap();
    let auth = store.active_authority_generation().unwrap();
    let actor_ref = format!("uid:{}", effective_uid());
    let actor = ActorId::new(actor_ref.clone()).unwrap();

    let ctx = SeedCtx {
        store: &store,
        auth,
        actor: &actor,
    };

    if mode == SeedMode::VirginGuidedSetup {
        // Seed only PROJECT_A for scoped guided-setup checks, leaving providers/repos virgin.
        let _ = ctx.commit(
            1,
            "CreateProject",
            AggregateKind::Project,
            Some(PROJECT_A),
            PROJECT_A.as_uuid(),
            CommandMutation::CreateProject {
                project_id: PROJECT_A,
                name: "Guided Project A".to_owned(),
                weight: 1,
            },
        );
        store.shutdown().unwrap();
        return;
    }

    for (i, pid, name) in [(1, PROJECT_A, "Project A"), (2, PROJECT_B, "Project B")] {
        let _ = ctx.commit(
            i,
            "CreateProject",
            AggregateKind::Project,
            Some(pid),
            pid.as_uuid(),
            CommandMutation::CreateProject {
                project_id: pid,
                name: name.to_owned(),
                weight: 1,
            },
        );
    }

    for (i, aid, pid, parent, level) in [
        (3, N2_GLOBAL, None, None, AgentLevel::NPlus2),
        (
            4,
            N2_A,
            Some(PROJECT_A),
            Some(N2_GLOBAL),
            AgentLevel::NPlus2,
        ),
        (5, N1_A, Some(PROJECT_A), Some(N2_A), AgentLevel::NPlus1),
        (6, N0_A, Some(PROJECT_A), Some(N1_A), AgentLevel::N),
        (
            7,
            N1_B,
            Some(PROJECT_B),
            Some(N2_GLOBAL),
            AgentLevel::NPlus1,
        ),
    ] {
        let _ = ctx.commit(
            i,
            "CreateAgent",
            AggregateKind::Agent,
            pid,
            aid.as_uuid(),
            CommandMutation::CreateAgent {
                agent_id: aid,
                level,
                organization_parent_id: parent,
                created_by_agent_id: parent,
                project_id: pid,
                state: AgentState::Dormant,
            },
        );
    }

    let actor_for_principal = actor_ref.clone();
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            tx.execute(
                "INSERT OR IGNORE INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                 VALUES (?1, 'user', ?1, 'active', ?2)",
                params![actor_for_principal, now.as_i64()],
            )?;
            Ok(())
        })
        .unwrap();

    let blob_hash = publish_cas(&store, "fixture:3bb", br#"{"fixture":"3bb"}"#);
    let receipt_seed = ctx.commit(
        8,
        "CreateGoal",
        AggregateKind::Goal,
        Some(PROJECT_B),
        GOAL_B.as_uuid(),
        CommandMutation::CreateGoal {
            goal_id: GOAL_B,
            project_id: PROJECT_B,
            owner_principal_id: Some(actor_ref.clone()),
            owner_agent_id: None,
            completion_policy: CompletionPolicy::Human,
            definition_ref: "def.goal.b".to_owned(),
        },
    );

    let daemon = store.daemon_state().unwrap();
    let actor_for_tx = actor_ref.clone();
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            let ts = now.as_i64();

            // Open session IDs for agents N0_A and N1_B
            let sess_a: String = tx.query_row(
                "SELECT session_id FROM sessions WHERE agent_id = ?1 AND state = 'open'",
                [N0_A.to_string()],
                |r| r.get(0),
            )?;
            let sess_b: String = tx.query_row(
                "SELECT session_id FROM sessions WHERE agent_id = ?1 AND state = 'open'",
                [N1_B.to_string()],
                |r| r.get(0),
            )?;

            // Missions in PROJECT_B + run + steps for PROJECT_A later
            let m_b_2 = MissionId::from_u128(0x3bb0_0609);
            for (mid, rev_seed) in [(MISSION_B, 1), (m_b_2, 1)] {
                let _ = rev_seed;
                tx.execute(
                    "INSERT INTO missions(mission_id, goal_id, project_id, owner_kind, owner_user_id,
                        owner_agent_id, completion_policy, leader_agent_id, worktree_id, state, revision)
                     VALUES (?1, ?2, ?3, 'user', ?4, NULL, 'human', ?5, NULL, 'active', 1)",
                    params![
                        mid.to_string(),
                        GOAL_B.to_string(),
                        PROJECT_B.to_string(),
                        actor_for_tx,
                        N1_B.to_string(),
                    ],
                )?;
            }

            // Events + context_manifests + effective_bundles + invocations + attempts + model_calls + manifests
            let ev_a = Uuid::from_u128(0x3bb0_0701).to_string();
            let ev_b = Uuid::from_u128(0x3bb0_0702).to_string();
            let ev_empty_hash = Sha256Digest::from_bytes(b"{}").as_prefixed_str();
            for (ev, agg, pid) in [
                (&ev_a, INV_A_ACTIVE.to_string(), PROJECT_A.to_string()),
                (&ev_b, INV_B_DONE.to_string(), PROJECT_B.to_string()),
            ] {
                tx.execute(
                    "INSERT INTO events(event_id,stream_id,aggregate_type,aggregate_id,aggregate_revision,
                        event_ordinal,event_type,schema_version,project_id,actor_ref,actor_id,
                        occurred_at_ms,recorded_at_ms,payload_json,payload_state,payload_hash,sensitivity,
                        causation_kind,causation_id,correlation_id)
                     VALUES (?1,?2,'invocation',?3,1,0,'InvocationQueued',1,?4,?5,?5,
                        ?6,?6,'{}','full',?7,'project','external',?1,?1)",
                    params![ev, daemon.stream_id.to_string(), agg, pid, actor_for_tx, ts, ev_empty_hash],
                )?;
            }

            tx.execute(
                "INSERT INTO context_manifests(manifest_id,session_id,base_session_revision,content_hash,schema_version,created_at_ms)
                 VALUES (?1,?2,0,?3,1,?4)",
                params![MANIFEST_A_CTX.to_string(), sess_a, blob_hash.as_prefixed_str(), ts],
            )?;
            tx.execute(
                "INSERT INTO context_manifests(manifest_id,session_id,base_session_revision,content_hash,schema_version,created_at_ms)
                 VALUES (?1,?2,0,?3,1,?4)",
                params![MANIFEST_B_CTX.to_string(), sess_b, blob_hash.as_prefixed_str(), ts],
            )?;
            tx.execute(
                "INSERT INTO effective_bundles(bundle_hash,schema_version,role_version_id,
                    requested_model_profile_version_id,allowed_model_policy_hash,
                    initial_context_manifest_id,scope_id,scope_revision,content_object_hash)
                 VALUES (?1,1,'role.dev@1','profile.local@1',?1,?2,'scope.default',0,?1)",
                params![blob_hash.as_prefixed_str(), MANIFEST_A_CTX.to_string()],
            )?;

            tx.execute(
                "INSERT INTO invocations(invocation_id,agent_id,session_id,trigger_event_id,
                    effective_bundle_hash,context_manifest_id,state,admission_class,revision,created_at_ms)
                 VALUES (?1,?2,?3,?4,?5,?6,'running','work',1,?7)",
                params![
                    INV_A_ACTIVE.to_string(),
                    N0_A.to_string(),
                    sess_a,
                    ev_a,
                    blob_hash.as_prefixed_str(),
                    MANIFEST_A_CTX.to_string(),
                    ts
                ],
            )?;
            tx.execute(
                "INSERT INTO invocations(invocation_id,agent_id,session_id,trigger_event_id,
                    effective_bundle_hash,context_manifest_id,state,admission_class,revision,created_at_ms,terminal_at_ms)
                 VALUES (?1,?2,?3,?4,?5,?6,'completed','work',2,?7,?7)",
                params![
                    INV_A_DONE.to_string(),
                    N0_A.to_string(),
                    sess_a,
                    ev_a,
                    blob_hash.as_prefixed_str(),
                    MANIFEST_A_CTX.to_string(),
                    ts.saturating_sub(50)
                ],
            )?;
            tx.execute(
                "INSERT INTO invocations(invocation_id,agent_id,session_id,trigger_event_id,
                    effective_bundle_hash,context_manifest_id,state,admission_class,revision,created_at_ms,terminal_at_ms)
                 VALUES (?1,?2,?3,?4,?5,?6,'completed','work',2,?7,?7)",
                params![
                    INV_B_DONE.to_string(),
                    N1_B.to_string(),
                    sess_b,
                    ev_b,
                    blob_hash.as_prefixed_str(),
                    MANIFEST_B_CTX.to_string(),
                    ts.saturating_sub(25)
                ],
            )?;

            tx.execute(
                "INSERT INTO invocation_attempts(attempt_id,invocation_id,ordinal,authority_generation,daemon_epoch,fence,state,started_at_ms)
                 VALUES (?1,?2,1,?3,1,1,'running',?4)",
                params![ATT_A_RUNNING.to_string(), INV_A_ACTIVE.to_string(), daemon.authority_generation.to_string(), ts],
            )?;
            tx.execute(
                "INSERT INTO invocation_attempts(attempt_id,invocation_id,ordinal,authority_generation,daemon_epoch,fence,state,started_at_ms,ended_at_ms)
                 VALUES (?1,?2,1,?3,1,1,'ended',?4,?4)",
                params![ATT_A_ENDED.to_string(), INV_A_DONE.to_string(), daemon.authority_generation.to_string(), ts],
            )?;
            tx.execute(
                "INSERT INTO invocation_attempts(attempt_id,invocation_id,ordinal,authority_generation,daemon_epoch,fence,state,started_at_ms,ended_at_ms)
                 VALUES (?1,?2,1,?3,1,1,'ended',?4,?4)",
                params![ATT_B_ENDED.to_string(), INV_B_DONE.to_string(), daemon.authority_generation.to_string(), ts],
            )?;

            // Actions + model_calls + model_call_manifests for A and B
            let act_a = Uuid::from_u128(0x3bb0_0711).to_string();
            let act_b = Uuid::from_u128(0x3bb0_0712).to_string();
            for (act, inv, att, pid) in [
                (&act_a, INV_A_ACTIVE.to_string(), ATT_A_RUNNING.to_string(), PROJECT_A.to_string()),
                (&act_b, INV_B_DONE.to_string(), ATT_B_ENDED.to_string(), PROJECT_B.to_string()),
            ] {
                tx.execute(
                    "INSERT INTO actions(action_id,origin_kind,invocation_id,attempt_id,action_type,payload_hash,
                        policy_revision,authority_generation,daemon_epoch,fence,state,reconcile_strategy,revision,created_at_ms,project_id)
                     VALUES (?1,'invocation',?2,?3,'model.call',?4,1,?5,1,1,'observed_success','read_only_retryable',1,?6,?7)",
                    params![act, inv, att, blob_hash.as_prefixed_str(), daemon.authority_generation.to_string(), ts, pid],
                )?;
            }
            let mc_a = MODEL_CALL_A_UUID.to_string();
            let mc_b = MODEL_CALL_B_UUID.to_string();
            tx.execute(
                "INSERT INTO model_calls(model_call_id,action_id,owner_kind,invocation_id,trigger_event_id,state,revision)
                 VALUES (?1,?2,'invocation',?3,?4,'completed',1)",
                params![mc_a, act_a, INV_A_ACTIVE.to_string(), ev_a],
            )?;
            tx.execute(
                "INSERT INTO model_calls(model_call_id,action_id,owner_kind,invocation_id,trigger_event_id,state,revision)
                 VALUES (?1,?2,'invocation',?3,?4,'completed',1)",
                params![mc_b, act_b, INV_B_DONE.to_string(), ev_b],
            )?;
            for (man_id, mc_id, ctx_id) in [
                (CALL_MANIFEST_A.to_string(), mc_a, MANIFEST_A_CTX.to_string()),
                (CALL_MANIFEST_B.to_string(), mc_b, MANIFEST_B_CTX.to_string()),
            ] {
                tx.execute(
                    "INSERT INTO model_call_manifests(manifest_id,model_call_id,manifest_kind,ordinal,context_manifest_id,
                        provider_id,resolved_model_id,capabilities_hash,allowed_model_policy_hash,
                        request_payload_hash,content_object_hash,created_at_ms,context_kind)
                     VALUES (?1,?2,'request',1,?3,'provider.local','model.local@1',?4,?4,?4,?4,?5,'invocation_context')",
                    params![man_id, mc_id, ctx_id, blob_hash.as_prefixed_str(), ts],
                )?;
            }

            // Connector assignments for PROJECT_A (2 entries for pagination) and PROJECT_B (1 entry)
            tx.execute(
                "INSERT INTO connector_accounts(connector_account_id,provider_kind,client_profile,principal_issuer,
                    principal_subject_type,principal_subject_id,binding_digest,auth_generation,consented_scopes_json,state,revision,created_at_ms,updated_at_ms)
                 VALUES ('acc-3bb','google_drive','internal_token','issuer.local','user',?1,?2,1,'[]','active',1,?3,?3)",
                params![actor_for_tx, blob_hash.as_prefixed_str(), ts],
            )?;
            tx.execute(
                "INSERT INTO connector_resources(resource_id,connector_account_id,provider_kind,resource_kind,
                    provider_object_id,title,access_state,permissions_observed_at_ms,updated_at_ms)
                 VALUES ('res-a','acc-3bb','google_drive','folder','drv-1','Specs A','accessible',?1,?1)",
                params![ts],
            )?;
            tx.execute(
                "INSERT INTO connector_assignments(assignment_id,connector_account_id,target_kind,resource_id,
                    owner_type,owner_id,access_mode,revision_policy,state,revision,created_at_ms,updated_at_ms)
                 VALUES ('asgn-a1','acc-3bb','resource','res-a','project',?1,'read_only','latest_at_activation','active',1,?2,?2)",
                params![PROJECT_A.to_string(), ts],
            )?;
            tx.execute(
                "INSERT INTO connector_assignments(assignment_id,connector_account_id,target_kind,scope_descriptor_json,
                    owner_type,owner_id,access_mode,revision_policy,state,revision,created_at_ms,updated_at_ms)
                 VALUES ('asgn-a2','acc-3bb','document_scope','{\"root\":\"/DocsA\"}','agent',?1,'read_snapshot_pinned','pinned_revision','active',1,?2,?3)",
                params![N0_A.to_string(), ts.saturating_sub(10), ts.saturating_sub(10)],
            )?;
            tx.execute(
                "INSERT INTO connector_assignments(assignment_id,connector_account_id,target_kind,scope_descriptor_json,
                    owner_type,owner_id,access_mode,revision_policy,state,revision,created_at_ms,updated_at_ms)
                 VALUES ('asgn-b1','acc-3bb','document_scope','{\"root\":\"/DocsB\"}','mission',?1,'read_only','latest_at_activation','active',1,?2,?2)",
                params![MISSION_B.to_string(), ts],
            )?;

            // PROJECT_B dependency, conversation, message, decision for ScopeDenied checks
            tx.execute(
                "INSERT INTO dependency_edges(dependency_id,project_id,producer_mission_id,consumer_mission_id,
                    expected_resource_ref,condition_json,state,revision,created_at_ms,updated_at_ms)
                 VALUES (?1,?2,?3,?4,'artifact:b.json','{}','pending',1,?5,?5)",
                params![DEP_B.to_string(), PROJECT_B.to_string(), MISSION_B.to_string(), m_b_2.to_string(), ts],
            )?;
            tx.execute(
                "INSERT INTO conversations(conversation_id,project_id,mission_id,subject_kind,subject_id,
                    title,participants_json,state,revision,created_at_ms,updated_at_ms)
                 VALUES (?1,?2,?3,'mission',?3,'Secret Thread B','[\"uid:admin\"]','open',1,?4,?4)",
                params![CONV_B.to_string(), PROJECT_B.to_string(), MISSION_B.to_string(), ts],
            )?;
            tx.execute(
                "INSERT INTO conversation_messages(message_id,conversation_id,sender_principal_id,recipient_agent_id,
                    audience,body_text,attachments_json,visible_to_n2,needs_processing,command_receipt_id,created_at_ms)
                 VALUES (?1,?2,?3,?4,'mission','Confidential Project B message','[]',1,0,?5,?6)",
                params![MSG_B.to_string(), CONV_B.to_string(), actor_for_tx, N1_B.to_string(), receipt_seed.to_string(), ts],
            )?;
            tx.execute(
                "INSERT INTO domain_decisions(decision_id,decision_kind,project_id,subject_kind,subject_id,
                    verdict,owner_epoch,reviewed_revision,reason,payload_json,decided_by_principal_id,command_receipt_id,created_at_ms)
                 VALUES (?1,'mission_decision',?2,'mission',?3,'rework',0,1,'B secret decision','{}',?4,?5,?6)",
                params![DECISION_B.to_string(), PROJECT_B.to_string(), MISSION_B.to_string(), actor_for_tx, receipt_seed.to_string(), ts],
            )?;

            // Published workflow_version + PROJECT_B evidence/checkpoint for zero-oracle checks
            tx.execute(
                "INSERT INTO workflow_versions(workflow_version_id,schema_version,visibility,content_hash,created_at_ms)
                 VALUES ('wf.3bb@1',1,'published',?1,?2)",
                params![blob_hash.as_prefixed_str(), ts],
            )?;
            let run_b_for = Uuid::from_u128(0x3bb0_0611).to_string();
            let step_b_for = Uuid::from_u128(0x3bb0_0612).to_string();
            tx.execute(
                "INSERT INTO workflow_runs(run_id,mission_id,workflow_version_id,purpose,selection_reason,effective_bundle_hash,state,revision,started_at_ms)
                 VALUES (?1,?2,'wf.3bb@1','operational','project B fixture',?3,'running',1,?4)",
                params![run_b_for, MISSION_B.to_string(), blob_hash.as_prefixed_str(), ts],
            )?;
            tx.execute(
                "INSERT INTO step_instances(step_id,run_id,definition_node_id,iteration_vector,step_attempt,state,revision)
                 VALUES (?1,?2,'node_b','[]',1,'running',1)",
                params![step_b_for, run_b_for],
            )?;
            tx.execute(
                "INSERT INTO evidence(evidence_id,kind,action_id,run_id,snapshot_ref,object_hash,producer_id,observed_at_ms,schema_version,availability)
                 VALUES (?1,'observation',NULL,?2,'snap-b',?3,?4,?5,1,'available')",
                params![EV_B_FOREIGN.to_string(), run_b_for, blob_hash.as_prefixed_str(), actor_for_tx, ts],
            )?;
            tx.execute(
                "INSERT INTO supervision_checkpoints(checkpoint_id,run_id,step_id,checkpoint_name,ordinal,observation_status,safe_to_continue,effect_state,state,revision,created_at_ms)
                 VALUES (?1,?2,?3,'cp_b',1,'observed',1,'none','open',1,?4)",
                params![CP_B_FOREIGN, run_b_for, step_b_for, ts],
            )?;

            Ok(())
        })
        .unwrap();

    store.shutdown().unwrap();
}

async fn send_query<T: serde::de::DeserializeOwned>(
    client: &mut UnleashClient,
    q: &QueryEnvelope,
) -> (QueryResponse, T) {
    let resp = client.query(q).await.unwrap();
    let typed: T = serde_json::from_value(resp.result.clone()).unwrap();
    (resp, typed)
}

// T-F004-007 / REQ-ORCH-007: the wire does not choose a new role on reassignment.
#[tokio::test]
async fn t_f004_007_reassignment_retains_exact_role_over_ipc_and_restart() {
    let source = MissionId::from_u128(0x7e100);
    let destination = MissionId::from_u128(0x7e101);
    let role = format!("role:project:{PROJECT_A}:reassignment@1");
    let role_for_seed = role.clone();
    let mut env = TestDaemon::start_with_seed(SeedMode::FullFixture)
        .await
        .restart_with_store_mutation(move |store| {
            let hash = publish_cas(store, "reassignment-role", br#"{"title":"Pinned role"}"#);
            let auth = store.active_authority_generation().unwrap();
            let author = format!("uid:{}",effective_uid());
            store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                for mission in [source,destination] {
                    tx.execute("INSERT INTO missions(mission_id,project_id,owner_kind,owner_user_id,completion_policy,leader_agent_id,state,revision) VALUES(?1,?2,'user',?3,'human',?4,'active',1)",params![mission.to_string(),PROJECT_A.to_string(),author,N1_A.to_string()])?;
                }
                tx.execute("INSERT INTO discovery_receipts(discovery_receipt_id,authority_generation,decision,content_hash,created_at_ms) VALUES('reassignment-discovery',?1,'create',?2,?3)",params![auth.to_string(),hash.to_string(),now.as_i64()])?;
                tx.execute("INSERT INTO registry_entries(entry_kind,scope_kind,scope_owner_key,entry_id,state,revision) VALUES('role','project',?1,'reassignment','active',1)",[PROJECT_A.to_string()])?;
                tx.execute("INSERT INTO evaluation_reports(evaluation_report_id,subject_kind,subject_id,required_checks,judge_policy,result,content_hash,created_at_ms) VALUES('reassignment-eval','role','reassignment','[]','fixture','passed',?1,?2)",params![hash.to_string(),now.as_i64()])?;
                tx.execute("INSERT INTO registry_versions(registry_version_id,entry_kind,scope_kind,scope_owner_key,entry_id,version,schema_version,content_hash,publication_state,author_principal_id,discovery_receipt_id,evaluation_report_id,published_at_ms) VALUES(?1,'role','project',?2,'reassignment',1,1,?3,'published',?4,'reassignment-discovery','reassignment-eval',?5)",params![role_for_seed,PROJECT_A.to_string(),hash.to_string(),author,now.as_i64()])?;
                tx.execute("INSERT INTO object_references(reference_id,object_hash,owner_kind,owner_id,source_field,state) VALUES('reassignment-role-ref',?1,'registry_version',?2,'content_hash','live')",params![hash.to_string(),role_for_seed])?;
                tx.execute("INSERT INTO mission_assignments(assignment_id,mission_id,agent_id,role_version_id,scope_id,scope_revision,assignment_epoch,state,revision) VALUES('original-reassignment',?1,?2,?3,'original-scope',7,4,'active',1)",params![source.to_string(),N0_A.to_string(),role_for_seed])?;
                Ok(())
            }).unwrap();
        })
        .await;
    let mut client = env.connect(ClientKind::Tui).await;
    let (_, before): (_, Value) = send_query(
        &mut client,
        &env.query("GetAgent", Some(PROJECT_A), json!({"agent_id":N0_A})),
    )
    .await;
    let expected_role = before["role_version_id"].clone();
    assert!(!expected_role.is_null());
    let command = env.cmd(
        "RequestAgentReassignment",
        Some(PROJECT_A),
        N0_A.as_uuid(),
        1,
        json!({
            "destination_mission_id":destination,"destination_scope_id":"destination-scope",
            "drain_policy":"safe_point","reason":"Keep the exact pinned role"
        }),
    );
    let receipt = client.send_command(&command).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    let (_, after): (_, Value) = send_query(
        &mut client,
        &env.query("GetAgent", Some(PROJECT_A), json!({"agent_id":N0_A})),
    )
    .await;
    assert_eq!(
        after["role_version_id"], expected_role,
        "reassignment lost the retained role"
    );
    let (_, listed): (_, ListAgentsResponse) = send_query(
        &mut client,
        &env.query("ListAgents", Some(PROJECT_A), json!({})),
    )
    .await;
    let moved = listed
        .items
        .iter()
        .find(|agent| agent.agent_id == N0_A)
        .unwrap();
    assert_eq!(
        serde_json::to_value(moved.role_version_id).unwrap(),
        expected_role
    );
    let assignment: (String, String, i64) = {
        let conn = Connection::open_with_flags(
            StoreConfig::new(env.data_root()).db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        conn.query_row("SELECT role_version_id,scope_id,assignment_epoch FROM mission_assignments WHERE agent_id=?1 AND state='active'",[N0_A.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap()
    };
    assert_eq!(assignment, (role, "destination-scope".to_owned(), 5));
    assert_eq!(client.send_command(&command).await.unwrap(), receipt);
    drop(client);
    env = env.restart_with_store_mutation(|_| {}).await;
    let mut client = env.connect(ClientKind::Tui).await;
    assert_eq!(client.send_command(&command).await.unwrap(), receipt);
    let (_, reopened): (_, Value) = send_query(
        &mut client,
        &env.query("GetAgent", Some(PROJECT_A), json!({"agent_id":N0_A})),
    )
    .await;
    assert_eq!(reopened["role_version_id"], expected_role);
    assert_eq!(
        read_only_query_i64(
            env.data_root(),
            "SELECT COUNT(*) FROM mission_assignments WHERE agent_id=?1",
            &N0_A.to_string()
        ),
        2
    );
    drop(client);
    env.shutdown().await;
}

fn expect_remote_err<T: std::fmt::Debug>(res: Result<T, ClientError>) -> IpcError {
    match res {
        Err(ClientError::Remote(err)) => err,
        other => panic!("expected Remote IpcError, got {other:?}"),
    }
}

fn assert_hidden_or_not_found_no_oracle<T: std::fmt::Debug>(
    foreign_res: Result<T, ClientError>,
    missing_res: Result<T, ClientError>,
    context: &str,
) {
    let foreign_err = expect_remote_err(foreign_res);
    let missing_err = expect_remote_err(missing_res);
    assert_eq!(
        foreign_err.code,
        ErrorCode::NotFoundOrHidden,
        "{context}: foreign expected NotFoundOrHidden, got {foreign_err:?}"
    );
    assert_eq!(
        foreign_err.reason_code, None,
        "{context}: foreign expected reason_code=None, got {foreign_err:?}"
    );
    assert_eq!(
        missing_err.code,
        ErrorCode::NotFoundOrHidden,
        "{context}: missing expected NotFoundOrHidden, got {missing_err:?}"
    );
    assert_eq!(
        missing_err.reason_code, None,
        "{context}: missing expected reason_code=None, got {missing_err:?}"
    );
    assert_eq!(
        foreign_err.message, missing_err.message,
        "{context}: existence oracle message mismatch ({foreign_err:?} vs {missing_err:?})"
    );
}

fn assert_err_code(
    res: Result<impl std::fmt::Debug, ClientError>,
    expected_code: ErrorCode,
    expected_reason: Option<ReasonCode>,
) {
    match res {
        Err(ClientError::Remote(err)) => {
            assert_eq!(
                err.code, expected_code,
                "unexpected error code: {err:?} (expected {expected_code:?})"
            );
            if let Some(reason) = expected_reason {
                assert_eq!(
                    err.reason_code,
                    Some(reason),
                    "unexpected reason_code: {err:?} (expected {reason:?})"
                );
            }
        }
        other => panic!("expected Remote({expected_code:?}/{expected_reason:?}), got {other:?}"),
    }
}

#[tokio::test]
async fn t_3b_b_goals_missions_agents_invocations_dependencies_and_control() {
    let mut env = TestDaemon::start_with_seed(SeedMode::FullFixture).await;
    let mut admin = env.connect(ClientKind::Cli).await;
    let mut scoped = env.connect(ClientKind::Tui).await;

    // 1. CreateGoal (+ replay with new request_id + spoofing refusal + invalid priority)
    let g1 = GoalId::from_u128(0x3bb1_0001);
    let g2 = GoalId::from_u128(0x3bb1_0002);

    let spoof_cmd = env.cmd(
        "CreateGoal",
        Some(PROJECT_A),
        g1.as_uuid(),
        0,
        json!({
            "title": "Spoofed Goal",
            "completion_policy": "human",
            "definition_ref": "def.spoof",
            "owner_kind": "user",
            "owner_id": "uid:someone-else"
        }),
    );
    assert_err_code(
        admin.send_command(&spoof_cmd).await,
        ErrorCode::CapabilityDenied,
        Some(ReasonCode::OperationNotAuthorized),
    );

    let mut create_g1 = env.cmd(
        "CreateGoal",
        Some(PROJECT_A),
        g1.as_uuid(),
        0,
        json!({
            "title": "Ship Wave 3B-B",
            "completion_policy": "human",
            "definition_ref": "def.ship.3bb",
            "criteria": ["all 34 ops wired", "all tests green"],
            "constraints": ["no unwrap"],
            "priority": 2
        }),
    );
    let rec_g1 = admin.send_command(&create_g1).await.unwrap();
    assert_eq!(rec_g1.state, ReceiptState::Completed);
    assert_eq!(
        rec_g1.result_ref.as_deref(),
        Some(format!("goal:{g1}").as_str())
    );

    create_g1.request_id = RequestId::from_u128(env.next_id());
    let rec_g1_replay = admin.send_command(&create_g1).await.unwrap();
    assert_eq!(rec_g1_replay.receipt_id, rec_g1.receipt_id);

    let create_g2 = env.cmd(
        "CreateGoal",
        Some(PROJECT_A),
        g2.as_uuid(),
        0,
        json!({
            "title": "Second Goal A",
            "completion_policy": "mechanical",
            "definition_ref": "def.second.a",
            "priority": 5
        }),
    );
    let _ = admin.send_command(&create_g2).await.unwrap();

    // 2. GetGoal & ListGoals (+ pagination + ScopeDenied on PROJECT_B goal)
    let (_, g1_proj): (_, GoalProjection) = send_query(
        &mut scoped,
        &env.query("GetGoal", Some(PROJECT_A), json!({ "goal_id": g1 })),
    )
    .await;
    assert_eq!(g1_proj.title, "Ship Wave 3B-B");
    assert_eq!(g1_proj.state, GoalState::Draft);
    assert_eq!(g1_proj.revision, 1);

    // Cross-project GetGoal must match missing GetGoal identically (zero existence oracle, E6)
    let unknown_goal = GoalId::from_u128(0xdead_0001);
    assert_hidden_or_not_found_no_oracle(
        scoped
            .query(&env.query("GetGoal", Some(PROJECT_A), json!({ "goal_id": GOAL_B })))
            .await,
        scoped
            .query(&env.query(
                "GetGoal",
                Some(PROJECT_A),
                json!({ "goal_id": unknown_goal }),
            ))
            .await,
        "GetGoal cross-project vs missing",
    );

    let (_, goals_p1): (_, ListGoalsResponse) = send_query(
        &mut scoped,
        &env.query("ListGoals", None, json!({ "page_size": 1 })),
    )
    .await;
    assert_eq!(goals_p1.items.len(), 1);
    assert!(goals_p1.next_cursor.is_some());
    assert!(goals_p1.items.iter().all(|g| g.project_id == PROJECT_A));

    let (_, goals_p2): (_, ListGoalsResponse) = send_query(
        &mut scoped,
        &env.query(
            "ListGoals",
            None,
            json!({ "page_size": 10, "opaque_cursor": goals_p1.next_cursor }),
        ),
    )
    .await;
    assert_eq!(goals_p2.items.len(), 1);
    assert_ne!(goals_p2.items[0].goal_id, goals_p1.items[0].goal_id);
    assert!(goals_p2.items.iter().all(|g| g.project_id == PROJECT_A));

    // 3. ReviseGoal (keeps title when revising definition_ref)
    let rec_rev_g1 = admin
        .send_command(&env.cmd(
            "ReviseGoal",
            Some(PROJECT_A),
            g1.as_uuid(),
            1,
            json!({
                "definition_ref": "def.ship.3bb.v2",
                "reason": "Clarify verification scope"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(rec_rev_g1.state, ReceiptState::Completed);

    let (_, g1_after_rev): (_, GoalProjection) = send_query(
        &mut admin,
        &env.query("GetGoal", Some(PROJECT_A), json!({ "goal_id": g1 })),
    )
    .await;
    assert_eq!(g1_after_rev.revision, 2);
    assert_eq!(g1_after_rev.definition_ref, "def.ship.3bb.v2");
    assert_eq!(g1_after_rev.title, "Ship Wave 3B-B");

    // 4. Create missions M1, M2, M_TERM under PROJECT_A + GetMission + ListMissions + ReviseMission
    let m1 = MissionId::from_u128(0x3bb2_0001);
    let m2 = MissionId::from_u128(0x3bb2_0002);
    let m_term = MissionId::from_u128(0x3bb2_0003);
    for (mid, comp) in [(m1, "human"), (m2, "mechanical"), (m_term, "human")] {
        let _ = admin
            .send_command(&env.cmd(
                "AssignMission",
                Some(PROJECT_A),
                mid.as_uuid(),
                0,
                json!({
                    "completion_policy": comp,
                    "state": "active",
                    "goal_id": g1
                }),
            ))
            .await
            .unwrap();
    }
    let _ = admin
        .send_command(&env.cmd(
            "CancelMission",
            Some(PROJECT_A),
            m_term.as_uuid(),
            1,
            json!({ "reason": "Terminal mission fixture" }),
        ))
        .await
        .unwrap();

    let rev_m2_receipt = admin
        .send_command(&env.cmd(
            "ReviseMission",
            Some(PROJECT_A),
            m2.as_uuid(),
            1,
            json!({
                "leader_agent_id": N1_A,
                "reason": "Assign N+1 leader before agent reassignment"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(rev_m2_receipt.state, ReceiptState::Completed);

    let (_, m2_proj): (_, MissionProjection) = send_query(
        &mut scoped,
        &env.query("GetMission", Some(PROJECT_A), json!({ "mission_id": m2 })),
    )
    .await;
    assert_eq!(m2_proj.leader_agent_id, Some(N1_A));
    assert_eq!(m2_proj.revision, 2);

    let unknown_mission = MissionId::from_u128(0xdead_0002);
    assert_hidden_or_not_found_no_oracle(
        scoped
            .query(&env.query(
                "GetMission",
                Some(PROJECT_A),
                json!({ "mission_id": MISSION_B }),
            ))
            .await,
        scoped
            .query(&env.query(
                "GetMission",
                Some(PROJECT_A),
                json!({ "mission_id": unknown_mission }),
            ))
            .await,
        "GetMission cross-project vs missing",
    );

    let (_, missions_page): (_, ListMissionsResponse) = send_query(
        &mut scoped,
        &env.query(
            "ListMissions",
            None,
            json!({ "goal_id": g1, "state": "active", "page_size": 1 }),
        ),
    )
    .await;
    assert_eq!(missions_page.items.len(), 1);
    assert!(missions_page.next_cursor.is_some());
    assert!(
        missions_page
            .items
            .iter()
            .all(|m| m.project_id == PROJECT_A)
    );

    // 5. ListAgents (project-scoped client only sees PROJECT_A agents)
    let (_, agents_scoped): (_, ListAgentsResponse) = send_query(
        &mut scoped,
        &env.query("ListAgents", None, json!({ "page_size": 10 })),
    )
    .await;
    assert_eq!(agents_scoped.items.len(), 3);
    assert!(
        agents_scoped
            .items
            .iter()
            .all(|a| a.project_id == Some(PROJECT_A))
    );

    let (_, agents_n1): (_, ListAgentsResponse) = send_query(
        &mut admin,
        &env.query("ListAgents", None, json!({ "level": AgentLevel::NPlus1 })),
    )
    .await;
    assert_eq!(agents_n1.items.len(), 2);

    // 6. RequestAgentReassignment: happy path + cycle + hierarchy + terminal/cross-project mission
    let mut cmd_reassign_ok = env.cmd(
        "RequestAgentReassignment",
        Some(PROJECT_A),
        N0_A.as_uuid(),
        1,
        json!({
            "destination_mission_id": m2,
            "destination_scope_id": "scope.m2",
            "drain_policy": "safe_point",
            "reason": "Move N agent to M2"
        }),
    );
    let reassign_ok = scoped.send_command(&cmd_reassign_ok).await.unwrap();
    assert_eq!(reassign_ok.state, ReceiptState::Accepted);

    // Cycle check: set m1 leader = N0_A, then reassign N2_A under m1 (N0_A -> N1_A -> N2_A) => DependencyCycle
    let _ = admin
        .send_command(&env.cmd(
            "ReviseMission",
            Some(PROJECT_A),
            m1.as_uuid(),
            1,
            json!({ "leader_agent_id": N0_A, "reason": "Set N0_A as m1 leader for cycle test" }),
        ))
        .await
        .unwrap();
    assert_err_code(
        admin
            .send_command(&env.cmd(
                "RequestAgentReassignment",
                Some(PROJECT_A),
                N2_A.as_uuid(),
                1,
                json!({
                    "destination_mission_id": m1,
                    "reason": "Cycle N2_A under N0_A"
                }),
            ))
            .await,
        ErrorCode::ContractViolation,
        Some(ReasonCode::DependencyCycle),
    );

    // Hierarchy check: detach N0_A onto N2_A (via m2) so N0_A's ancestors exclude N1_A,
    // then assigning N1_A (N+1) under m1 (leader N0_A, level N) must fail with InvalidArgument!
    let _ = admin
        .send_command(&env.cmd(
            "ReviseMission",
            Some(PROJECT_A),
            m2.as_uuid(),
            2,
            json!({ "leader_agent_id": N2_A, "reason": "Promote m2 leader to N2_A" }),
        ))
        .await
        .unwrap();

    // E1: Replay cmd_reassign_ok AFTER m2's leader_agent_id changed (N1_A -> N2_A) with new request_id!
    cmd_reassign_ok.request_id = RequestId::from_u128(env.next_id());
    let reassign_replay = scoped.send_command(&cmd_reassign_ok).await.unwrap();
    assert_eq!(reassign_replay.receipt_id, reassign_ok.receipt_id);
    // E2: Mutating reason on same command_id must return IdempotencyConflict
    let mut tampered_reassign = cmd_reassign_ok.clone();
    tampered_reassign.request_id = RequestId::from_u128(env.next_id());
    tampered_reassign.payload.insert(
        String::from("reason"),
        Value::String(String::from("Tampered")),
    );
    assert_err_code(
        scoped.send_command(&tampered_reassign).await,
        ErrorCode::IdempotencyConflict,
        None,
    );
    let _ = admin
        .send_command(&env.cmd(
            "RequestAgentReassignment",
            Some(PROJECT_A),
            N0_A.as_uuid(),
            2,
            json!({
                "destination_mission_id": m2,
                "reason": "Move N0_A directly under N2_A"
            }),
        ))
        .await
        .unwrap();
    assert_err_code(
        admin
            .send_command(&env.cmd(
                "RequestAgentReassignment",
                Some(PROJECT_A),
                N1_A.as_uuid(),
                1,
                json!({
                    "destination_mission_id": m1,
                    "reason": "Invalid N+1 under N"
                }),
            ))
            .await,
        ErrorCode::InvalidArgument,
        None,
    );

    // Terminal target mission => TerminalImmutable
    assert_err_code(
        admin
            .send_command(&env.cmd(
                "RequestAgentReassignment",
                Some(PROJECT_A),
                N0_A.as_uuid(),
                3,
                json!({
                    "destination_mission_id": m_term,
                    "reason": "Terminal mission target"
                }),
            ))
            .await,
        ErrorCode::ContractViolation,
        Some(ReasonCode::TerminalImmutable),
    );

    // Cross-project mission by scoped client => NotFoundOrHidden matching unknown mission (zero oracle, E6)
    let unknown_dest = MissionId::from_u128(0xdead_0003);
    assert_hidden_or_not_found_no_oracle(
        scoped
            .send_command(&env.cmd(
                "RequestAgentReassignment",
                Some(PROJECT_A),
                N0_A.as_uuid(),
                3,
                json!({
                    "destination_mission_id": MISSION_B,
                    "reason": "Cross project probe"
                }),
            ))
            .await,
        scoped
            .send_command(&env.cmd(
                "RequestAgentReassignment",
                Some(PROJECT_A),
                N0_A.as_uuid(),
                3,
                json!({
                    "destination_mission_id": unknown_dest,
                    "reason": "Missing probe"
                }),
            ))
            .await,
        "RequestAgentReassignment cross-project vs missing",
    );

    // 7. ListInvocations & GetInvocationManifest
    let (_, inv_p1): (_, ListInvocationsResponse) = send_query(
        &mut scoped,
        &env.query(
            "ListInvocations",
            None,
            json!({ "agent_id": N0_A, "page_size": 1 }),
        ),
    )
    .await;
    assert_eq!(inv_p1.items.len(), 1);
    assert!(inv_p1.next_cursor.is_some());
    assert!(inv_p1.items.iter().all(|i| i.invocation_id != INV_B_DONE));

    let (_, inv_p2): (_, ListInvocationsResponse) = send_query(
        &mut scoped,
        &env.query(
            "ListInvocations",
            None,
            json!({ "agent_id": N0_A, "page_size": 1, "opaque_cursor": inv_p1.next_cursor }),
        ),
    )
    .await;
    assert_eq!(inv_p2.items.len(), 1);
    assert_ne!(inv_p1.items[0].invocation_id, inv_p2.items[0].invocation_id);

    let (_, man_by_inv): (_, InvocationManifestProjection) = send_query(
        &mut scoped,
        &env.query(
            "GetInvocationManifest",
            Some(PROJECT_A),
            json!({ "invocation_id": INV_A_ACTIVE }),
        ),
    )
    .await;
    assert_eq!(man_by_inv.manifest_id, CALL_MANIFEST_A.to_string());
    assert_eq!(man_by_inv.model_call_id, MODEL_CALL_A_UUID.to_string());
    assert_eq!(
        man_by_inv.invocation_id.as_deref(),
        Some(INV_A_ACTIVE.to_string().as_str())
    );

    let (_, man_by_id): (_, InvocationManifestProjection) = send_query(
        &mut admin,
        &env.query(
            "GetInvocationManifest",
            None,
            json!({ "manifest_id": CALL_MANIFEST_A, "model_call_id": MODEL_CALL_A_UUID.to_string() }),
        ),
    )
    .await;
    assert_eq!(man_by_id, man_by_inv);

    let unknown_inv = InvocationId::from_u128(0xdead_0004);
    assert_hidden_or_not_found_no_oracle(
        scoped
            .query(&env.query(
                "GetInvocationManifest",
                Some(PROJECT_A),
                json!({ "invocation_id": INV_B_DONE }),
            ))
            .await,
        scoped
            .query(&env.query(
                "GetInvocationManifest",
                Some(PROJECT_A),
                json!({ "invocation_id": unknown_inv }),
            ))
            .await,
        "GetInvocationManifest cross-project vs missing",
    );

    // 8. ListAssignments (project filtering + pagination + ScopeDenied owner filter)
    let (_, asgn_p1): (_, ListAssignmentsResponse) = send_query(
        &mut scoped,
        &env.query("ListAssignments", None, json!({ "page_size": 1 })),
    )
    .await;
    assert_eq!(asgn_p1.items.len(), 1);
    assert!(asgn_p1.next_cursor.is_some());
    let (_, asgn_p2): (_, ListAssignmentsResponse) = send_query(
        &mut scoped,
        &env.query(
            "ListAssignments",
            None,
            json!({ "page_size": 10, "opaque_cursor": asgn_p1.next_cursor }),
        ),
    )
    .await;
    assert_eq!(asgn_p2.items.len(), 1);
    let combined_owners: Vec<ConnectorOwnerType> = asgn_p1
        .items
        .iter()
        .chain(asgn_p2.items.iter())
        .map(|a| a.owner_type)
        .collect();
    assert!(!combined_owners.contains(&ConnectorOwnerType::Mission));
    let all_a = [asgn_p1.items[0].clone(), asgn_p2.items[0].clone()];
    assert!(
        all_a
            .iter()
            .any(|a| a.root == "Specs A" && a.access_mode == ConnectorAccessMode::ReadOnly)
    );
    assert!(
        all_a
            .iter()
            .any(|a| a.root == "/DocsA" && a.revision_policy == RevisionPolicy::PinnedRevision)
    );

    // 9. RequestDependency, GetDependency, ListDependencies (+ cycle + unsupported reason + zero oracle)
    let dep1_id = Uuid::from_u128(0x3bb3_0001);
    let dep_rec = scoped
        .send_command(&env.cmd(
            "RequestDependency",
            Some(PROJECT_A),
            dep1_id,
            0,
            json!({
                "producer_mission_id": m1,
                "consumer_mission_id": m2,
                "expected_resource_ref": "artifact:plan.md",
                "condition": { "format": "markdown" }
            }),
        ))
        .await
        .unwrap();
    assert_eq!(dep_rec.state, ReceiptState::Completed);

    // Unsupported `reason` field must be rejected instead of silently dropped
    assert_err_code(
        scoped
            .send_command(&env.cmd(
                "RequestDependency",
                Some(PROJECT_A),
                Uuid::from_u128(0x3bb3_0009),
                0,
                json!({
                    "producer_mission_id": m1,
                    "consumer_mission_id": m2,
                    "expected_resource_ref": "artifact:plan2.md",
                    "reason": "Unsupported reason field"
                }),
            ))
            .await,
        ErrorCode::InvalidArgument,
        None,
    );

    let (_, dep_proj): (_, DependencyProjection) = send_query(
        &mut scoped,
        &env.query(
            "GetDependency",
            Some(PROJECT_A),
            json!({ "dependency_id": dep1_id.to_string() }),
        ),
    )
    .await;
    assert_eq!(dep_proj.producer_mission_id, m1);
    assert_eq!(dep_proj.consumer_mission_id, m2);
    assert_eq!(dep_proj.state, DependencyState::Pending);

    let (_, deps_list): (_, ListDependenciesResponse) = send_query(
        &mut scoped,
        &env.query(
            "ListDependencies",
            None,
            json!({ "producer_mission_id": m1, "state": "pending" }),
        ),
    )
    .await;
    assert_eq!(deps_list.items.len(), 1);
    assert_eq!(deps_list.items[0].dependency_id, dep1_id.to_string());

    // Reverse dependency m2 -> m1 creates cycle
    let dep_cycle_id = Uuid::from_u128(0x3bb3_0002);
    assert_err_code(
        admin
            .send_command(&env.cmd(
                "RequestDependency",
                Some(PROJECT_A),
                dep_cycle_id,
                0,
                json!({
                    "producer_mission_id": m2,
                    "consumer_mission_id": m1,
                    "expected_resource_ref": "artifact:loop.md"
                }),
            ))
            .await,
        ErrorCode::ContractViolation,
        Some(ReasonCode::DependencyCycle),
    );

    let unknown_dep = Uuid::from_u128(0xdead_0005);
    assert_hidden_or_not_found_no_oracle(
        scoped
            .query(&env.query(
                "GetDependency",
                Some(PROJECT_A),
                json!({ "dependency_id": DEP_B.to_string() }),
            ))
            .await,
        scoped
            .query(&env.query(
                "GetDependency",
                Some(PROJECT_A),
                json!({ "dependency_id": unknown_dep.to_string() }),
            ))
            .await,
        "GetDependency cross-project vs missing",
    );

    // 10. RequestInterruption (Invocation, Attempt running/reconciling, Attempt ended -> refused, Mission)
    // Recovery at daemon startup bumped INV_A_ACTIVE from revision 1 ('running') to 2 ('reconciling').
    let int_inv = scoped
        .send_command(&env.cmd(
            "RequestInterruption",
            Some(PROJECT_A),
            INV_A_ACTIVE.as_uuid(),
            2,
            json!({ "target_kind": "invocation", "reason": "Operator pause requested" }),
        ))
        .await
        .unwrap();
    assert_eq!(int_inv.state, ReceiptState::Accepted);

    let int_att = scoped
        .send_command(&env.cmd(
            "RequestInterruption",
            Some(PROJECT_A),
            ATT_A_RUNNING,
            3,
            json!({ "target_kind": "attempt", "target_id": ATT_A_RUNNING.to_string(), "reason": "Interrupt active attempt" }),
        ))
        .await
        .unwrap();
    assert_eq!(int_att.state, ReceiptState::Accepted);

    // E1 + E2: RequestInterruption targeted by agent_id (no target_id) replays cleanly even after revision drift,
    // and rejects tampered reason on the same command_id.
    let mut int_agent_cmd = env.cmd(
        "RequestInterruption",
        Some(PROJECT_A),
        Uuid::nil(),
        4,
        json!({ "agent_id": N0_A, "reason": "Interrupt by agent_id" }),
    );
    let int_agent_rec = scoped.send_command(&int_agent_cmd).await.unwrap();
    assert_eq!(int_agent_rec.state, ReceiptState::Accepted);
    int_agent_cmd.request_id = RequestId::from_u128(env.next_id());
    let int_agent_replay = scoped.send_command(&int_agent_cmd).await.unwrap();
    assert_eq!(int_agent_replay.receipt_id, int_agent_rec.receipt_id);
    let mut int_agent_tamper = int_agent_cmd.clone();
    int_agent_tamper.request_id = RequestId::from_u128(env.next_id());
    int_agent_tamper.payload.insert(
        String::from("reason"),
        Value::String(String::from("Tampered reason")),
    );
    assert_err_code(
        scoped.send_command(&int_agent_tamper).await,
        ErrorCode::IdempotencyConflict,
        None,
    );

    assert_err_code(
        admin
            .send_command(&env.cmd(
                "RequestInterruption",
                Some(PROJECT_A),
                ATT_A_ENDED,
                2,
                json!({ "target_kind": "attempt", "target_id": ATT_A_ENDED.to_string(), "reason": "Already ended" }),
            ))
            .await,
        ErrorCode::ContractViolation,
        Some(ReasonCode::TerminalImmutable),
    );

    let int_mis = scoped
        .send_command(&env.cmd(
            "RequestInterruption",
            Some(PROJECT_A),
            m1.as_uuid(),
            2,
            json!({ "target_kind": "mission", "reason": "Pause mission m1 work" }),
        ))
        .await
        .unwrap();
    assert_eq!(int_mis.state, ReceiptState::Accepted);

    assert_err_code(
        admin
            .send_command(&env.cmd(
                "RequestInterruption",
                Some(PROJECT_A),
                m_term.as_uuid(),
                2,
                json!({ "target_kind": "mission", "reason": "Already terminal" }),
            ))
            .await,
        ErrorCode::ContractViolation,
        Some(ReasonCode::TerminalImmutable),
    );

    // 11. RequestCorrection (happy path with M3 evidence/checkpoint + unavailable/foreign/outcome_unknown guards)
    // Stop daemon cleanly (zero concurrent UnleashStore::open, B2) to seed RUN_A_OP, steps, evidence & checkpoints, then restart.
    drop((admin, scoped));
    let auth_gen = env.auth;
    env = env
        .restart_with_store_mutation(move |store| {
            let hash = Sha256Digest::from_bytes(br#"{"fixture":"3bb"}"#).as_prefixed_str();
            let actor_ref = format!("uid:{}", effective_uid());
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let ts = now.as_i64();
                    tx.execute(
                        "INSERT INTO workflow_runs(run_id,mission_id,workflow_version_id,purpose,selection_reason,effective_bundle_hash,state,revision,started_at_ms)
                         VALUES (?1,?2,'wf.3bb@1','operational','correction fixture',?3,'running',1,?4)",
                        params![RUN_A_OP.to_string(), m1.to_string(), hash, ts],
                    )?;
                    for (sid, node) in [(STEP_A_OK, "node_ok"), (STEP_A_UNKNOWN, "node_unk")] {
                        tx.execute(
                            "INSERT INTO step_instances(step_id,run_id,definition_node_id,iteration_vector,step_attempt,state,revision)
                             VALUES (?1,?2,?3,'[]',1,'running',1)",
                            params![sid.to_string(), RUN_A_OP.to_string(), node],
                        )?;
                    }
                    let act_unk = Uuid::from_u128(0x3bb0_0799).to_string();
                    tx.execute(
                        "INSERT INTO actions(action_id,origin_kind,run_id,step_id,invocation_id,attempt_id,action_type,payload_hash,
                            policy_revision,authority_generation,daemon_epoch,fence,state,reconcile_strategy,revision,created_at_ms,project_id)
                         VALUES (?1,'invocation',?2,?3,?4,?5,'git.push',?6,1,?7,1,1,'outcome_unknown','manual_reconciliation',1,?8,?9)",
                        params![
                            act_unk,
                            RUN_A_OP.to_string(),
                            STEP_A_UNKNOWN.to_string(),
                            INV_A_ACTIVE.to_string(),
                            ATT_A_RUNNING.to_string(),
                            hash,
                            auth_gen.to_string(),
                            ts,
                            PROJECT_A.to_string()
                        ],
                    )?;
                    tx.execute(
                        "INSERT INTO evidence(evidence_id,kind,action_id,run_id,snapshot_ref,object_hash,producer_id,observed_at_ms,schema_version,availability)
                         VALUES (?1,'observation',NULL,?2,'snap-a-ok',?3,?4,?5,1,'available'),
                                (?6,'observation',NULL,?2,'snap-a-unavail',?3,?4,?5,1,'unavailable')",
                        params![
                            EV_A_CORR.to_string(),
                            RUN_A_OP.to_string(),
                            hash,
                            actor_ref,
                            ts,
                            EV_A_UNAVAIL.to_string(),
                        ],
                    )?;
                    tx.execute(
                        "INSERT INTO supervision_checkpoints(checkpoint_id,run_id,step_id,checkpoint_name,ordinal,observation_status,safe_to_continue,effect_state,state,revision,created_at_ms)
                         VALUES (?1,?2,?3,'cp_a',1,'observed',1,'none','open',1,?4)",
                        params![CP_A_OK, RUN_A_OP.to_string(), STEP_A_OK.to_string(), ts],
                    )?;
                    Ok(())
                })
                .unwrap();
        })
        .await;
    let mut admin = env.connect(ClientKind::Cli).await;
    let mut scoped = env.connect(ClientKind::Tui).await;

    // M3: reject missing/foreign evidence & checkpoints (zero oracle) and unavailable evidence
    assert_hidden_or_not_found_no_oracle(
        scoped
            .send_command(&env.cmd(
                "RequestCorrection",
                Some(PROJECT_A),
                STEP_A_OK.as_uuid(),
                1,
                json!({
                    "run_id": RUN_A_OP,
                    "step_id": STEP_A_OK,
                    "evidence_ids": [EV_B_FOREIGN],
                    "instructions": "Foreign evidence"
                }),
            ))
            .await,
        scoped
            .send_command(&env.cmd(
                "RequestCorrection",
                Some(PROJECT_A),
                STEP_A_OK.as_uuid(),
                1,
                json!({
                    "run_id": RUN_A_OP,
                    "step_id": STEP_A_OK,
                    "evidence_ids": [EvidenceId::from_u128(0xdead_0006)],
                    "instructions": "Missing evidence"
                }),
            ))
            .await,
        "RequestCorrection evidence cross-project vs missing",
    );
    assert_err_code(
        scoped
            .send_command(&env.cmd(
                "RequestCorrection",
                Some(PROJECT_A),
                STEP_A_OK.as_uuid(),
                1,
                json!({
                    "run_id": RUN_A_OP,
                    "step_id": STEP_A_OK,
                    "evidence_ids": [EV_A_UNAVAIL],
                    "instructions": "Unavailable evidence"
                }),
            ))
            .await,
        ErrorCode::ContractViolation,
        Some(ReasonCode::EvidenceUnavailable),
    );
    assert_hidden_or_not_found_no_oracle(
        scoped
            .send_command(&env.cmd(
                "RequestCorrection",
                Some(PROJECT_A),
                STEP_A_OK.as_uuid(),
                1,
                json!({
                    "run_id": RUN_A_OP,
                    "step_id": STEP_A_OK,
                    "checkpoint_id": CP_B_FOREIGN,
                    "instructions": "Foreign checkpoint"
                }),
            ))
            .await,
        scoped
            .send_command(&env.cmd(
                "RequestCorrection",
                Some(PROJECT_A),
                STEP_A_OK.as_uuid(),
                1,
                json!({
                    "run_id": RUN_A_OP,
                    "step_id": STEP_A_OK,
                    "checkpoint_id": "cp-nonexistent",
                    "instructions": "Missing checkpoint"
                }),
            ))
            .await,
        "RequestCorrection checkpoint cross-project vs missing",
    );

    let corr_rec = scoped
        .send_command(&env.cmd(
            "RequestCorrection",
            Some(PROJECT_A),
            STEP_A_OK.as_uuid(),
            1,
            json!({
                "run_id": RUN_A_OP,
                "step_id": STEP_A_OK,
                "checkpoint_id": CP_A_OK,
                "evidence_ids": [EV_A_CORR],
                "instructions": "Fix edge case formatting",
                "reason": "Review requested correction"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(corr_rec.state, ReceiptState::Completed);
    let corr_dec_id = corr_rec
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("domain-decision:")
        .unwrap();
    let (_, corr_decision): (_, DecisionProjection) = send_query(
        &mut scoped,
        &env.query(
            "GetDecision",
            Some(PROJECT_A),
            json!({ "decision_id": corr_dec_id }),
        ),
    )
    .await;
    assert_eq!(corr_decision.decision_kind, "request_correction");
    assert_eq!(corr_decision.subject_id, STEP_A_OK.to_string());

    assert_err_code(
        admin
            .send_command(&env.cmd(
                "RequestCorrection",
                Some(PROJECT_A),
                STEP_A_UNKNOWN.as_uuid(),
                1,
                json!({
                    "run_id": RUN_A_OP,
                    "step_id": STEP_A_UNKNOWN,
                    "instructions": "Should be blocked by outcome_unknown",
                    "reason": "Test outcome_unknown guard"
                }),
            ))
            .await,
        ErrorCode::OutcomeUnknown,
        Some(ReasonCode::UnresolvedEffect),
    );

    drop((admin, scoped));
    env.shutdown().await;
}

#[tokio::test]
async fn t_3b_b_conversations_human_messages_and_closure_decisions() {
    let mut env = TestDaemon::start_with_seed(SeedMode::FullFixture).await;
    let mut admin = env.connect(ClientKind::Cli).await;
    let mut scoped = env.connect(ClientKind::Tui).await;

    // Seed Goal G1 + Mission M1 (human) + Mission M2 (mechanical) in PROJECT_A
    let g1 = GoalId::from_u128(0x3bb4_0001);
    let m1 = MissionId::from_u128(0x3bb4_0002);
    let m2 = MissionId::from_u128(0x3bb4_0003);
    let _ = admin
        .send_command(&env.cmd(
            "CreateGoal",
            Some(PROJECT_A),
            g1.as_uuid(),
            0,
            json!({
                "title": "Conversations & Closure Goal",
                "completion_policy": "human",
                "definition_ref": "def.conv.goal"
            }),
        ))
        .await
        .unwrap();
    for (mid, cp) in [(m1, "human"), (m2, "mechanical")] {
        let _ = admin
            .send_command(&env.cmd(
                "AssignMission",
                Some(PROJECT_A),
                mid.as_uuid(),
                0,
                json!({ "completion_policy": cp, "state": "active", "goal_id": g1 }),
            ))
            .await
            .unwrap();
    }

    // E4: Creating new conversation with non-zero expected_revision must fail with RevisionConflict
    let conv1 = Uuid::from_u128(0x3bb4_0101);
    assert_err_code(
        scoped
            .send_command(&env.cmd(
                "SendHumanMessage",
                Some(PROJECT_A),
                Uuid::nil(),
                1,
                json!({
                    "mission_id": m1,
                    "audience": "mission",
                    "body": "Wrong initial revision"
                }),
            ))
            .await,
        ErrorCode::RevisionConflict,
        None,
    );

    // 1. SendHumanMessage to N1_A => visible_to_n2 == true & atomic N+2 mailbox_items rows created
    let msg1_rec = scoped
        .send_command(&env.cmd(
            "SendHumanMessage",
            Some(PROJECT_A),
            conv1,
            0,
            json!({
                "mission_id": m1,
                "recipient_agent_id": N1_A,
                "audience": "direct",
                "body": "Please prepare the quarterly summary",
                "citations": ["spec:F004"],
                "attachments": [{ "kind": "file", "id": "notes.md", "version": "1" }]
            }),
        ))
        .await
        .unwrap();
    assert_eq!(msg1_rec.state, ReceiptState::Completed);
    let msg1_id = msg1_rec
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("message:")
        .unwrap()
        .to_owned();

    // Check N+2 mailbox visibility & GetMessage & GetConversation
    let (_, msg1_proj): (_, ConversationMessageProjection) = send_query(
        &mut scoped,
        &env.query(
            "GetMessage",
            Some(PROJECT_A),
            json!({ "message_id": msg1_id, "conversation_id": conv1.to_string() }),
        ),
    )
    .await;
    assert!(msg1_proj.visible_to_n2);
    assert!(msg1_proj.needs_processing);
    assert_eq!(msg1_proj.audience, MessageAudience::Direct);
    assert_eq!(msg1_proj.attachments.len(), 2);

    // Mismatch on existing conversation_id -> InvalidArgument
    assert_err_code(
        scoped
            .send_command(&env.cmd(
                "SendHumanMessage",
                Some(PROJECT_A),
                conv1,
                1,
                json!({
                    "conversation_id": conv1.to_string(),
                    "mission_id": m2,
                    "body": "Wrong mission for existing thread"
                }),
            ))
            .await,
        ErrorCode::InvalidArgument,
        None,
    );

    // E1: Admin sends message without project_id on existing thread (rev 1 -> 2), then another message bumps rev -> 3,
    // and replay of admin's message must still return its original receipt (not RevisionConflict).
    let mut admin_msg_cmd = env.cmd(
        "SendHumanMessage",
        None,
        conv1,
        1,
        json!({
            "conversation_id": conv1.to_string(),
            "audience": "mission",
            "body": "Admin thread message before revision drift"
        }),
    );
    let admin_msg_rec = admin.send_command(&admin_msg_cmd).await.unwrap();

    // Third message on same conversation for pagination & search (rev 2 -> 3)
    let _ = scoped
        .send_command(&env.cmd(
            "SendHumanMessage",
            Some(PROJECT_A),
            conv1,
            2,
            json!({
                "conversation_id": conv1.to_string(),
                "audience": "n2_visible",
                "body": "Follow-up instruction with keyword zebra_token"
            }),
        ))
        .await
        .unwrap();

    // E1 replay after rev -> 3 + E2 tamper expected_revision / project_id
    admin_msg_cmd.request_id = RequestId::from_u128(env.next_id());
    let admin_msg_replay = admin.send_command(&admin_msg_cmd).await.unwrap();
    assert_eq!(admin_msg_replay.receipt_id, admin_msg_rec.receipt_id);

    let mut admin_msg_tamper_proj = admin_msg_cmd.clone();
    admin_msg_tamper_proj.request_id = RequestId::from_u128(env.next_id());
    admin_msg_tamper_proj.project_id = Some(PROJECT_A);
    assert_err_code(
        admin.send_command(&admin_msg_tamper_proj).await,
        ErrorCode::IdempotencyConflict,
        None,
    );

    // E4: Wrong expected_revision on existing thread (rev 3) must return RevisionConflict
    assert_err_code(
        scoped
            .send_command(&env.cmd(
                "SendHumanMessage",
                Some(PROJECT_A),
                conv1,
                1,
                json!({
                    "conversation_id": conv1.to_string(),
                    "audience": "mission",
                    "body": "Stale revision"
                }),
            ))
            .await,
        ErrorCode::RevisionConflict,
        None,
    );

    let (_, conv_p1): (_, ConversationDetailResponse) = send_query(
        &mut scoped,
        &env.query(
            "GetConversation",
            Some(PROJECT_A),
            json!({ "conversation_id": conv1.to_string(), "page_size": 1 }),
        ),
    )
    .await;
    assert_eq!(conv_p1.conversation.conversation_id, conv1.to_string());
    assert_eq!(conv_p1.messages.len(), 1);
    assert!(conv_p1.next_cursor.is_some());

    let (_, conv_p2): (_, ConversationDetailResponse) = send_query(
        &mut scoped,
        &env.query(
            "GetConversation",
            Some(PROJECT_A),
            json!({
                "conversation_id": conv1.to_string(),
                "page_size": 1,
                "opaque_cursor": conv_p1.next_cursor
            }),
        ),
    )
    .await;
    assert_eq!(conv_p2.messages.len(), 1);
    assert_ne!(
        conv_p1.messages[0].message_id,
        conv_p2.messages[0].message_id
    );

    let (_, conv_list): (_, ListConversationsResponse) = send_query(
        &mut scoped,
        &env.query("ListConversations", None, json!({ "state": "open" })),
    )
    .await;
    assert_eq!(conv_list.items.len(), 1);
    assert_eq!(conv_list.items[0].conversation_id, conv1.to_string());

    let (_, search_a): (_, SearchConversationsResponse) = send_query(
        &mut scoped,
        &env.query(
            "SearchConversations",
            None,
            json!({ "query": "zebra_token" }),
        ),
    )
    .await;
    assert_eq!(search_a.items.len(), 1);
    assert_eq!(search_a.matching_messages.len(), 1);

    // Search for PROJECT_B confidential text as scoped must yield 0 results
    let (_, search_secret): (_, SearchConversationsResponse) = send_query(
        &mut scoped,
        &env.query(
            "SearchConversations",
            None,
            json!({ "query": "Confidential" }),
        ),
    )
    .await;
    assert!(search_secret.items.is_empty());
    assert!(search_secret.matching_messages.is_empty());

    assert_hidden_or_not_found_no_oracle(
        scoped
            .query(&env.query(
                "GetConversation",
                Some(PROJECT_A),
                json!({ "conversation_id": CONV_B.to_string() }),
            ))
            .await,
        scoped
            .query(&env.query(
                "GetConversation",
                Some(PROJECT_A),
                json!({ "conversation_id": Uuid::from_u128(0xdead_0010).to_string() }),
            ))
            .await,
        "GetConversation cross-project vs missing",
    );
    assert_hidden_or_not_found_no_oracle(
        scoped
            .query(&env.query(
                "GetMessage",
                Some(PROJECT_A),
                json!({ "message_id": MSG_B.to_string() }),
            ))
            .await,
        scoped
            .query(&env.query(
                "GetMessage",
                Some(PROJECT_A),
                json!({ "message_id": Uuid::from_u128(0xdead_0011).to_string() }),
            ))
            .await,
        "GetMessage cross-project vs missing",
    );

    // 2. Active `forbidden` automation run on M1 & failed run on M2: restart daemon cleanly (B2)
    let run_forb = RunId::from_u128(0x3bb4_0201);
    let run_m2_fail = RunId::from_u128(0x3bb4_0204);
    let ev_m2_avail = EvidenceId::from_u128(0x3bb4_0205);
    let ev_m2_unavail = EvidenceId::from_u128(0x3bb4_0206);
    let disc_id = Uuid::from_u128(0x3bb4_0202);
    let eval_id = Uuid::from_u128(0x3bb4_0203);
    let pre_restart_auth = env.auth;
    let receipt_str = msg1_rec.receipt_id.to_string();
    drop((admin, scoped));
    env = env
        .restart_with_store_mutation(move |store| {
            let actor_ref = format!("uid:{}", effective_uid());
            let hash = Sha256Digest::from_bytes(br#"{"fixture":"3bb"}"#).as_prefixed_str();
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let ts = now.as_i64();
                    tx.execute(
                        "INSERT INTO discovery_receipts(discovery_receipt_id,authority_generation,decision,content_hash,created_at_ms)
                         VALUES (?1,?2,'create',?3,?4)",
                        params![disc_id.to_string(), pre_restart_auth.to_string(), hash, ts],
                    )?;
                    tx.execute(
                        "INSERT INTO registry_entries(entry_kind,scope_kind,scope_owner_key,entry_id,state,revision)
                         VALUES ('automation','global','global','auto.forb.3bb','active',1)",
                        [],
                    )?;
                    tx.execute(
                        "INSERT INTO evaluation_reports(evaluation_report_id,subject_kind,subject_id,required_checks,judge_policy,result,content_hash,created_at_ms)
                         VALUES (?1,'automation','auto.forb.3bb','[]','test','passed',?2,?3)",
                        params![eval_id.to_string(), hash, ts],
                    )?;
                    tx.execute(
                        "INSERT INTO registry_versions(registry_version_id,entry_kind,scope_kind,scope_owner_key,entry_id,version,schema_version,content_hash,publication_state,author_principal_id,discovery_receipt_id,evaluation_report_id,published_at_ms)
                         VALUES ('automation:global:global:auto.forb.3bb@1','automation','global','global','auto.forb.3bb',1,1,?1,'published',?2,?3,?4,?5)",
                        params![hash, actor_ref, disc_id.to_string(), eval_id.to_string(), ts],
                    )?;
                    tx.execute(
                        "INSERT INTO automation_versions(automation_version_id,registry_version_id,parameter_schema_hash,content_hash)
                         VALUES ('auto.3bb@1','automation:global:global:auto.forb.3bb@1',?1,?1)",
                        params![hash],
                    )?;
                    tx.execute(
                        "INSERT INTO automation_version_modes(automation_version_id,automation_mode,workflow_version_id,model_policy,driver_manifest_hash,contract_manifest_hash)
                         VALUES ('auto.3bb@1','replay','wf.3bb@1','forbidden',?1,?1)",
                        params![hash],
                    )?;
                    tx.execute(
                        "INSERT INTO workflow_runs(run_id,mission_id,workflow_version_id,purpose,selection_reason,effective_bundle_hash,state,revision,started_at_ms)
                         VALUES (?1,?2,'wf.3bb@1','operational','forbidden fixture',?3,'running',1,?4)",
                        params![run_forb.to_string(), m1.to_string(), hash, ts],
                    )?;
                    tx.execute(
                        "INSERT INTO mission_assignments(assignment_id,mission_id,agent_id,role_version_id,scope_id,scope_revision,assignment_epoch,state,revision)
                         VALUES (?1,?2,?3,'role.leader@1','scope.m1',0,0,'active',1)",
                        params![Uuid::from_u128(0x3bb4_0299).to_string(), m1.to_string(), N1_A.to_string()],
                    )?;
                    tx.execute(
                        "INSERT INTO source_bindings(source_binding_id,project_id,kind,target_ref,state,revision,created_at_ms)
                         VALUES ('sb-3bb',?1,'csv','file:in.csv','active',1,?2)",
                        params![PROJECT_A.to_string(), ts],
                    )?;
                    tx.execute(
                        "INSERT INTO automation_data_revisions(data_revision_id,source_binding_id,schema_hash,parser_profile_hash,content_hash,row_count,validation_receipt_id,created_at_ms)
                         VALUES ('dr-3bb','sb-3bb',?1,?1,?1,1,?2,?3)",
                        params![hash, receipt_str, ts],
                    )?;
                    tx.execute(
                        "INSERT INTO automation_runs(run_id,automation_version_id,data_revision_id,automation_mode,model_policy,driver_manifest_hash)
                         VALUES (?1,'auto.3bb@1','dr-3bb','replay','forbidden',?2)",
                        params![run_forb.to_string(), hash],
                    )?;
                    // Failed run + evidence on M2 (mechanical) to verify E5 (evidence_bundle_id does NOT bypass failed runs!)
                    tx.execute(
                        "INSERT INTO workflow_runs(run_id,mission_id,workflow_version_id,purpose,selection_reason,effective_bundle_hash,state,revision,started_at_ms,ended_at_ms)
                         VALUES (?1,?2,'wf.3bb@1','operational','failed mechanical run',?3,'failed',2,?4,?4)",
                        params![run_m2_fail.to_string(), m2.to_string(), hash, ts],
                    )?;
                    tx.execute(
                        "INSERT INTO evidence(evidence_id,kind,action_id,run_id,snapshot_ref,object_hash,producer_id,observed_at_ms,schema_version,availability)
                         VALUES (?1,'observation',NULL,?2,'snap-m2-ok',?3,?4,?5,1,'available'),
                                (?6,'observation',NULL,?2,'snap-m2-unavail',?3,?4,?5,1,'unavailable')",
                        params![
                            ev_m2_avail.to_string(),
                            run_m2_fail.to_string(),
                            hash,
                            actor_ref,
                            ts,
                            ev_m2_unavail.to_string(),
                        ],
                    )?;
                    Ok(())
                })
                .unwrap();
        })
        .await;
    let mut admin = env.connect(ClientKind::Cli).await;
    let mut scoped = env.connect(ClientKind::Tui).await;

    // E3: Stale authority_generation must fail with StaleAuthorityGeneration
    let mut stale_cmd = env.cmd(
        "SendHumanMessage",
        Some(PROJECT_A),
        conv1,
        3,
        json!({ "conversation_id": conv1.to_string(), "audience": "mission", "body": "Stale" }),
    );
    stale_cmd.authority_generation = AuthorityGeneration::from_u128(0x00de_ad00_8888);
    assert_err_code(
        scoped.send_command(&stale_cmd).await,
        ErrorCode::StaleFence,
        Some(ReasonCode::StaleAuthorityGeneration),
    );

    // Direct message to agent on M1 under active forbidden run -> ModelCallsForbidden
    assert_err_code(
        scoped
            .send_command(&env.cmd(
                "SendHumanMessage",
                Some(PROJECT_A),
                conv1,
                3,
                json!({
                    "conversation_id": conv1.to_string(),
                    "mission_id": m1,
                    "recipient_agent_id": N1_A,
                    "audience": "direct",
                    "body": "Wake up now under forbidden run"
                }),
            ))
            .await,
        ErrorCode::CapabilityDenied,
        Some(ReasonCode::ModelCallsForbidden),
    );

    // E4: Direct message with mission_id = None to agent bound to active forbidden run -> ModelCallsForbidden
    assert_err_code(
        scoped
            .send_command(&env.cmd(
                "SendHumanMessage",
                Some(PROJECT_A),
                Uuid::from_u128(0x3bb4_0199),
                0,
                json!({
                    "recipient_agent_id": N1_A,
                    "audience": "direct",
                    "body": "Direct message without mission_id under forbidden run"
                }),
            ))
            .await,
        ErrorCode::CapabilityDenied,
        Some(ReasonCode::ModelCallsForbidden),
    );

    // Passive mission message under forbidden run succeeds with needs_processing = false
    let passive_rec = scoped
        .send_command(&env.cmd(
            "SendHumanMessage",
            Some(PROJECT_A),
            conv1,
            3,
            json!({
                "conversation_id": conv1.to_string(),
                "mission_id": m1,
                "audience": "mission",
                "body": "Passive operator log entry during replay"
            }),
        ))
        .await
        .unwrap();
    let passive_msg_id = passive_rec
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("message:")
        .unwrap();
    let (_, passive_proj): (_, ConversationMessageProjection) = send_query(
        &mut scoped,
        &env.query(
            "GetMessage",
            Some(PROJECT_A),
            json!({ "message_id": passive_msg_id }),
        ),
    )
    .await;
    assert!(!passive_proj.needs_processing);

    // E5: Mechanical mission M2 with failed run MUST fail with DoneNotMet EVEN when valid evidence_bundle_id is supplied!
    assert_err_code(
        admin
            .send_command(&env.cmd(
                "RecordMissionDecision",
                Some(PROJECT_A),
                m2.as_uuid(),
                1,
                json!({
                    "verdict": "accept",
                    "owner_epoch": 0,
                    "reviewed_revision": 1,
                    "evidence_bundle_id": ev_m2_avail.to_string(),
                    "confirmed_explicitly": true,
                    "reason": "Must not bypass failed mechanical run via evidence_bundle_id"
                }),
            ))
            .await,
        ErrorCode::ContractViolation,
        Some(ReasonCode::DoneNotMet),
    );
    assert_err_code(
        admin
            .send_command(&env.cmd(
                "RecordMissionDecision",
                Some(PROJECT_A),
                m2.as_uuid(),
                1,
                json!({
                    "verdict": "accept",
                    "owner_epoch": 0,
                    "reviewed_revision": 1,
                    "evidence_bundle_id": ev_m2_unavail.to_string(),
                    "confirmed_explicitly": true,
                    "reason": "Unavailable evidence bundle"
                }),
            ))
            .await,
        ErrorCode::ContractViolation,
        Some(ReasonCode::EvidenceUnavailable),
    );
    assert_hidden_or_not_found_no_oracle(
        scoped
            .send_command(&env.cmd(
                "RecordMissionDecision",
                Some(PROJECT_A),
                m2.as_uuid(),
                1,
                json!({
                    "verdict": "accept",
                    "owner_epoch": 0,
                    "reviewed_revision": 1,
                    "evidence_bundle_id": EV_B_FOREIGN.to_string(),
                    "confirmed_explicitly": true,
                    "reason": "Foreign evidence bundle"
                }),
            ))
            .await,
        scoped
            .send_command(&env.cmd(
                "RecordMissionDecision",
                Some(PROJECT_A),
                m2.as_uuid(),
                1,
                json!({
                    "verdict": "accept",
                    "owner_epoch": 0,
                    "reviewed_revision": 1,
                    "evidence_bundle_id": EvidenceId::from_u128(0xdead_0012).to_string(),
                    "confirmed_explicitly": true,
                    "reason": "Missing evidence bundle"
                }),
            ))
            .await,
        "RecordMissionDecision evidence_bundle_id cross-project vs missing",
    );

    // 3. RecordMissionDecision: blocked while run_forb is still running (quiescence -> DoneNotMet)
    assert_err_code(
        admin
            .send_command(&env.cmd(
                "RecordMissionDecision",
                Some(PROJECT_A),
                m1.as_uuid(),
                1,
                json!({
                    "verdict": "accept",
                    "owner_epoch": 0,
                    "reviewed_revision": 1,
                    "confirmed_explicitly": true,
                    "reason": "Close while run still running"
                }),
            ))
            .await,
        ErrorCode::ContractViolation,
        Some(ReasonCode::DoneNotMet),
    );

    // Finish run_forb & run_m2_fail cleanly after daemon shutdown (B2), then restart
    drop((admin, scoped));
    env = env
        .restart_with_store_mutation(move |store| {
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    tx.execute(
                        "UPDATE workflow_runs SET state = 'succeeded', revision = 2, ended_at_ms = ?1 WHERE run_id IN (?2, ?3)",
                        params![now.as_i64(), run_forb.to_string(), run_m2_fail.to_string()],
                    )?;
                    Ok(())
                })
                .unwrap();
        })
        .await;
    let mut admin = env.connect(ClientKind::Cli).await;
    let mut scoped = env.connect(ClientKind::Tui).await;

    // Owner epoch stale -> OwnerEpochChanged
    assert_err_code(
        admin
            .send_command(&env.cmd(
                "RecordMissionDecision",
                Some(PROJECT_A),
                m1.as_uuid(),
                1,
                json!({
                    "verdict": "accept",
                    "owner_epoch": 99,
                    "reviewed_revision": 1,
                    "confirmed_explicitly": true,
                    "reason": "Wrong owner_epoch"
                }),
            ))
            .await,
        ErrorCode::StaleFence,
        Some(ReasonCode::OwnerEpochChanged),
    );

    // B1 + Owner spoofing -> DecisionAuthorityRequired, ZERO client owner_ref echo
    let spoof_err = expect_remote_err(
        admin
            .send_command(&env.cmd(
                "RecordMissionDecision",
                Some(PROJECT_A),
                m1.as_uuid(),
                1,
                json!({
                    "verdict": "accept",
                    "owner_epoch": 0,
                    "owner_ref": "uid:DO_NOT_ECHO_OWNER",
                    "reviewed_revision": 1,
                    "confirmed_explicitly": true,
                    "reason": "Spoofed owner_ref"
                }),
            ))
            .await,
    );
    assert_eq!(spoof_err.code, ErrorCode::CapabilityDenied);
    assert_eq!(
        spoof_err.reason_code,
        Some(ReasonCode::DecisionAuthorityRequired)
    );
    assert!(
        !spoof_err.message.contains("DO_NOT_ECHO"),
        "owner_ref leaked into IpcError.message: {spoof_err:?}"
    );

    // Close M1 properly (+ E1/E2 replay & tamper verification)
    let mut dec_m1_cmd = env.cmd(
        "RecordMissionDecision",
        Some(PROJECT_A),
        m1.as_uuid(),
        1,
        json!({
            "decision_id": "pending-dec-m1",
            "verdict": "accept",
            "owner_epoch": 0,
            "reviewed_revision": 1,
            "confirmed_explicitly": true,
            "reason": "M1 completed cleanly"
        }),
    );
    let dec_m1 = scoped.send_command(&dec_m1_cmd).await.unwrap();
    assert_eq!(dec_m1.state, ReceiptState::Completed);

    // E1: Exact replay AFTER M1 reached terminal 'succeeded' state must return receipt cleanly
    dec_m1_cmd.request_id = RequestId::from_u128(env.next_id());
    let dec_m1_replay = scoped.send_command(&dec_m1_cmd).await.unwrap();
    assert_eq!(dec_m1_replay.receipt_id, dec_m1.receipt_id);

    // E2: Tampering decision_id on same command_id must return IdempotencyConflict
    let mut dec_m1_tamper = dec_m1_cmd.clone();
    dec_m1_tamper.request_id = RequestId::from_u128(env.next_id());
    dec_m1_tamper.payload.insert(
        String::from("decision_id"),
        Value::String(String::from("tampered-decision-id")),
    );
    assert_err_code(
        scoped.send_command(&dec_m1_tamper).await,
        ErrorCode::IdempotencyConflict,
        None,
    );

    // 4. RecordGoalDecision fails with DoneNotMet while sibling M2 is still active!
    assert_err_code(
        scoped
            .send_command(&env.cmd(
                "RecordGoalDecision",
                Some(PROJECT_A),
                g1.as_uuid(),
                1,
                json!({
                    "verdict": "accept",
                    "owner_epoch": 0,
                    "reviewed_revision": 1,
                    "confirmed_explicitly": true,
                    "reason": "M2 still active"
                }),
            ))
            .await,
        ErrorCode::ContractViolation,
        Some(ReasonCode::DoneNotMet),
    );

    // Mechanical M2 closure by human user requires explicit override (`confirmed_explicitly: true`)
    assert_err_code(
        admin
            .send_command(&env.cmd(
                "RecordMissionDecision",
                Some(PROJECT_A),
                m2.as_uuid(),
                1,
                json!({
                    "verdict": "accept",
                    "owner_epoch": 0,
                    "reviewed_revision": 1,
                    "reason": "Missing explicit override on mechanical mission"
                }),
            ))
            .await,
        ErrorCode::CapabilityDenied,
        Some(ReasonCode::DecisionAuthorityRequired),
    );

    // Close M2 with explicit override, then close Goal G1!
    let _ = admin
        .send_command(&env.cmd(
            "RecordMissionDecision",
            Some(PROJECT_A),
            m2.as_uuid(),
            1,
            json!({
                "verdict": "accept",
                "owner_epoch": 0,
                "reviewed_revision": 1,
                "confirmed_explicitly": true,
                "reason": "M2 mechanical closure with override"
            }),
        ))
        .await
        .unwrap();

    let goal_dec = scoped
        .send_command(&env.cmd(
            "RecordGoalDecision",
            Some(PROJECT_A),
            g1.as_uuid(),
            1,
            json!({
                "verdict": "accept",
                "owner_epoch": 0,
                "reviewed_revision": 1,
                "confirmed_explicitly": true,
                "reason": "All child missions succeeded"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(goal_dec.state, ReceiptState::Completed);
    let goal_dec_id = goal_dec
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("decision:")
        .unwrap();

    // 5. GetDecision, ListDecisions & Goal state == Achieved
    let (_, g1_done): (_, GoalProjection) = send_query(
        &mut scoped,
        &env.query("GetGoal", Some(PROJECT_A), json!({ "goal_id": g1 })),
    )
    .await;
    assert_eq!(g1_done.state, GoalState::Achieved);

    let (_, dec_proj): (_, DecisionProjection) = send_query(
        &mut scoped,
        &env.query(
            "GetDecision",
            Some(PROJECT_A),
            json!({ "decision_id": goal_dec_id }),
        ),
    )
    .await;
    assert_eq!(dec_proj.decision_kind, "goal_decision");
    assert_eq!(dec_proj.verdict, "accept");

    let (_, decs_p1): (_, ListDecisionsResponse) = send_query(
        &mut scoped,
        &env.query("ListDecisions", None, json!({ "page_size": 2 })),
    )
    .await;
    assert_eq!(decs_p1.items.len(), 2);
    assert!(decs_p1.next_cursor.is_some());
    assert!(
        decs_p1
            .items
            .iter()
            .all(|d| d.project_id == Some(PROJECT_A))
    );

    assert_hidden_or_not_found_no_oracle(
        scoped
            .query(&env.query(
                "GetDecision",
                Some(PROJECT_A),
                json!({ "decision_id": DECISION_B.to_string() }),
            ))
            .await,
        scoped
            .query(&env.query(
                "GetDecision",
                Some(PROJECT_A),
                json!({ "decision_id": Uuid::from_u128(0xdead_0013).to_string() }),
            ))
            .await,
        "GetDecision cross-project vs missing",
    );

    drop((admin, scoped));
    env.shutdown().await;
}

#[tokio::test]
async fn t_3b_b_guided_setup_8_operations_end_to_end() {
    let env = TestDaemon::start_with_seed(SeedMode::VirginGuidedSetup).await;
    let mut admin = env.connect(ClientKind::Cli).await;
    let mut scoped = env.connect(ClientKind::Tui).await;

    // 1. ListGuidedTemplates: virgin profile puts `template.reconcile-csv` first and recommended
    let (_, tpls): (_, ListGuidedTemplatesResponse) = send_query(
        &mut scoped,
        &env.query(
            "ListGuidedTemplates",
            None,
            json!({ "scope_kind": "global", "page_size": 10 }),
        ),
    )
    .await;
    assert!(tpls.items.len() >= 2);
    assert_eq!(tpls.items[0].template_id, "template.reconcile-csv");
    assert!(tpls.items[0].recommended);
    let tpl_digest = tpls.items[0].digest;

    // 2. CreateGuidedSetupDraft: mode vs policy mismatch refused + create unscoped & scoped drafts
    let draft_a = DraftId::from_u128(0x3bb5_0001);
    let draft_unscoped = DraftId::from_u128(0x3bb5_0002);

    assert_err_code(
        admin
            .send_command(&env.cmd(
                "CreateGuidedSetupDraft",
                Some(PROJECT_A),
                draft_a.as_uuid(),
                0,
                json!({
                    "template_id": "template.reconcile-csv",
                    "mode": "forbidden",
                    "model_policy": "allowed_bounded"
                }),
            ))
            .await,
        ErrorCode::ContractViolation,
        Some(ReasonCode::AutomationModePolicyMismatch),
    );

    let mut create_draft_cmd = env.cmd(
        "CreateGuidedSetupDraft",
        Some(PROJECT_A),
        draft_a.as_uuid(),
        0,
        json!({
            "template_id": "template.reconcile-csv",
            "template_version_id": "template.reconcile-csv@1",
            "template_digest": tpl_digest,
            "name": "Reconcile Invoices",
            "goal": "Initial goal title",
            "completion_criteria": ["0 unmatched rows"],
            "sources": ["file:left.csv", "file:right.csv"],
            "mode": "forbidden"
        }),
    );
    let rec_create = scoped.send_command(&create_draft_cmd).await.unwrap();
    assert_eq!(rec_create.state, ReceiptState::Completed);

    // E2: Tampering template_digest or mode on CreateGuidedSetupDraft same command_id must return IdempotencyConflict
    for (field, val) in [
        (
            "template_digest",
            json!(Sha256Digest::from_bytes(b"other-tpl-digest")),
        ),
        ("mode", json!("replay")),
    ] {
        let mut tampered = create_draft_cmd.clone();
        tampered.request_id = RequestId::from_u128(env.next_id());
        tampered.payload.insert(String::from(field), val);
        assert_err_code(
            scoped.send_command(&tampered).await,
            ErrorCode::IdempotencyConflict,
            None,
        );
    }
    create_draft_cmd.request_id = RequestId::from_u128(env.next_id());
    assert_eq!(
        scoped
            .send_command(&create_draft_cmd)
            .await
            .unwrap()
            .receipt_id,
        rec_create.receipt_id
    );

    // Also create unscoped draft (project_id: None) via admin to test scoped isolation
    let _ = admin
        .send_command(&env.cmd(
            "CreateGuidedSetupDraft",
            None,
            draft_unscoped.as_uuid(),
            0,
            json!({
                "template_id": "template.reconcile-csv",
                "name": "Global Unscoped Draft",
                "goal": "Private global goal",
                "completion_criteria": ["done"]
            }),
        ))
        .await
        .unwrap();
    // Unscoped draft is hidden from scoped client identically to nonexistent draft (zero oracle, E6)
    assert_hidden_or_not_found_no_oracle(
        scoped
            .query(&env.query(
                "GetGuidedSetupDraft",
                None,
                json!({ "draft_id": draft_unscoped.to_string() }),
            ))
            .await,
        scoped
            .query(&env.query(
                "GetGuidedSetupDraft",
                None,
                json!({ "draft_id": Uuid::from_u128(0xdead_0020).to_string() }),
            ))
            .await,
        "GetGuidedSetupDraft unscoped vs missing",
    );

    // 3. GetGuidedSetupDraft & SaveGuidedSetupDraft (+ replay with new request_id)
    let (_, d_v1): (_, GuidedSetupDraftProjection) = send_query(
        &mut scoped,
        &env.query(
            "GetGuidedSetupDraft",
            Some(PROJECT_A),
            json!({ "draft_id": draft_a.to_string(), "revision": 1 }),
        ),
    )
    .await;
    assert_eq!(d_v1.state, "draft");
    assert_eq!(d_v1.revision, 1);

    let mut save_cmd = env.cmd(
        "SaveGuidedSetupDraft",
        Some(PROJECT_A),
        draft_a.as_uuid(),
        1,
        json!({
            "name": "Reconcile Invoices v2",
            "goal": "Reconcile Q4 bank and ERP CSVs",
            "completion_criteria": ["exact diff report produced", "zero discrepancies"],
            "sources": ["file:bank_q4.csv", "file:erp_q4.csv"]
        }),
    );
    let rec_save = scoped.send_command(&save_cmd).await.unwrap();
    assert_eq!(rec_save.state, ReceiptState::Completed);
    save_cmd.request_id = RequestId::from_u128(env.next_id());
    let rec_save_replay = scoped.send_command(&save_cmd).await.unwrap();
    assert_eq!(rec_save_replay.receipt_id, rec_save.receipt_id);

    let (_, d_v2): (_, GuidedSetupDraftProjection) = send_query(
        &mut scoped,
        &env.query(
            "GetGuidedSetupDraft",
            Some(PROJECT_A),
            json!({ "draft_id": draft_a.to_string() }),
        ),
    )
    .await;
    assert_eq!(d_v2.revision, 2);
    assert_ne!(d_v2.content_hash, d_v1.content_hash);
    // S-01 : le document CAS persisté est projeté pour permettre la reprise à froid inter-clients
    assert_eq!(d_v2.goal.as_deref(), Some("Reconcile Q4 bank and ERP CSVs"));
    assert_eq!(
        d_v2.completion_criteria.as_deref(),
        Some(
            &[
                "exact diff report produced".to_owned(),
                "zero discrepancies".to_owned()
            ][..]
        )
    );
    assert_eq!(
        d_v2.sources.as_deref(),
        Some(&["file:bank_q4.csv".to_owned(), "file:erp_q4.csv".to_owned()][..])
    );
    assert_eq!(d_v2.model_policy.as_deref(), Some("forbidden"));

    // 4. GetSetupPreview & ApplyGuidedSetup before validation -> ValidationMissing
    let (_, preview): (_, SetupPreviewProjection) = send_query(
        &mut scoped,
        &env.query(
            "GetSetupPreview",
            Some(PROJECT_A),
            json!({
                "draft_id": draft_a.to_string(),
                "template_id": "template.reconcile-csv",
                "draft_revision": 2
            }),
        ),
    )
    .await;
    assert_eq!(preview.source_mode, "replay");
    assert!(!preview.steps.is_empty());
    assert!(preview.missing_permissions.is_empty());

    assert_err_code(
        scoped
            .send_command(&env.cmd(
                "ApplyGuidedSetup",
                Some(PROJECT_A),
                draft_a.as_uuid(),
                2,
                json!({ "preview_digest": preview.preview_digest }),
            ))
            .await,
        ErrorCode::ContractViolation,
        Some(ReasonCode::ValidationMissing),
    );

    // 5. ValidateGuidedSetup & GetGuidedSetupValidation
    let val_rec = scoped
        .send_command(&env.cmd(
            "ValidateGuidedSetup",
            Some(PROJECT_A),
            draft_a.as_uuid(),
            2,
            json!({
                "template_id": "template.reconcile-csv",
                "template_version_id": "template.reconcile-csv@1"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(val_rec.state, ReceiptState::Completed);
    let val_id = val_rec
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("guided-validation:")
        .unwrap();

    let (_, val_proj): (_, GuidedSetupValidationProjection) = send_query(
        &mut scoped,
        &env.query(
            "GetGuidedSetupValidation",
            Some(PROJECT_A),
            json!({
                "validation_id": val_id,
                "draft_id": draft_a.to_string(),
                "draft_revision": 2
            }),
        ),
    )
    .await;
    assert_eq!(val_proj.status, GuidedSetupValidationStatus::Valid);
    assert_eq!(val_proj.preview_digest, preview.preview_digest);

    // M1: Even AFTER valid validation exists, ApplyGuidedSetup without validation_id MUST fail (ValidationMissing),
    // and ApplyGuidedSetup with validation_id but without preview_digest MUST fail (InvalidArgument).
    assert_err_code(
        scoped
            .send_command(&env.cmd(
                "ApplyGuidedSetup",
                Some(PROJECT_A),
                draft_a.as_uuid(),
                2,
                json!({ "preview_digest": preview.preview_digest }),
            ))
            .await,
        ErrorCode::ContractViolation,
        Some(ReasonCode::ValidationMissing),
    );
    assert_err_code(
        scoped
            .send_command(&env.cmd(
                "ApplyGuidedSetup",
                Some(PROJECT_A),
                draft_a.as_uuid(),
                2,
                json!({ "validation_id": val_id }),
            ))
            .await,
        ErrorCode::InvalidArgument,
        None,
    );

    // 6. ApplyGuidedSetup: wrong preview_digest refused (AppliedDraftConflict) -> right digest succeeds
    let bad_digest = Sha256Digest::from_bytes(b"stale-preview");
    assert_err_code(
        scoped
            .send_command(&env.cmd(
                "ApplyGuidedSetup",
                Some(PROJECT_A),
                draft_a.as_uuid(),
                2,
                json!({
                    "validation_id": val_id,
                    "preview_digest": bad_digest
                }),
            ))
            .await,
        ErrorCode::ContractViolation,
        Some(ReasonCode::AppliedDraftConflict),
    );

    let mut apply_cmd = env.cmd(
        "ApplyGuidedSetup",
        Some(PROJECT_A),
        draft_a.as_uuid(),
        2,
        json!({
            "template_id": "template.reconcile-csv",
            "draft_revision": 2,
            "content_hash": d_v2.content_hash,
            "validation_id": val_id,
            "preview_digest": preview.preview_digest,
            "model_policy": "forbidden",
            "mandate_ref": "mandate:operator"
        }),
    );
    let apply_rec = scoped.send_command(&apply_cmd).await.unwrap();
    assert_eq!(apply_rec.state, ReceiptState::Completed);

    // Verify Goal & Mission created, ZERO workflow_runs created (never implicit StartRun!), draft state == "applied"
    let (_, goals_after): (_, ListGoalsResponse) = send_query(
        &mut scoped,
        &env.query("ListGoals", Some(PROJECT_A), json!({})),
    )
    .await;
    let (_, missions_after): (_, ListMissionsResponse) = send_query(
        &mut scoped,
        &env.query("ListMissions", Some(PROJECT_A), json!({})),
    )
    .await;
    assert_eq!(goals_after.items.len(), 1);
    assert_eq!(missions_after.items.len(), 1);
    assert_eq!(missions_after.items[0].state, MissionState::Ready);

    // B2: Read-only SQLite assertion without opening a second UnleashStore handle
    let data_root = env.data_root().to_path_buf();
    let run_count = tokio::task::spawn_blocking(move || read_only_count_runs(&data_root))
        .await
        .unwrap();
    assert_eq!(run_count, 0, "ApplyGuidedSetup must never trigger StartRun");

    // E1 + E2: Replaying SaveGuidedSetupDraft (rev 1 -> 2) & ApplyGuidedSetup AFTER applied succeeds with new request_id,
    // while tampering mandate_ref on ApplyGuidedSetup returns IdempotencyConflict
    save_cmd.request_id = RequestId::from_u128(env.next_id());
    let save_after_apply = scoped.send_command(&save_cmd).await.unwrap();
    assert_eq!(save_after_apply.receipt_id, rec_save.receipt_id);

    apply_cmd.request_id = RequestId::from_u128(env.next_id());
    let apply_replay = scoped.send_command(&apply_cmd).await.unwrap();
    assert_eq!(apply_replay.receipt_id, apply_rec.receipt_id);

    let mut apply_tampered = apply_cmd.clone();
    apply_tampered.request_id = RequestId::from_u128(env.next_id());
    apply_tampered.payload.insert(
        String::from("mandate_ref"),
        Value::String(String::from("mandate:tampered")),
    );
    assert_err_code(
        scoped.send_command(&apply_tampered).await,
        ErrorCode::IdempotencyConflict,
        None,
    );

    // 7. Re-ApplyGuidedSetup (new command_id, expected_revision 2, identical digest) reuses application_id!
    let apply_reuse = scoped
        .send_command(&env.cmd(
            "ApplyGuidedSetup",
            Some(PROJECT_A),
            draft_a.as_uuid(),
            2,
            json!({
                "validation_id": val_id,
                "preview_digest": preview.preview_digest
            }),
        ))
        .await
        .unwrap();
    assert_eq!(apply_reuse.result_ref, apply_rec.result_ref);

    // Second Apply with conflicting digest fails with AppliedDraftConflict
    assert_err_code(
        scoped
            .send_command(&env.cmd(
                "ApplyGuidedSetup",
                Some(PROJECT_A),
                draft_a.as_uuid(),
                2,
                json!({
                    "validation_id": val_id,
                    "preview_digest": bad_digest
                }),
            ))
            .await,
        ErrorCode::ContractViolation,
        Some(ReasonCode::AppliedDraftConflict),
    );

    // 8. SaveGuidedSetupDraft after apply -> AppliedDraftImmutable
    assert_err_code(
        scoped
            .send_command(&env.cmd(
                "SaveGuidedSetupDraft",
                Some(PROJECT_A),
                draft_a.as_uuid(),
                3,
                json!({ "goal": "Mutate immutable applied draft" }),
            ))
            .await,
        ErrorCode::ContractViolation,
        Some(ReasonCode::AppliedDraftImmutable),
    );

    drop((admin, scoped));
    env.shutdown().await;
}

#[tokio::test]
async fn t_3b_b_closed_dtos_and_idempotency_across_all_34_operations() {
    let env = TestDaemon::start_with_seed(SeedMode::FullFixture).await;
    let mut admin = env.connect(ClientKind::Cli).await;
    let mut scoped = env.connect(ClientKind::Tui).await;

    // Every single one of the 20 queries must reject unknown JSON fields (`deny_unknown_fields`)
    let query_ops: Vec<(&str, Value)> = vec![
        (
            "GetGoal",
            json!({ "goal_id": GOAL_B, "unexpected": "DO_NOT_ECHO" }),
        ),
        ("ListGoals", json!({ "unexpected": "DO_NOT_ECHO" })),
        (
            "GetMission",
            json!({ "mission_id": MISSION_B, "unexpected": "DO_NOT_ECHO" }),
        ),
        ("ListMissions", json!({ "unexpected": "DO_NOT_ECHO" })),
        ("ListAgents", json!({ "unexpected": "DO_NOT_ECHO" })),
        ("ListInvocations", json!({ "unexpected": "DO_NOT_ECHO" })),
        (
            "GetInvocationManifest",
            json!({ "invocation_id": INV_A_ACTIVE, "unexpected": "DO_NOT_ECHO" }),
        ),
        ("ListAssignments", json!({ "unexpected": "DO_NOT_ECHO" })),
        (
            "GetDependency",
            json!({ "dependency_id": DEP_B.to_string(), "unexpected": "DO_NOT_ECHO" }),
        ),
        ("ListDependencies", json!({ "unexpected": "DO_NOT_ECHO" })),
        (
            "GetConversation",
            json!({ "conversation_id": CONV_B.to_string(), "unexpected": "DO_NOT_ECHO" }),
        ),
        ("ListConversations", json!({ "unexpected": "DO_NOT_ECHO" })),
        (
            "GetMessage",
            json!({ "message_id": MSG_B.to_string(), "unexpected": "DO_NOT_ECHO" }),
        ),
        (
            "SearchConversations",
            json!({ "query": "test", "unexpected": "DO_NOT_ECHO" }),
        ),
        (
            "GetDecision",
            json!({ "decision_id": DECISION_B.to_string(), "unexpected": "DO_NOT_ECHO" }),
        ),
        ("ListDecisions", json!({ "unexpected": "DO_NOT_ECHO" })),
        (
            "ListGuidedTemplates",
            json!({ "unexpected": "DO_NOT_ECHO" }),
        ),
        (
            "GetGuidedSetupDraft",
            json!({ "draft_id": Uuid::nil().to_string(), "unexpected": "DO_NOT_ECHO" }),
        ),
        (
            "GetGuidedSetupValidation",
            json!({ "validation_id": Uuid::nil().to_string(), "unexpected": "DO_NOT_ECHO" }),
        ),
        (
            "GetSetupPreview",
            json!({ "draft_id": Uuid::nil().to_string(), "unexpected": "DO_NOT_ECHO" }),
        ),
    ];
    assert_eq!(query_ops.len(), 20);
    for (op, payload) in query_ops {
        match admin.query(&env.query(op, None, payload)).await {
            Err(ClientError::Remote(err)) => {
                assert_eq!(err.code, ErrorCode::InvalidArgument, "query {op}: {err:?}");
                assert!(
                    !err.message.contains("DO_NOT_ECHO"),
                    "query {op} leaked unknown field value"
                );
            }
            other => panic!("query {op} expected InvalidArgument, got {other:?}"),
        }
    }

    // Every single one of the 14 commands must reject unknown JSON fields (`deny_unknown_fields`)
    let command_ops: Vec<(&str, Value)> = vec![
        (
            "CreateGoal",
            json!({ "title": "x", "completion_policy": "human", "definition_ref": "d", "unexpected": "DO_NOT_ECHO" }),
        ),
        (
            "ReviseGoal",
            json!({ "reason": "x", "unexpected": "DO_NOT_ECHO" }),
        ),
        (
            "ReviseMission",
            json!({ "reason": "x", "unexpected": "DO_NOT_ECHO" }),
        ),
        (
            "RequestAgentReassignment",
            json!({ "reason": "x", "unexpected": "DO_NOT_ECHO" }),
        ),
        (
            "RequestDependency",
            json!({ "producer_mission_id": MISSION_B, "consumer_mission_id": MISSION_B, "expected_resource_ref": "r", "unexpected": "DO_NOT_ECHO" }),
        ),
        (
            "SendHumanMessage",
            json!({ "body": "x", "unexpected": "DO_NOT_ECHO" }),
        ),
        (
            "RequestInterruption",
            json!({ "reason": "x", "unexpected": "DO_NOT_ECHO" }),
        ),
        (
            "RequestCorrection",
            json!({ "instructions": "x", "unexpected": "DO_NOT_ECHO" }),
        ),
        (
            "RecordGoalDecision",
            json!({ "verdict": "accept", "unexpected": "DO_NOT_ECHO" }),
        ),
        (
            "RecordMissionDecision",
            json!({ "verdict": "accept", "unexpected": "DO_NOT_ECHO" }),
        ),
        (
            "CreateGuidedSetupDraft",
            json!({ "template_id": "template.reconcile-csv", "unexpected": "DO_NOT_ECHO" }),
        ),
        (
            "SaveGuidedSetupDraft",
            json!({ "goal": "x", "unexpected": "DO_NOT_ECHO" }),
        ),
        (
            "ValidateGuidedSetup",
            json!({ "draft_id": Uuid::nil().to_string(), "unexpected": "DO_NOT_ECHO" }),
        ),
        (
            "ApplyGuidedSetup",
            json!({ "draft_id": Uuid::nil().to_string(), "unexpected": "DO_NOT_ECHO" }),
        ),
    ];
    assert_eq!(command_ops.len(), 14);
    for (op, payload) in command_ops {
        let cmd = env.cmd(
            op,
            Some(PROJECT_A),
            Uuid::from_u128(0x3bb6_0001),
            0,
            payload,
        );
        match admin.send_command(&cmd).await {
            Err(ClientError::Remote(err)) => {
                assert_eq!(
                    err.code,
                    ErrorCode::InvalidArgument,
                    "command {op}: {err:?}"
                );
                assert!(
                    !err.message.contains("DO_NOT_ECHO"),
                    "command {op} leaked unknown field value"
                );
            }
            other => panic!("command {op} expected InvalidArgument, got {other:?}"),
        }
    }

    // E6: Cross-project UUID command probes must return NotFoundOrHidden identically to unknown UUIDs (zero oracle),
    // while explicit out-of-scope envelope project_id returns ScopeDenied / AccessDenied.
    for (op, agg_foreign, agg_missing, rev, payload_foreign, payload_missing) in [
        (
            "ReviseGoal",
            GOAL_B.as_uuid(),
            Uuid::from_u128(0xdead_0101),
            1,
            json!({ "reason": "Cross project goal edit" }),
            json!({ "reason": "Missing goal edit" }),
        ),
        (
            "ReviseMission",
            MISSION_B.as_uuid(),
            Uuid::from_u128(0xdead_0102),
            1,
            json!({ "reason": "Cross project mission edit" }),
            json!({ "reason": "Missing mission edit" }),
        ),
        (
            "RequestAgentReassignment",
            N1_B.as_uuid(),
            Uuid::from_u128(0xdead_0103),
            1,
            json!({ "reason": "Cross project agent move" }),
            json!({ "reason": "Missing agent move" }),
        ),
        (
            "SendHumanMessage",
            CONV_B,
            Uuid::from_u128(0xdead_0104),
            1,
            json!({ "conversation_id": CONV_B.to_string(), "body": "Cross project msg" }),
            json!({ "conversation_id": Uuid::from_u128(0xdead_0104).to_string(), "body": "Missing conv msg" }),
        ),
        (
            "RequestInterruption",
            INV_B_DONE.as_uuid(),
            Uuid::from_u128(0xdead_0105),
            2,
            json!({ "target_kind": "invocation", "reason": "Cross project inv" }),
            json!({ "target_kind": "invocation", "reason": "Missing inv" }),
        ),
        (
            "RecordGoalDecision",
            GOAL_B.as_uuid(),
            Uuid::from_u128(0xdead_0106),
            1,
            json!({ "verdict": "rework", "owner_epoch": 0, "reviewed_revision": 1, "reason": "Cross project" }),
            json!({ "verdict": "rework", "owner_epoch": 0, "reviewed_revision": 1, "reason": "Missing goal" }),
        ),
        (
            "RecordMissionDecision",
            MISSION_B.as_uuid(),
            Uuid::from_u128(0xdead_0107),
            1,
            json!({ "verdict": "rework", "owner_epoch": 0, "reviewed_revision": 1, "reason": "Cross project" }),
            json!({ "verdict": "rework", "owner_epoch": 0, "reviewed_revision": 1, "reason": "Missing mission" }),
        ),
    ] {
        assert_hidden_or_not_found_no_oracle(
            scoped
                .send_command(&env.cmd(op, Some(PROJECT_A), agg_foreign, rev, payload_foreign))
                .await,
            scoped
                .send_command(&env.cmd(op, Some(PROJECT_A), agg_missing, rev, payload_missing))
                .await,
            op,
        );
    }

    assert_err_code(
        scoped
            .query(&env.query("ListGoals", Some(PROJECT_B), json!({})))
            .await,
        ErrorCode::ScopeDenied,
        Some(ReasonCode::AccessDenied),
    );
    assert_err_code(
        scoped
            .send_command(&env.cmd(
                "CreateGoal",
                Some(PROJECT_B),
                Uuid::from_u128(0xdead_0199),
                0,
                json!({ "title": "x", "completion_policy": "human", "definition_ref": "d" }),
            ))
            .await,
        ErrorCode::ScopeDenied,
        Some(ReasonCode::AccessDenied),
    );

    // Idempotent replay with NEW request_id + IdempotencyConflict on mutated payload
    let mut msg_cmd = env.cmd(
        "SendHumanMessage",
        Some(PROJECT_A),
        Uuid::from_u128(0x3bb6_0099),
        0,
        json!({ "body": "Idempotent message", "audience": "project" }),
    );
    let r1 = scoped.send_command(&msg_cmd).await.unwrap();
    msg_cmd.request_id = RequestId::from_u128(env.next_id());
    let r2 = scoped.send_command(&msg_cmd).await.unwrap();
    assert_eq!(r1.receipt_id, r2.receipt_id);
    assert_eq!(r1.result_ref, r2.result_ref);

    msg_cmd.request_id = RequestId::from_u128(env.next_id());
    msg_cmd.payload.insert(
        String::from("body"),
        Value::String(String::from("Tampered")),
    );
    assert_err_code(
        scoped.send_command(&msg_cmd).await,
        ErrorCode::IdempotencyConflict,
        None,
    );

    drop((admin, scoped));
    env.shutdown().await;
}

#[tokio::test]
async fn t_3b_b_review_security_and_wire_idempotency_guarantees() {
    let env = TestDaemon::start_with_seed(SeedMode::VirginGuidedSetup).await;
    let mut scoped = UnleashClient::connect(ClientConfig::new(
        env.socket.clone(),
        ClientKind::Tui,
        "fresh-unregistered-actor",
    ))
    .await
    .unwrap();
    let actor_ref = String::from("uid:fresh-unregistered-3bb");
    let stale_auth = AuthorityGeneration::from_u128(0x00de_ad00_9999);

    // E3 + S1: Virgin profile starts with ZERO rows in `principals` for fresh actor_ref.
    // Commands with stale authority_generation MUST return StaleFence / StaleAuthorityGeneration
    // BEFORE inserting into `principals`.
    let root = env.data_root().to_path_buf();
    let actor_before = actor_ref.clone();
    let principals_before = tokio::task::spawn_blocking(move || {
        read_only_query_i64(
            &root,
            "SELECT COUNT(*) FROM principals WHERE principal_id = ?1",
            &actor_before,
        )
    })
    .await
    .unwrap();
    assert_eq!(principals_before, 0);

    for (op, agg, payload) in [
        (
            "CreateGoal",
            Uuid::from_u128(0x3bb7_0001),
            json!({
                "title": "Stale Goal",
                "completion_policy": "human",
                "definition_ref": "def.stale"
            }),
        ),
        (
            "SendHumanMessage",
            Uuid::from_u128(0x3bb7_0002),
            json!({ "body": "Stale human msg", "audience": "project" }),
        ),
        (
            "RecordGoalDecision",
            Uuid::from_u128(0x3bb7_0003),
            json!({ "verdict": "accept" }),
        ),
        (
            "RequestCorrection",
            Uuid::from_u128(0x3bb7_0004),
            json!({ "instructions": "Stale correction" }),
        ),
        ("ApplyGuidedSetup", Uuid::from_u128(0x3bb7_0005), json!({})),
    ] {
        let mut c = env.cmd(op, Some(PROJECT_A), agg, 0, payload);
        c.authority_generation = stale_auth;
        assert_err_code(
            scoped.send_command(&c).await,
            ErrorCode::StaleFence,
            Some(ReasonCode::StaleAuthorityGeneration),
        );
    }

    let root_after = env.data_root().to_path_buf();
    let actor_after = actor_ref.clone();
    let principals_after = tokio::task::spawn_blocking(move || {
        read_only_query_i64(
            &root_after,
            "SELECT COUNT(*) FROM principals WHERE principal_id = ?1",
            &actor_after,
        )
    })
    .await
    .unwrap();
    assert_eq!(
        principals_after, 0,
        "stale authority_generation must never mutate principals"
    );

    // B1: Client-controlled strings must NEVER be echoed into IpcError.message
    for (op, payload) in [
        (
            "RecordGoalDecision",
            json!({ "verdict": "DO_NOT_ECHO_VERDICT" }),
        ),
        (
            "RecordMissionDecision",
            json!({ "verdict": "DO_NOT_ECHO_VERDICT_2" }),
        ),
        (
            "CreateGuidedSetupDraft",
            json!({
                "template_id": "template.reconcile-csv",
                "mode": "DO_NOT_ECHO_MODE"
            }),
        ),
        (
            "CreateGuidedSetupDraft",
            json!({
                "template_id": "DO_NOT_ECHO_TPL",
                "template_version_id": "DO_NOT_ECHO_VER"
            }),
        ),
    ] {
        let err = expect_remote_err(
            scoped
                .send_command(&env.cmd(
                    op,
                    Some(PROJECT_A),
                    Uuid::from_u128(0x3bb7_0100),
                    0,
                    payload,
                ))
                .await,
        );
        assert_eq!(err.code, ErrorCode::InvalidArgument, "{op}: {err:?}");
        assert!(
            !err.message.contains("DO_NOT_ECHO"),
            "{op} echoed client input in error message: {err:?}"
        );
    }

    // Unsupported mutation fields must be rejected explicitly (never silently dropped)
    assert_err_code(
        scoped
            .send_command(&env.cmd(
                "ReviseGoal",
                Some(PROJECT_A),
                Uuid::from_u128(0x3bb7_0201),
                1,
                json!({ "title": "Unsupported goal title edit", "reason": "test" }),
            ))
            .await,
        ErrorCode::InvalidArgument,
        None,
    );
    assert_err_code(
        scoped
            .send_command(&env.cmd(
                "ReviseMission",
                Some(PROJECT_A),
                Uuid::from_u128(0x3bb7_0202),
                1,
                json!({ "mandate": "Unsupported mandate edit", "reason": "test" }),
            ))
            .await,
        ErrorCode::InvalidArgument,
        None,
    );

    // E2: Mismatched aggregate_id vs payload identifier must return InvalidArgument
    let agg_expected = Uuid::from_u128(0x3bb7_0301);
    let agg_other = Uuid::from_u128(0x3bb7_0302);
    for (op, payload) in [
        (
            "RequestAgentReassignment",
            json!({ "agent_id": agg_other, "reason": "mismatch" }),
        ),
        (
            "SendHumanMessage",
            json!({ "conversation_id": agg_other.to_string(), "body": "mismatch" }),
        ),
        (
            "RequestCorrection",
            json!({ "step_id": agg_other, "instructions": "mismatch" }),
        ),
        (
            "ValidateGuidedSetup",
            json!({ "draft_id": agg_other.to_string() }),
        ),
        (
            "ApplyGuidedSetup",
            json!({ "draft_id": agg_other.to_string() }),
        ),
    ] {
        assert_err_code(
            scoped
                .send_command(&env.cmd(op, Some(PROJECT_A), agg_expected, 0, payload))
                .await,
            ErrorCode::InvalidArgument,
            None,
        );
    }

    drop(scoped);
    env.shutdown().await;
}

#[tokio::test]
async fn t_3b_b_read_only_recovery_blocks_writes_and_allows_replays() {
    let env = TestDaemon::start_with_seed(SeedMode::FullFixture).await;
    let mut admin = env.connect(ClientKind::Cli).await;

    // 1. Commit one CAS-marked command while Ready (`wire_digest_v2` stored in `object_references`).
    let goal_cas = GoalId::from_u128(0x3bb8_0001);
    let mut cas_cmd = env.cmd(
        "CreateGoal",
        Some(PROJECT_A),
        goal_cas.as_uuid(),
        0,
        json!({
            "title": "CAS Goal Before RO",
            "completion_policy": "human",
            "definition_ref": "def.ro.cas"
        }),
    );
    let cas_receipt = admin.send_command(&cas_cmd).await.unwrap();
    assert_eq!(cas_receipt.state, ReceiptState::Completed);

    // Prepare legacy (no `wire_digest_v2` CAS marker) commands before transitioning to `read_only_recovery`.
    let goal_leg_fresh = GoalId::from_u128(0x3bb8_0002);
    let leg_fresh_cid = CommandId::from_u128(0x3bb8_1002);
    let leg_fresh_env = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x3bb8_2002),
        command_id: leg_fresh_cid,
        authority_generation: env.auth,
        actor_ref: None,
        project_id: Some(PROJECT_A),
        aggregate_id: goal_leg_fresh.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: String::from("CreateGoal"),
        payload: serde_json::from_value(json!({
            "title": "Legacy Fresh Actor Goal",
            "completion_policy": "human",
            "definition_ref": "def.ro.legacy.fresh",
            "owner_kind": "agent",
            "owner_id": N1_A.to_string(),
        }))
        .unwrap(),
    };
    let leg_fresh_env_seed = leg_fresh_env.clone();

    let goal_leg_admin = GoalId::from_u128(0x3bb8_0003);
    let leg_admin_cid = CommandId::from_u128(0x3bb8_1003);
    let leg_admin_env = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x3bb8_2003),
        command_id: leg_admin_cid,
        authority_generation: env.auth,
        actor_ref: None,
        project_id: Some(PROJECT_A),
        aggregate_id: goal_leg_admin.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: String::from("CreateGoal"),
        payload: serde_json::from_value(json!({
            "title": "Legacy Admin Goal",
            "completion_policy": "human",
            "definition_ref": "def.ro.legacy.admin"
        }))
        .unwrap(),
    };
    let leg_admin_env_seed = leg_admin_env.clone();
    let admin_actor_ref = format!("uid:{}", effective_uid());
    let admin_actor = ActorId::new(admin_actor_ref.clone()).unwrap();
    let fresh_actor_ref = String::from("uid:fresh-unregistered-3bb");
    let fresh_actor = ActorId::new(fresh_actor_ref.clone()).unwrap();

    let goal_cfg = [
        (
            fresh_actor,
            leg_fresh_env_seed,
            goal_leg_fresh,
            None,
            Some(N1_A),
        ),
        (
            admin_actor,
            leg_admin_env_seed,
            goal_leg_admin,
            Some(admin_actor_ref),
            None,
        ),
    ];

    drop(admin);
    let env = env
        .restart_with_store_mutation(move |store| {
            // Seed legacy `CreateGoal` receipts directly in store (no CAS `wire_digest_v2` marker).
            for (actor, env, goal_id, owner_principal_id, owner_agent_id) in goal_cfg {
                store
                    .commit_command(CommitCommandRequest {
                        actor_id: actor,
                        envelope: env.clone(),
                        target_aggregate: AggregateKind::Goal,
                        operation_id: None,
                        receipt_state: ReceiptState::Completed,
                        result_ref: Some(format!("goal:{goal_id}")),
                        retention_days_override: None,
                        fence_assertion: None,
                        mutation: CommandMutation::CreateGoal {
                            goal_id,
                            project_id: PROJECT_A,
                            owner_principal_id,
                            owner_agent_id,
                            completion_policy: CompletionPolicy::Human,
                            definition_ref: String::from("def.ro.legacy"),
                        },
                        events: vec![EventAppendSpec {
                            event_type: String::from("GoalCreated"),
                            aggregate_type: AggregateKind::Goal,
                            aggregate_id: goal_id.as_uuid(),
                            aggregate_revision: Revision::new(1),
                            project_id: Some(PROJECT_A),
                            correlation_id: env.request_id.as_uuid(),
                            causation_kind: EventCausationKind::Command,
                            causation_id: None,
                            payload: Map::new(),
                            sensitivity: Sensitivity::Project,
                            outbox_destinations: Vec::new(),
                        }],
                        capacity_reservations: Vec::new(),
                        budget_reservations: Vec::new(),
                    })
                    .unwrap();
            }
            store.enter_read_only_recovery().unwrap();
        })
        .await;
    assert_eq!(env.daemon.mode(), DaemonMode::ReadOnlyRecovery);

    let root = env.data_root().to_path_buf();
    let (
        principals_before,
        fresh_principal_before,
        obj_records_before,
        obj_pins_before,
        obj_refs_before,
    ) = tokio::task::spawn_blocking(move || {
        (
            read_only_count(&root, "SELECT COUNT(*) FROM principals"),
            read_only_query_i64(
                &root,
                "SELECT COUNT(*) FROM principals WHERE principal_id = ?1",
                "uid:fresh-unregistered-3bb",
            ),
            read_only_count(&root, "SELECT COUNT(*) FROM object_records"),
            read_only_count(&root, "SELECT COUNT(*) FROM object_pins"),
            read_only_count(&root, "SELECT COUNT(*) FROM object_references"),
        )
    })
    .await
    .unwrap();
    assert_eq!(fresh_principal_before, 0);

    let mut admin = env.connect(ClientKind::Cli).await;
    let mut fresh_client = UnleashClient::connect(ClientConfig::new(
        env.socket.clone(),
        ClientKind::Tui,
        "fresh-unregistered-actor",
    ))
    .await
    .unwrap();

    // 2. New write commands by fresh unregistered actor and admin MUST fail immediately with RecoveryInProgress.
    for (op, agg, payload) in [
        (
            "CreateGoal",
            Uuid::from_u128(0x3bb8_3001),
            json!({
                "title": "New Goal Blocked in RO",
                "completion_policy": "human",
                "definition_ref": "def.ro.blocked"
            }),
        ),
        (
            "SendHumanMessage",
            Uuid::from_u128(0x3bb8_3002),
            json!({ "body": "Blocked msg in RO", "audience": "project" }),
        ),
        (
            "RecordGoalDecision",
            goal_cas.as_uuid(),
            json!({ "verdict": "accept" }),
        ),
        (
            "RequestCorrection",
            STEP_A_OK.as_uuid(),
            json!({ "instructions": "Blocked correction in RO" }),
        ),
        (
            "CreateGuidedSetupDraft",
            Uuid::from_u128(0x3bb8_3003),
            json!({ "template_id": "template.reconcile-csv" }),
        ),
        (
            "ApplyGuidedSetup",
            Uuid::from_u128(0x3bb8_3004),
            json!({
                "validation_id": Uuid::from_u128(0x3bb8_4004).to_string(),
                "preview_digest": Sha256Digest::from_bytes(b"ro-preview").as_prefixed_str()
            }),
        ),
    ] {
        assert_err_code(
            fresh_client
                .send_command(&env.cmd(op, Some(PROJECT_A), agg, 0, payload.clone()))
                .await,
            ErrorCode::ResourceBusy,
            Some(ReasonCode::RecoveryInProgress),
        );
        assert_err_code(
            admin
                .send_command(&env.cmd(op, Some(PROJECT_A), agg, 0, payload))
                .await,
            ErrorCode::ResourceBusy,
            Some(ReasonCode::RecoveryInProgress),
        );
    }

    // 3. Replay of CAS-marked command succeeds cleanly in ReadOnlyRecovery without writes,
    //    and tampering its payload still fails with IdempotencyConflict without writes.
    cas_cmd.request_id = RequestId::from_u128(env.next_id());
    let cas_replayed = admin.send_command(&cas_cmd).await.unwrap();
    assert_eq!(cas_replayed.receipt_id, cas_receipt.receipt_id);
    assert_eq!(cas_replayed.state, ReceiptState::Completed);

    let mut cas_tampered = cas_cmd;
    cas_tampered.request_id = RequestId::from_u128(env.next_id());
    cas_tampered
        .payload
        .insert(String::from("title"), json!("Tampered CAS Title"));
    assert_err_code(
        admin.send_command(&cas_tampered).await,
        ErrorCode::IdempotencyConflict,
        None,
    );

    let (_, ro_goal): (_, GoalProjection) = send_query(
        &mut fresh_client,
        &env.query("GetGoal", Some(PROJECT_A), json!({ "goal_id": goal_cas })),
    )
    .await;
    assert_eq!(ro_goal.goal_id, goal_cas);

    // 4. Legacy replay without `wire_digest_v2` CAS marker (`ProceedLegacyReplay`) succeeds cleanly
    //    even for fresh actor without `principals` row and NEVER writes any CAS marker or principal.
    let mut leg_fresh_replay = leg_fresh_env;
    leg_fresh_replay.request_id = RequestId::from_u128(env.next_id());
    let leg_fresh_receipt = fresh_client.send_command(&leg_fresh_replay).await.unwrap();
    assert_eq!(leg_fresh_receipt.state, ReceiptState::Completed);

    let mut leg_fresh_tampered = leg_fresh_replay;
    leg_fresh_tampered.request_id = RequestId::from_u128(env.next_id());
    leg_fresh_tampered
        .payload
        .insert(String::from("title"), json!("Tampered Legacy Title"));
    assert_err_code(
        fresh_client.send_command(&leg_fresh_tampered).await,
        ErrorCode::IdempotencyConflict,
        None,
    );

    let mut leg_admin_replay = leg_admin_env;
    leg_admin_replay.request_id = RequestId::from_u128(env.next_id());
    let leg_admin_receipt = admin.send_command(&leg_admin_replay).await.unwrap();
    assert_eq!(leg_admin_receipt.state, ReceiptState::Completed);

    // 5. Verify ZERO new rows written across principals and all CAS tables in ReadOnlyRecovery.
    let root_after = env.data_root().to_path_buf();
    let (
        principals_after,
        fresh_principal_after,
        obj_records_after,
        obj_pins_after,
        obj_refs_after,
    ) = tokio::task::spawn_blocking(move || {
        (
            read_only_count(&root_after, "SELECT COUNT(*) FROM principals"),
            read_only_query_i64(
                &root_after,
                "SELECT COUNT(*) FROM principals WHERE principal_id = ?1",
                "uid:fresh-unregistered-3bb",
            ),
            read_only_count(&root_after, "SELECT COUNT(*) FROM object_records"),
            read_only_count(&root_after, "SELECT COUNT(*) FROM object_pins"),
            read_only_count(&root_after, "SELECT COUNT(*) FROM object_references"),
        )
    })
    .await
    .unwrap();

    assert_eq!(principals_after, principals_before);
    assert_eq!(fresh_principal_after, 0);
    assert_eq!(obj_records_after, obj_records_before);
    assert_eq!(obj_pins_after, obj_pins_before);
    assert_eq!(obj_refs_after, obj_refs_before);

    drop((admin, fresh_client));
    env.shutdown().await;
}

#[tokio::test]
async fn t_3b_b_proceed_legacy_replay_bypasses_live_state_prechecks() {
    let env = TestDaemon::start_with_seed(SeedMode::FullFixture).await;
    let conv_legacy = Uuid::from_u128(0x3bb9_0001);
    let msg_legacy_cid = CommandId::from_u128(0x3bb9_1001);
    let msg_2_cid = CommandId::from_u128(0x3bb9_1002);
    let int_legacy_cid = CommandId::from_u128(0x3bb9_1003);
    let goal_retired = GoalId::from_u128(0x3bb9_0004);
    let goal_retired_cid = CommandId::from_u128(0x3bb9_1004);

    let actor_ref = format!("uid:{}", effective_uid());
    let actor = ActorId::new(actor_ref.clone()).unwrap();
    let auth = env.auth;

    let retired_goal_env = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x3bb9_2004),
        command_id: goal_retired_cid,
        authority_generation: auth,
        actor_ref: None,
        project_id: Some(PROJECT_A),
        aggregate_id: goal_retired.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: String::from("CreateGoal"),
        payload: serde_json::from_value(json!({
            "title": "Agent Owned Legacy Goal",
            "completion_policy": "human",
            "definition_ref": "def.legacy.agent",
            "owner_kind": "agent",
            "owner_id": N0_A.to_string(),
        }))
        .unwrap(),
    };
    let retired_goal_env_seed = retired_goal_env.clone();

    let env = env
        .restart_with_store_mutation(move |store| {
            // A. Legacy SendHumanMessage without CAS marker, then advance conversation revision to 2.
            store
                .send_human_message(SendHumanMessageRequest {
                    actor_id: actor.clone(),
                    command_id: msg_legacy_cid,
                    request_id: RequestId::from_u128(0x3bb9_2001),
                    authority_generation: auth,
                    conversation_id: Some(conv_legacy),
                    project_id: Some(PROJECT_A),
                    mission_id: None,
                    subject_kind: ConversationSubjectKind::Project,
                    subject_id: PROJECT_A.to_string(),
                    title: None,
                    sender_principal_id: actor_ref.clone(),
                    recipient_agent_id: None,
                    audience: StoreMessageAudience::Project,
                    body_text: String::from("Legacy human message"),
                    attachments: Vec::new(),
                    visible_to_n2: true,
                    needs_processing: false,
                    scheduled_invocation_id: None,
                })
                .unwrap();
            store
                .send_human_message(SendHumanMessageRequest {
                    actor_id: actor.clone(),
                    command_id: msg_2_cid,
                    request_id: RequestId::from_u128(0x3bb9_2002),
                    authority_generation: auth,
                    conversation_id: Some(conv_legacy),
                    project_id: Some(PROJECT_A),
                    mission_id: None,
                    subject_kind: ConversationSubjectKind::Project,
                    subject_id: PROJECT_A.to_string(),
                    title: None,
                    sender_principal_id: actor_ref.clone(),
                    recipient_agent_id: None,
                    audience: StoreMessageAudience::Project,
                    body_text: String::from("Second message advancing revision"),
                    attachments: Vec::new(),
                    visible_to_n2: true,
                    needs_processing: false,
                    scheduled_invocation_id: None,
                })
                .unwrap();

            // B. Legacy CreateGoal owned by N0_A, then mark N0_A retired.
            store
                .commit_command(CommitCommandRequest {
                    actor_id: actor.clone(),
                    envelope: retired_goal_env_seed.clone(),
                    target_aggregate: AggregateKind::Goal,
                    operation_id: None,
                    receipt_state: ReceiptState::Completed,
                    result_ref: Some(format!("goal:{goal_retired}")),
                    retention_days_override: None,
                    fence_assertion: None,
                    mutation: CommandMutation::CreateGoal {
                        goal_id: goal_retired,
                        project_id: PROJECT_A,
                        owner_principal_id: None,
                        owner_agent_id: Some(N0_A),
                        completion_policy: CompletionPolicy::Human,
                        definition_ref: String::from("def.legacy.agent"),
                    },
                    events: vec![EventAppendSpec {
                        event_type: String::from("GoalCreated"),
                        aggregate_type: AggregateKind::Goal,
                        aggregate_id: goal_retired.as_uuid(),
                        aggregate_revision: Revision::new(1),
                        project_id: Some(PROJECT_A),
                        correlation_id: retired_goal_env_seed.request_id.as_uuid(),
                        causation_kind: EventCausationKind::Command,
                        causation_id: None,
                        payload: Map::new(),
                        sensitivity: Sensitivity::Project,
                        outbox_destinations: Vec::new(),
                    }],
                    capacity_reservations: Vec::new(),
                    budget_reservations: Vec::new(),
                })
                .unwrap();

            // C. Legacy RequestInterruption targeting INV_A_ACTIVE (at revision 2 after startup
            //    recovery), then mark ATT_A_RUNNING `ended` and N0_A `retired`.
            store
                .request_interruption(RequestInterruptionRequest {
                    actor_id: actor,
                    command_id: int_legacy_cid,
                    request_id: RequestId::from_u128(0x3bb9_2003),
                    authority_generation: auth,
                    target: InterruptionTarget::Invocation(INV_A_ACTIVE),
                    expected_revision: Revision::new(2),
                    reason: String::from("Legacy interruption"),
                })
                .unwrap();

            store
                .execute_in_writer_tx(WriteCriticality::Normal, |tx, _now| {
                    tx.execute(
                        "UPDATE invocation_attempts
                            SET state = 'ended', ended_at_ms = 1700000009000
                          WHERE attempt_id = ?1",
                        [ATT_A_RUNNING.to_string()],
                    )?;
                    tx.execute(
                        "UPDATE agents SET state = 'retired' WHERE agent_id = ?1",
                        [N0_A.to_string()],
                    )?;
                    Ok(())
                })
                .unwrap();
        })
        .await;

    let root_before = env.data_root().to_path_buf();
    let obj_refs_before = tokio::task::spawn_blocking(move || {
        read_only_count(&root_before, "SELECT COUNT(*) FROM object_references")
    })
    .await
    .unwrap();

    let mut admin = env.connect(ClientKind::Cli).await;

    // 1. Replay SendHumanMessage with initial expected_revision=0 even though conv_legacy is now at revision=2.
    let mut replay_msg = env.cmd(
        "SendHumanMessage",
        Some(PROJECT_A),
        conv_legacy,
        0,
        json!({
            "conversation_id": conv_legacy.to_string(),
            "audience": "project",
            "body": "Legacy human message"
        }),
    );
    replay_msg.command_id = msg_legacy_cid;
    let r_msg = admin.send_command(&replay_msg).await.unwrap();
    assert_eq!(r_msg.state, ReceiptState::Completed);

    // 2. Replay CreateGoal whose owner N0_A is now retired.
    let mut replay_goal = retired_goal_env;
    replay_goal.request_id = RequestId::from_u128(env.next_id());
    let r_goal = admin.send_command(&replay_goal).await.unwrap();
    assert_eq!(r_goal.state, ReceiptState::Completed);

    // 3. Replay RequestInterruption targeting ATT_A_RUNNING which is now ended.
    let mut replay_int = env.cmd(
        "RequestInterruption",
        Some(PROJECT_A),
        ATT_A_RUNNING,
        2,
        json!({
            "target_kind": "attempt",
            "target_id": ATT_A_RUNNING.to_string(),
            "reason": "Legacy interruption"
        }),
    );
    replay_int.command_id = int_legacy_cid;
    let r_int = admin.send_command(&replay_int).await.unwrap();
    assert_eq!(r_int.state, ReceiptState::Accepted);

    // ProceedLegacyReplay must never append CAS markers to `object_references`.
    let root_after = env.data_root().to_path_buf();
    let obj_refs_after = tokio::task::spawn_blocking(move || {
        read_only_count(&root_after, "SELECT COUNT(*) FROM object_references")
    })
    .await
    .unwrap();
    assert_eq!(obj_refs_after, obj_refs_before);

    drop(admin);
    env.shutdown().await;
}
