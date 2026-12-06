// SPDX-License-Identifier: Apache-2.0
//! T-F004-009 (`REQ-ORCH-009`) & T-F004-010 (`REQ-ORCH-010`) — qualification V1 F004 :
//! - Discovery F009 + liaison tardive sur slot vierge sans modifier le slot engagé, puis trois
//!   agents N concurrents partageant le même rôle sur portées séparées avec zéro fuite de contexte.
//! - Conflit Git réel déclenchant arbitrage N+2, création de mission/agent d'intégration spécialisé,
//!   résolution vers commit de fusion à deux parents, préparation/publication et observations
//!   attribuées à des auteurs distincts (arbitre N+2 vs exécuteur N vs observateur harness).

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::similar_names,
    reason = "Suite d'intégration réelle sur socket Unix, SQLite WAL, CAS et dépôts Git locaux"
)]

#[allow(
    dead_code,
    reason = "Les suites qui partagent cette fixture en utilisent des parties différentes"
)]
#[expect(
    clippy::unwrap_used,
    reason = "Les helpers Store partagés vérifient leurs données de fixture"
)]
#[path = "../../unleash-store/tests/support/workflow_run.rs"]
mod workflow_run;

use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::process::Command;
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{
    AuthVerifierPort, AuthenticatedSession, Capability, DaemonConfig, DaemonHandle,
    DaemonStartOutcome, PeerUidAuthVerifier, UnleashDaemon,
};
use unleash_domain::{
    ActionId, ActorId, AgentId, AgentLevel, AgentState, AuthorityGeneration, CommandId,
    CompletionPolicy, DiscoveryReceiptId, EvidenceId, GoalId, MissionId, MissionState, ProjectId,
    RequestId, Revision, Sha256Digest,
};
use unleash_platform::{PeerCredentials, effective_uid};
use unleash_protocol::dto::{
    ConversationDetailResponse, GetIntegrationResponse, ListAgentsResponse, ListDecisionsResponse,
    ReadEvidenceResponse, RegistrySearchResponse, RegistryVersionProjection, RoleBindingProjection,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, GitObjectFormat, GitObjectId,
    HelloRequest, IpcError, ProtocolVersion, QueryEnvelope, ReasonCode, ReceiptState,
    canonical_sha256, canonicalize_to_vec,
};
use unleash_store::{
    AggregateKind, CommandMutation, CommitCommandRequest, PrepareObjectRequest,
    PublishObjectReferenceRequest, StoreConfig, UnleashStore, WriteCriticality,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;
use workflow_run::RUN;

const HARNESS_SERVICE_PRINCIPAL: &str = "harness:trusted-observer";

const N2_AGENT: AgentId = AgentId::from_u128(0xF004_0901);
const N1_AGENT: AgentId = AgentId::from_u128(0xF004_0902);
const INTEGRATOR_N: AgentId = AgentId::from_u128(0xF004_1003);

struct OrchAuthVerifier {
    allowed_project: ProjectId,
}

impl AuthVerifierPort for OrchAuthVerifier {
    fn authenticate_peer(
        &self,
        peer: PeerCredentials,
        hello: &HelloRequest,
    ) -> Result<AuthenticatedSession, IpcError> {
        if hello.client_kind == ClientKind::Worker
            && hello.capabilities.iter().any(|c| c == "harness:service")
        {
            let mut caps = HashSet::new();
            caps.insert(Capability::QueryDaemonDiagnostic);
            caps.insert(Capability::WorkerReport);
            return Ok(AuthenticatedSession {
                peer_creds: peer,
                client_kind: ClientKind::Worker,
                actor_ref: String::from(HARNESS_SERVICE_PRINCIPAL),
                actor_id: ActorId::new(HARNESS_SERVICE_PRINCIPAL).unwrap(),
                capabilities: caps,
                allowed_projects: None,
            });
        }
        if hello.client_kind == ClientKind::Worker
            && let Some(worker_actor) = hello
                .capabilities
                .iter()
                .find(|c| c.starts_with("worker:agent:"))
        {
            let mut caps = HashSet::new();
            caps.insert(Capability::QueryDaemonDiagnostic);
            caps.insert(Capability::WorkerReport);
            return Ok(AuthenticatedSession {
                peer_creds: peer,
                client_kind: ClientKind::Worker,
                actor_ref: worker_actor.clone(),
                actor_id: ActorId::new(worker_actor).unwrap(),
                capabilities: caps,
                allowed_projects: None,
            });
        }
        let mut session = PeerUidAuthVerifier.authenticate_peer(peer, hello)?;
        match hello.client_version.as_str() {
            "agent-n2" => {
                session.actor_ref = format!("agent:{N2_AGENT}");
                session.actor_id = ActorId::new(&session.actor_ref).unwrap();
            }
            "agent-n1" => {
                session.actor_ref = format!("agent:{N1_AGENT}");
                session.actor_id = ActorId::new(&session.actor_ref).unwrap();
            }
            "scope-a" => {
                session.allowed_projects = Some([self.allowed_project].into_iter().collect());
            }
            _ => {}
        }
        Ok(session)
    }
}

struct Bench {
    data: TempDir,
    rdv: TempDir,
    handle: Option<DaemonHandle>,
    socket: PathBuf,
    auth: AuthorityGeneration,
    seq: Arc<AtomicU64>,
}

impl Bench {
    fn prepare_dirs(prefix: &str) -> (TempDir, TempDir) {
        let data = local_test_dir(&format!("{prefix}-dat")).unwrap();
        let rdv = local_test_dir(&format!("{prefix}-rdv")).unwrap();
        std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        (data, rdv)
    }

    async fn start_from_dirs(data: TempDir, rdv: TempDir, project: ProjectId) -> Self {
        let cfg = DaemonConfig {
            data_root: Some(data.path().to_path_buf()),
            rendezvous_dir: Some(rdv.path().to_path_buf()),
            auth_verifier: Arc::new(OrchAuthVerifier {
                allowed_project: project,
            }),
            ..DaemonConfig::default()
        };
        let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg).await.unwrap() else {
            panic!("daemon attendu démarré");
        };
        let socket = handle.socket_path().to_path_buf();
        let probe = UnleashClient::connect(ClientConfig::new(
            socket.clone(),
            ClientKind::Cli,
            "bootstrap-probe",
        ))
        .await
        .unwrap();
        let auth = probe.hello().authority_generation;
        drop(probe);
        Self {
            data,
            rdv,
            handle: Some(handle),
            socket,
            auth,
            seq: Arc::new(AtomicU64::new(10_000)),
        }
    }

    async fn connect(&self, kind: ClientKind, version: &str) -> UnleashClient {
        UnleashClient::connect(ClientConfig::new(self.socket.clone(), kind, version))
            .await
            .unwrap()
    }

    async fn connect_caps(
        &self,
        kind: ClientKind,
        version: &str,
        caps: Vec<String>,
    ) -> UnleashClient {
        UnleashClient::connect(
            ClientConfig::new(self.socket.clone(), kind, version).with_capabilities(caps),
        )
        .await
        .unwrap()
    }

    fn next_id(&self) -> u128 {
        u128::from(self.seq.fetch_add(1, Ordering::Relaxed))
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
            project_id,
            query_type: query_type.to_owned(),
            payload: serde_json::from_value(payload).unwrap(),
        }
    }

    fn open_ro(&self) -> Connection {
        Connection::open_with_flags(
            self.data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    async fn shutdown(mut self) {
        if let Some(h) = self.handle.take() {
            h.shutdown_graceful("test f004 terminé").await.unwrap();
        }
        drop((self.data, self.rdv));
    }
}

fn expect_ipc_error(
    res: Result<CommandReceipt, ClientError>,
    expected_code: ErrorCode,
) -> IpcError {
    match res {
        Err(ClientError::Remote(ipc)) => {
            assert_eq!(
                ipc.code, expected_code,
                "code IPC attendu {expected_code:?}, reçu {ipc:?}"
            );
            ipc
        }
        other => panic!("erreur IPC {expected_code:?} attendue, reçu {other:?}"),
    }
}

fn retain_evidence_bundle(
    store: &UnleashStore,
    project: ProjectId,
    ev_id: EvidenceId,
    producer: &str,
    payload: &[u8],
) -> Sha256Digest {
    let hash = Sha256Digest::from_bytes(payload);
    let handle = store
        .prepare_object(PrepareObjectRequest {
            object_hash: hash,
            byte_length: payload.len() as u64,
            media_type: "application/json".to_owned(),
            owner_kind: "evidence".to_owned(),
            owner_id: ev_id.to_string(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&handle, payload).unwrap();
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            object_hash: hash,
            pin_id: handle.pin_id,
            object_generation: handle.object_generation,
            owner_kind: "evidence".to_owned(),
            owner_id: ev_id.to_string(),
            source_field: "bundle".to_owned(),
        })
        .unwrap();
    let producer_owned = producer.to_owned();
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "UPDATE object_records SET project_id = ?1 WHERE object_hash = ?2",
                params![project.to_string(), hash.as_prefixed_str()],
            )?;
            tx.execute(
                "INSERT INTO evidence(evidence_id, kind, snapshot_ref, object_hash, producer_id, observed_at_ms, schema_version, availability)
                 VALUES (?1, 'observation', ?2, ?3, ?4, ?5, 1, 'available')",
                params![
                    ev_id.to_string(),
                    format!("snap:{ev_id}"),
                    hash.as_prefixed_str(),
                    producer_owned,
                    now.as_i64(),
                ],
            )?;
            Ok(())
        })
        .unwrap();
    hash
}

fn seed_custom_discovery_receipt(
    store: &UnleashStore,
    disc_id: DiscoveryReceiptId,
    project_id: ProjectId,
    auth_gen: AuthorityGeneration,
    decision: &str,
    cas_doc: &Value,
) {
    let bytes = canonicalize_to_vec(cas_doc).unwrap();
    let content_hash = Sha256Digest::from_bytes(&bytes);
    let handle = store
        .prepare_object(PrepareObjectRequest {
            object_hash: content_hash,
            byte_length: u64::try_from(bytes.len()).unwrap(),
            media_type: String::from("application/json"),
            owner_kind: String::from("discovery_receipt"),
            owner_id: disc_id.to_string(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&handle, &bytes).unwrap();
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            pin_id: handle.pin_id,
            object_hash: content_hash,
            object_generation: handle.object_generation,
            owner_kind: String::from("discovery_receipt"),
            owner_id: disc_id.to_string(),
            source_field: String::from("content_hash"),
        })
        .unwrap();
    let decision_owned = decision.to_owned();
    let intent_id = Uuid::new_v4();
    let query_id = Uuid::new_v4();
    let rcpt_id = Uuid::new_v4();
    let i_cmd = Uuid::new_v4();
    let q_cmd = Uuid::new_v4();
    let d_cmd = Uuid::new_v4();
    let i_rcpt = Uuid::new_v4();
    let q_rcpt = Uuid::new_v4();
    let actor = format!("uid:{}", effective_uid());
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let _ = tx.execute(
                "INSERT OR IGNORE INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                 VALUES(?1, 'user', ?1, 'active', ?2)",
                params![actor, now.as_i64()],
            );
            for (rid, cid) in [(i_rcpt, i_cmd), (q_rcpt, q_cmd), (rcpt_id, d_cmd)] {
                tx.execute(
                    "INSERT INTO command_receipts(
                        actor_id, command_id, authority_generation, receipt_id, request_id,
                        command_type, command_digest, aggregate_id, state, response_state,
                        response_json, response_retained_until_ms, committed_at_ms
                     ) VALUES(?1, ?2, ?3, ?4, ?2, 'RecordDiscoveryDecision', ?5, ?2, 'completed', 'full', '{}', ?6, ?7)",
                    params![
                        actor,
                        cid.to_string(),
                        auth_gen.to_string(),
                        rid.to_string(),
                        content_hash.as_prefixed_str(),
                        now.as_i64() + 86_400_000,
                        now.as_i64(),
                    ],
                )?;
            }
            tx.execute(
                "INSERT INTO work_intents(
                    intent_id, project_id, mission_id, category, objective,
                    constraints_json, owner_principal_id, authority_generation,
                    command_receipt_id, revision, created_at_ms
                 ) VALUES(?1, ?2, NULL, 'technical_resource', 'reuse discovery', '[]', ?3, ?4, ?5, 1, ?6)",
                params![
                    intent_id.to_string(),
                    project_id.to_string(),
                    actor,
                    auth_gen.to_string(),
                    i_rcpt.to_string(),
                    now.as_i64(),
                ],
            )?;
            tx.execute(
                "INSERT INTO discovery_queries(
                    query_id, project_id, project_revision, intent_id, intent_revision,
                    mission_id, mission_revision, command_id, owner_principal_id,
                    authority_generation, command_receipt_id, request_json, page_json,
                    coverage_ref, catalog_revision, observed_at_ms
                 ) VALUES(?1, ?2, 1, ?3, 1, NULL, NULL, ?4, ?5, ?6, ?7, '{}', '{}', 'local', 1, ?8)",
                params![
                    query_id.to_string(),
                    project_id.to_string(),
                    intent_id.to_string(),
                    q_cmd.to_string(),
                    actor,
                    auth_gen.to_string(),
                    q_rcpt.to_string(),
                    now.as_i64(),
                ],
            )?;
            tx.execute(
                "INSERT INTO discovery_query_access_observations(query_id, actor_suspensions_json)
                 VALUES(?1, '[]')",
                [query_id.to_string()],
            )?;
            tx.execute(
                "INSERT INTO discovery_receipts(discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms)
                 VALUES(?1, ?2, ?3, ?4, ?5)",
                params![
                    disc_id.to_string(),
                    auth_gen.to_string(),
                    decision_owned,
                    content_hash.as_prefixed_str(),
                    now.as_i64(),
                ],
            )?;
            tx.execute(
                "INSERT INTO discovery_receipt_details(
                    discovery_receipt_id, decision_id, command_receipt_id, project_id,
                    query_id, owner_principal_id, object_generation, valid_until_ms
                 ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, 1, ?7)",
                params![
                    disc_id.to_string(),
                    Uuid::new_v4().to_string(),
                    rcpt_id.to_string(),
                    project_id.to_string(),
                    query_id.to_string(),
                    actor,
                    now.as_i64() + 86_400_000,
                ],
            )?;
            Ok(())
        })
        .unwrap();
}

fn seed_hierarchy_agent(
    store: &UnleashStore,
    actor: &ActorId,
    cmd_n: u128,
    project: ProjectId,
    agent_id: AgentId,
    level: AgentLevel,
    (parent, creator): (Option<AgentId>, Option<AgentId>),
) {
    let auth = store.active_authority_generation().unwrap();
    store
        .commit_command(CommitCommandRequest {
            actor_id: actor.clone(),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(cmd_n),
                command_id: CommandId::from_u128(cmd_n),
                authority_generation: auth,
                actor_ref: None,
                project_id: Some(project),
                aggregate_id: agent_id.as_uuid(),
                expected_revision: Revision::INITIAL,
                command_type: String::from("CreateAgent"),
                payload: Map::new(),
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
                project_id: Some(project),
                state: AgentState::Active,
            },
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        })
        .unwrap();
    let pref = format!("agent:{agent_id}");
    store.register_principal(&pref, "agent", &pref).unwrap();
}

fn deterministic_version_uuid(registry_version_id: &str) -> Uuid {
    let digest = Sha256Digest::from_bytes(registry_version_id.as_bytes());
    let mut bytes = [0_u8; 16];
    for (dst, src) in bytes.iter_mut().zip(digest.as_raw_bytes().iter()) {
        *dst = *src;
    }
    Uuid::from_bytes(bytes)
}

// ============================================================================
// T-F004-009 / REQ-ORCH-009
// ============================================================================

#[tokio::test]
async fn t_f004_009_discovery_then_three_concurrent_same_role_agents_and_late_slot_binding() {
    let (data, rdv) = Bench::prepare_dirs("f004-009");
    let data_path = data.path().to_path_buf();

    let goal_id = GoalId::from_u128(0xF004_0910);
    let m_alpha = MissionId::from_u128(0xF004_0921);
    let m_beta = MissionId::from_u128(0xF004_0922);
    let m_gamma = MissionId::from_u128(0xF004_0923);
    let ev_scope = EvidenceId::from_u128(0xF004_0930);
    let disc_reuse = DiscoveryReceiptId::from_u128(0xF004_09D1);

    let (proj_a, role_v1_str, auth_gen) = tokio::task::spawn_blocking(move || {
        let mut cfg = StoreConfig::new(&data_path);
        cfg.owner_uid = effective_uid();
        let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
        let (fixture, create_run_cmd, caller) = workflow_run::prepare_with_role_and_entry_documents(
            cfg,
            actor.clone(),
            AgentLevel::N,
            |wf, scope, project| {
                *scope.pointer_mut("/scopes/implementation").unwrap() = json!({
                    "scope_id": project.to_string(),
                    "scope_revision": 1
                });
                *wf.pointer_mut("/budget/max_step_activations").unwrap() = json!(20);
                *wf.pointer_mut("/bindings/future/capability_ceiling")
                    .unwrap() = json!(["fs.read"]);
                let slot_reuse = wf.pointer("/bindings/future").unwrap().clone();
                wf.pointer_mut("/bindings")
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .insert(String::from("future_reuse"), slot_reuse);
                let mut dev = wf.get("body").unwrap().clone();
                dev.as_object_mut()
                    .unwrap()
                    .insert(String::from("binding"), json!("developer"));
                let mut rev = dev.clone();
                rev.as_object_mut()
                    .unwrap()
                    .insert(String::from("id"), json!("review"));
                rev.as_object_mut()
                    .unwrap()
                    .insert(String::from("binding"), json!("future"));
                let mut verify = dev.clone();
                verify
                    .as_object_mut()
                    .unwrap()
                    .insert(String::from("id"), json!("verify"));
                verify
                    .as_object_mut()
                    .unwrap()
                    .insert(String::from("binding"), json!("future_reuse"));
                wf.as_object_mut().unwrap().insert(
                    String::from("body"),
                    json!({"kind": "sequence", "id": "main", "steps": [dev, rev, verify]}),
                );
            },
            |role| {
                role.as_object_mut()
                    .unwrap()
                    .insert(String::from("requested_capabilities"), json!(["fs.read"]));
            },
            |skill, _profile| {
                skill
                    .as_object_mut()
                    .unwrap()
                    .insert(String::from("requested_capabilities"), json!(["fs.read"]));
            },
        );
        let proj = create_run_cmd.project_id.unwrap();
        let auth = fixture.store.active_authority_generation().unwrap();

        // Déclarer 3 portées séparées dans settings_json du projet
        fixture
            .store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                tx.execute(
                    "UPDATE projects SET settings_json = ?1 WHERE project_id = ?2",
                    params![
                        json!({ "scopes": ["scope-alpha", "scope-beta", "scope-gamma"] })
                            .to_string(),
                        proj.to_string(),
                    ],
                )?;
                Ok(())
            })
            .unwrap();

        // Rôle v2 compatible publié pour liaison tardive (slot vierge future_reuse / future)
        let mut role_v2 = workflow_run::workflow_task::fixture_role(
            "role.fixture",
            "role-v2-disc",
            "N",
            proj,
            actor.as_str(),
        );
        role_v2
            .as_object_mut()
            .unwrap()
            .insert(String::from("version"), json!(2));
        role_v2
            .as_object_mut()
            .unwrap()
            .insert(String::from("requested_capabilities"), json!(["fs.read"]));
        workflow_run::publish_scoped_fixture_version(
            &fixture,
            actor.as_str(),
            "role",
            ("project", &proj.to_string()),
            "role.fixture",
            ("role-v2", 2),
            &role_v2,
        );

        let prepared = fixture
            .store
            .create_prepared_workflow_run(create_run_cmd, caller.clone())
            .unwrap();
        let mut start_cmd = fixture.envelope(
            30,
            RUN.as_uuid(),
            prepared.receipt().new_revision,
            "StartRun",
        );
        start_cmd.payload = Map::new();
        let _ = fixture
            .store
            .start_prepared_workflow_run(start_cmd, caller)
            .unwrap();

        // Hiérarchie N+2 -> N+1, Goal et 3 missions distinctes pour les 3 agents N concurrents
        fixture
            .store
            .register_principal(actor.as_str(), "user", actor.as_str())
            .unwrap();
        seed_hierarchy_agent(
            &fixture.store,
            &actor,
            100,
            proj,
            N2_AGENT,
            AgentLevel::NPlus2,
            (None, None),
        );
        seed_hierarchy_agent(
            &fixture.store,
            &actor,
            101,
            proj,
            N1_AGENT,
            AgentLevel::NPlus1,
            (Some(N2_AGENT), Some(N2_AGENT)),
        );
        fixture
            .store
            .commit_command(CommitCommandRequest {
                actor_id: actor.clone(),
                envelope: CommandEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(102),
                    command_id: CommandId::from_u128(102),
                    authority_generation: auth,
                    actor_ref: None,
                    project_id: Some(proj),
                    aggregate_id: goal_id.as_uuid(),
                    expected_revision: Revision::INITIAL,
                    command_type: String::from("CreateGoal"),
                    payload: Map::new(),
                },
                target_aggregate: AggregateKind::Goal,
                operation_id: None,
                receipt_state: ReceiptState::Completed,
                result_ref: None,
                retention_days_override: None,
                fence_assertion: None,
                mutation: CommandMutation::CreateGoal {
                    goal_id,
                    project_id: proj,
                    owner_principal_id: None,
                    owner_agent_id: Some(N2_AGENT),
                    completion_policy: CompletionPolicy::OwnerAgent,
                    definition_ref: String::from("def.orch009"),
                },
                events: Vec::new(),
                capacity_reservations: Vec::new(),
                budget_reservations: Vec::new(),
            })
            .unwrap();

        for (idx, mid) in [m_alpha, m_beta, m_gamma].into_iter().enumerate() {
            let cid = 110 + idx as u128;
            fixture
                .store
                .commit_command(CommitCommandRequest {
                    actor_id: actor.clone(),
                    envelope: CommandEnvelope {
                        protocol_version: ProtocolVersion,
                        request_id: RequestId::from_u128(cid),
                        command_id: CommandId::from_u128(cid),
                        authority_generation: auth,
                        actor_ref: None,
                        project_id: Some(proj),
                        aggregate_id: mid.as_uuid(),
                        expected_revision: Revision::INITIAL,
                        command_type: String::from("AssignMission"),
                        payload: Map::new(),
                    },
                    target_aggregate: AggregateKind::Mission,
                    operation_id: None,
                    receipt_state: ReceiptState::Accepted,
                    result_ref: None,
                    retention_days_override: None,
                    fence_assertion: None,
                    mutation: CommandMutation::CreateMission {
                        mission_id: mid,
                        goal_id: Some(goal_id),
                        project_id: proj,
                        owner_principal_id: None,
                        owner_agent_id: Some(N2_AGENT),
                        completion_policy: CompletionPolicy::OwnerAgent,
                        state: MissionState::Active,
                    },
                    events: Vec::new(),
                    capacity_reservations: Vec::new(),
                    budget_reservations: Vec::new(),
                })
                .unwrap();
        }
        retain_evidence_bundle(
            &fixture.store,
            proj,
            ev_scope,
            "system:orch-fixture",
            br#"{"discovery_evidence":"three_isolated_scopes"}"#,
        );

        // Reçu reuse explicite justifié pour role.fixture@2 (pour bind_role slot vierge future_reuse)
        seed_custom_discovery_receipt(
            &fixture.store,
            disc_reuse,
            proj,
            auth,
            "reuse",
            &json!({
                "schema_version": "unleash.discovery.v1",
                "receipt_id": disc_reuse,
                "decision": "reuse",
                "strategy": "reuse_existing",
                "candidate_ids": ["role-v1", "role-v2"],
                "target_resource_id": "role-v2",
                "justification": "Réutilisation role.fixture v2 après comparaison candidats",
                "freshness": "valid",
                "validation_basis": {"scope_ref": proj}
            }),
        );

        let role_v1_id = String::from("role-v1");
        fixture.store.shutdown().unwrap();
        (proj, role_v1_id, auth)
    })
    .await
    .unwrap();

    let bench = Bench::start_from_dirs(data, rdv, proj_a).await;
    let mut cli = bench.connect(ClientKind::Cli, "operator").await;
    let mut n1 = bench.connect(ClientKind::Cli, "agent-n1").await;
    let n2 = bench.connect(ClientKind::Cli, "agent-n2").await;
    let mut observer = bench.connect(ClientKind::Gui, "observer").await;

    // 1. N+1 recherche les rôles et skills existants via SearchRoles / SearchSkills
    let search_roles: RegistrySearchResponse = serde_json::from_value(
        n1.query(&bench.query(
            "SearchRoles",
            Some(proj_a),
            json!({"query": "role.fixture", "status": "published"}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert!(
        search_roles.items.len() >= 2,
        "N+1 doit observer v1 et v2 candidates : {:?}",
        search_roles.items
    );

    let search_skills: RegistrySearchResponse = serde_json::from_value(
        n1.query(&bench.query(
            "SearchSkills",
            Some(proj_a),
            json!({"query": "skill.fixture", "status": "published"}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert!(!search_skills.items.is_empty());

    // 2. Chaîne Discovery F009 complète (DeclareWorkIntent -> DiscoverResources -> RecordDiscoveryDecision 'create')
    let intent_id = Uuid::from_u128(0xF004_0940);
    let r_intent = cli
        .send_command(&bench.cmd(
            "DeclareWorkIntent",
            Some(proj_a),
            intent_id,
            0,
            json!({
                "category": "technical_resource",
                "objective": "Valider besoin de rôle et liaison tardive F004-009",
                "mission_id": null,
                "constraints": ["fs.read"],
                "deadline_at": null
            }),
        ))
        .await
        .unwrap();
    assert_eq!(r_intent.state, ReceiptState::Completed);

    let query_agg = Uuid::from_u128(0xF004_0941);
    let r_query = cli
        .send_command(&bench.cmd(
            "DiscoverResources",
            Some(proj_a),
            query_agg,
            0,
            json!({
                "intent_id": r_intent.aggregate_id,
                "intent_revision": r_intent.new_revision,
                "resource_kinds": ["technical_resource"],
                "query": "role.fixture",
                "scope": {
                    "project_id": proj_a,
                    "repo_ids": [],
                    "source_binding_ids": [],
                    "registry_scopes": ["project"]
                },
                "consumer_context_ref": null,
                "include_unmerged": false,
                "required_freshness": "current",
                "limit": 20
            }),
        ))
        .await
        .unwrap();
    let disc_page = cli
        .query(&bench.query(
            "GetCommandReceipt",
            Some(proj_a),
            json!({
                "command_id": r_query.command_id,
                "result_ref": format!("discovery-query:{query_agg}")
            }),
        ))
        .await
        .unwrap()
        .result;
    let cat_rev = disc_page
        .get("catalog_revision")
        .and_then(Value::as_u64)
        .unwrap();
    let justification = "Création/composition après recherche catalogue F009 pour liaison tardive";
    let r_dec = cli
        .send_command(&bench.cmd(
            "RecordDiscoveryDecision",
            Some(proj_a),
            Uuid::from_u128(0xF004_0942),
            0,
            json!({
                "intent_id": r_intent.aggregate_id,
                "intent_revision": r_intent.new_revision,
                "query_ids": [query_agg],
                "purpose": "pre_creation",
                "decision": "create",
                "strategy": "new",
                "candidate_ids": [],
                "justification": justification,
                "target_resource_id": null,
                "target_version_ref": null,
                "supersedes_receipt_id": null,
                "creation_use_id": null,
                "expected_catalog_revision": cat_rev
            }),
        ))
        .await
        .unwrap();
    let create_disc_id: DiscoveryReceiptId = r_dec.result_ref.clone().unwrap().parse().unwrap();

    // Vérifier conservation reçus, stratégie et justification dans discovery_receipts + CAS
    {
        let conn = bench.open_ro();
        let (dec_str, hash_str): (String, String) = conn
            .query_row(
                "SELECT decision, content_hash FROM discovery_receipts WHERE discovery_receipt_id = ?1",
                [create_disc_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(dec_str, "create");
        assert!(hash_str.starts_with("sha256:"));
        let reused_dec: String = conn
            .query_row(
                "SELECT decision FROM discovery_receipts WHERE discovery_receipt_id = ?1",
                [disc_reuse.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(reused_dec, "reuse");
        let _ = auth_gen;
    }

    // N+1 compose/publie un rôle studio dérivé référencé par le reçu create réel
    let n1_role_draft = Uuid::from_u128(0xF004_0943);
    let r_cd = n1
        .send_command(&bench.cmd(
            "CreateRoleDraft",
            Some(proj_a),
            n1_role_draft,
            0,
            json!({
                "role_id": "role.composed_n1",
                "scope_kind": "project",
                "content": "Rôle composé par N+1 après discovery",
                "discovery_receipt_id": create_disc_id
            }),
        ))
        .await
        .unwrap();
    let r_vr = n1
        .send_command(&bench.cmd(
            "ValidateRole",
            Some(proj_a),
            n1_role_draft,
            r_cd.new_revision.as_u64(),
            json!({"draft_id": n1_role_draft.to_string()}),
        ))
        .await
        .unwrap();
    let eval_rep = r_vr
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evaluation-report:")
        .unwrap()
        .to_owned();
    let r_pub = n1
        .send_command(&bench.cmd(
            "PublishRoleVersion",
            Some(proj_a),
            n1_role_draft,
            r_cd.new_revision.as_u64(),
            json!({
                "draft_id": n1_role_draft.to_string(),
                "evaluation_report_id": eval_rep,
                "discovery_receipt_id": create_disc_id,
                "reason": "Composition N+1 autorisée dans grants"
            }),
        ))
        .await
        .unwrap();
    let composed_proj: RegistryVersionProjection = serde_json::from_value(
        n1.query(&bench.query(
            "GetRoleVersion",
            Some(proj_a),
            json!({"registry_version_id": r_pub.aggregate_id}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(
        composed_proj.author_principal_id,
        format!("agent:{N1_AGENT}")
    );
    assert_eq!(composed_proj.discovery_receipt_id, create_disc_id);

    // 3. Liaison tardive sur slots vierges `future` (reçu create) et `future_reuse` (reçu reuse)
    //    et refus sur slot déjà engagé `developer` (`BindingAlreadyEngaged`) sans l'altérer.
    let err_engaged = expect_ipc_error(
        n1.send_command(&bench.cmd(
            "BindRole",
            Some(proj_a),
            RUN.as_uuid(),
            2,
            json!({
                "run_id": RUN.to_string(),
                "slot_id": "developer",
                "role_ref": {
                    "id": "role.fixture",
                    "version": 2,
                    "scope": {"kind": "project", "owner_id": proj_a}
                },
                "discovery_receipt_id": create_disc_id
            }),
        ))
        .await,
        ErrorCode::ContractViolation,
    );
    assert_eq!(
        err_engaged.reason_code,
        Some(ReasonCode::BindingAlreadyEngaged)
    );

    let run_before = observer
        .query(&bench.query("GetRun", Some(proj_a), json!({"run_id": RUN})))
        .await
        .unwrap()
        .result;
    let dev_before = run_before
        .pointer("/plan/bindings/developer")
        .unwrap()
        .clone();

    let bind_create = n1
        .send_command(&bench.cmd(
            "BindRole",
            Some(proj_a),
            RUN.as_uuid(),
            2,
            json!({
                "run_id": RUN.to_string(),
                "slot_id": "future",
                "role_ref": {
                    "id": "role.fixture",
                    "version": 2,
                    "scope": {"kind": "project", "owner_id": proj_a}
                },
                "discovery_receipt_id": create_disc_id
            }),
        ))
        .await
        .unwrap();
    assert_eq!(bind_create.state, ReceiptState::Completed);

    let bind_reuse = n1
        .send_command(&bench.cmd(
            "BindRole",
            Some(proj_a),
            RUN.as_uuid(),
            bind_create.new_revision.as_u64(),
            json!({
                "run_id": RUN.to_string(),
                "slot_id": "future_reuse",
                "role_ref": {
                    "id": "role.fixture",
                    "version": 2,
                    "scope": {"kind": "project", "owner_id": proj_a}
                },
                "discovery_receipt_id": disc_reuse
            }),
        ))
        .await
        .unwrap();
    assert_eq!(bind_reuse.state, ReceiptState::Completed);

    let run_after = observer
        .query(&bench.query("GetRun", Some(proj_a), json!({"run_id": RUN})))
        .await
        .unwrap()
        .result;
    assert_eq!(
        run_after.pointer("/plan/bindings/developer"),
        Some(&dev_before),
        "le slot fixe engagé developer ne doit jamais être modifié par les liaisons tardives"
    );

    let bound_future: RoleBindingProjection = serde_json::from_value(
        observer
            .query(&bench.query(
                "GetBinding",
                Some(proj_a),
                json!({"run_id": RUN, "slot_id": "future"}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(bound_future.state, "bound");

    // Re-lier le slot désormais engagé `future` est refusé (`BindingAlreadyEngaged`) sans altérer son hash.
    let err_rebind_future = expect_ipc_error(
        n1.send_command(&bench.cmd(
            "BindRole",
            Some(proj_a),
            RUN.as_uuid(),
            bind_reuse.new_revision.as_u64(),
            json!({
                "run_id": RUN.to_string(),
                "slot_id": "future",
                "role_ref": {
                    "id": "role.fixture",
                    "version": 1,
                    "scope": {"kind": "project", "owner_id": proj_a}
                },
                "discovery_receipt_id": create_disc_id
            }),
        ))
        .await,
        ErrorCode::ContractViolation,
    );
    assert_eq!(
        err_rebind_future.reason_code,
        Some(ReasonCode::BindingAlreadyEngaged)
    );
    let bound_future_after: RoleBindingProjection = serde_json::from_value(
        observer
            .query(&bench.query(
                "GetBinding",
                Some(proj_a),
                json!({"run_id": RUN, "slot_id": "future"}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(
        bound_future_after.bound_versions_hash,
        bound_future.bound_versions_hash
    );

    // 4. Création CONCURRENTE (tokio::join!) de 3 agents N partageant le MÊME rôle `role.fixture@1`,
    //    sous N1_AGENT, dans 3 missions & scopes séparés (`scope-alpha`, `scope-beta`, `scope-gamma`).
    let role_uuid = deterministic_version_uuid(&role_v1_str);
    let ag_alpha = AgentId::from_u128(0xF004_09A1);
    let ag_beta = AgentId::from_u128(0xF004_09B2);
    let ag_gamma = AgentId::from_u128(0xF004_09C3);

    let mut c_a = bench.connect(ClientKind::Cli, "agent-n2").await;
    let mut c_b = bench.connect(ClientKind::Cli, "agent-n2").await;
    let mut c_c = bench.connect(ClientKind::Cli, "agent-n2").await;

    let cmd_a = bench.cmd(
        "CreateAgent",
        Some(proj_a),
        ag_alpha.as_uuid(),
        0,
        json!({
            "level": "N",
            "organization_parent_id": N1_AGENT,
            "mission_id": m_alpha,
            "owner_agent_id": N2_AGENT,
            "scope_ref": "scope-alpha",
            "role_binding_ref": role_uuid,
            "objective": "Exécuter mission alpha sur scope-alpha",
            "evidence_bundle_id": ev_scope.to_string(),
            "mission_revision": 1
        }),
    );
    let cmd_b = bench.cmd(
        "CreateAgent",
        Some(proj_a),
        ag_beta.as_uuid(),
        0,
        json!({
            "level": "N",
            "organization_parent_id": N1_AGENT,
            "mission_id": m_beta,
            "owner_agent_id": N2_AGENT,
            "scope_ref": "scope-beta",
            "role_binding_ref": role_uuid,
            "objective": "Exécuter mission beta sur scope-beta",
            "evidence_bundle_id": ev_scope.to_string(),
            "mission_revision": 1
        }),
    );
    let cmd_c = bench.cmd(
        "CreateAgent",
        Some(proj_a),
        ag_gamma.as_uuid(),
        0,
        json!({
            "level": "N",
            "organization_parent_id": N1_AGENT,
            "mission_id": m_gamma,
            "owner_agent_id": N2_AGENT,
            "scope_ref": "scope-gamma",
            "role_binding_ref": role_uuid,
            "objective": "Exécuter mission gamma sur scope-gamma",
            "evidence_bundle_id": ev_scope.to_string(),
            "mission_revision": 1
        }),
    );

    let (res_a, res_b, res_c) = tokio::join!(
        c_a.send_command(&cmd_a),
        c_b.send_command(&cmd_b),
        c_c.send_command(&cmd_c),
    );
    assert_eq!(res_a.unwrap().state, ReceiptState::Completed);
    assert_eq!(res_b.unwrap().state, ReceiptState::Completed);
    assert_eq!(res_c.unwrap().state, ReceiptState::Completed);

    // Chaque agent reçoit son propre message/contexte privé en parallèle (zero context bleed)
    let conv_alpha = Uuid::from_u128(0xF004_09E1);
    let conv_beta = Uuid::from_u128(0xF004_09E2);
    let conv_gamma = Uuid::from_u128(0xF004_09E3);
    let marker_alpha = "CTX_ISOLATION_SECRET_ALPHA_09";
    let marker_beta = "CTX_ISOLATION_SECRET_BETA_09";
    let marker_gamma = "CTX_ISOLATION_SECRET_GAMMA_09";

    let msg_a = bench.cmd(
        "SendHumanMessage",
        Some(proj_a),
        conv_alpha,
        0,
        json!({
            "conversation_id": conv_alpha.to_string(),
            "mission_id": m_alpha,
            "recipient_agent_id": ag_alpha,
            "audience": "direct",
            "body": format!("Instruction privée scope-alpha [{marker_alpha}]")
        }),
    );
    let msg_b = bench.cmd(
        "SendHumanMessage",
        Some(proj_a),
        conv_beta,
        0,
        json!({
            "conversation_id": conv_beta.to_string(),
            "mission_id": m_beta,
            "recipient_agent_id": ag_beta,
            "audience": "direct",
            "body": format!("Instruction privée scope-beta [{marker_beta}]")
        }),
    );
    let msg_c = bench.cmd(
        "SendHumanMessage",
        Some(proj_a),
        conv_gamma,
        0,
        json!({
            "conversation_id": conv_gamma.to_string(),
            "mission_id": m_gamma,
            "recipient_agent_id": ag_gamma,
            "audience": "direct",
            "body": format!("Instruction privée scope-gamma [{marker_gamma}]")
        }),
    );
    let (m_res_a, m_res_b, m_res_c) = tokio::join!(
        c_a.send_command(&msg_a),
        c_b.send_command(&msg_b),
        c_c.send_command(&msg_c),
    );
    assert!(matches!(
        m_res_a.unwrap().state,
        ReceiptState::Accepted | ReceiptState::Completed
    ));
    assert!(matches!(
        m_res_b.unwrap().state,
        ReceiptState::Accepted | ReceiptState::Completed
    ));
    assert!(matches!(
        m_res_c.unwrap().state,
        ReceiptState::Accepted | ReceiptState::Completed
    ));

    // Vérifier identités, sessions, manifests et absence totale de fuite de contexte entre les 3 agents
    let mut session_ids = HashSet::new();
    let mut manifest_ids = HashSet::new();
    for (aid, conv_id, own_marker, forbidden_markers) in [
        (
            ag_alpha,
            conv_alpha,
            marker_alpha,
            [marker_beta, marker_gamma],
        ),
        (
            ag_beta,
            conv_beta,
            marker_beta,
            [marker_alpha, marker_gamma],
        ),
        (
            ag_gamma,
            conv_gamma,
            marker_gamma,
            [marker_alpha, marker_beta],
        ),
    ] {
        let ag_view = observer
            .query(&bench.query("GetAgent", Some(proj_a), json!({"agent_id": aid})))
            .await
            .unwrap()
            .result;
        assert_eq!(ag_view.get("level"), Some(&json!("N")));
        assert_eq!(
            ag_view.get("organization_parent_id"),
            Some(&json!(N1_AGENT))
        );
        let sid = ag_view
            .get("session_id")
            .and_then(Value::as_str)
            .expect("session_id présent")
            .to_owned();
        assert!(session_ids.insert(sid.clone()), "session_id partagé !");

        let conv_detail: ConversationDetailResponse = serde_json::from_value(
            observer
                .query(&bench.query(
                    "GetConversation",
                    Some(proj_a),
                    json!({"conversation_id": conv_id.to_string()}),
                ))
                .await
                .unwrap()
                .result,
        )
        .unwrap();
        let bodies: Vec<&str> = conv_detail
            .messages
            .iter()
            .map(|m| m.body.as_str())
            .collect();
        assert!(
            bodies.iter().any(|b| b.contains(own_marker)),
            "marqueur propre {own_marker} absent pour {aid} : {bodies:?}"
        );
        for forbidden in forbidden_markers {
            assert!(
                bodies.iter().all(|b| !b.contains(forbidden)),
                "fuite de contexte {forbidden} détectée chez {aid} : {bodies:?}"
            );
        }

        let sess_uuid: Uuid = sid.parse().unwrap();
        let sess_rev: u64 = bench
            .open_ro()
            .query_row(
                "SELECT revision FROM sessions WHERE session_id = ?1",
                [&sid],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
            .try_into()
            .unwrap();
        let compact_rec = observer
            .send_command(&bench.cmd(
                "RequestContextCompaction",
                Some(proj_a),
                sess_uuid,
                sess_rev,
                json!({
                    "session_id": sess_uuid,
                    "strategy": "isolate_scope",
                    "reason": format!("Manifeste isolé pour {aid} ({own_marker})")
                }),
            ))
            .await
            .unwrap();
        assert_eq!(compact_rec.state, ReceiptState::Completed);

        let (head_manifest, manifest_hash): (String, String) = bench
            .open_ro()
            .query_row(
                "SELECT s.head_manifest_id, m.content_hash
                   FROM sessions s
                   JOIN context_manifests m ON m.manifest_id = s.head_manifest_id
                  WHERE s.session_id = ?1",
                [&sid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(
            manifest_ids.insert((head_manifest, manifest_hash)),
            "head_manifest_id/content_hash partagé !"
        );
    }

    assert_eq!(session_ids.len(), 3);
    assert_eq!(manifest_ids.len(), 3);

    // Vérifier en base que les 3 mission_assignments ont le même rôle mais des scopes et agents distincts
    {
        let conn = bench.open_ro();
        let mut stmt = conn
            .prepare(
                "SELECT mission_id, agent_id, scope_id, role_version_id
                   FROM mission_assignments
                  WHERE agent_id IN (?1, ?2, ?3)
                  ORDER BY scope_id ASC",
            )
            .unwrap();
        let rows = stmt
            .query_map(
                params![
                    ag_alpha.to_string(),
                    ag_beta.to_string(),
                    ag_gamma.to_string()
                ],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let scopes: Vec<&str> = rows.iter().map(|r| r.2.as_str()).collect();
        assert_eq!(scopes, vec!["scope-alpha", "scope-beta", "scope-gamma"]);
        assert!(rows.iter().all(|r| r.3 == role_v1_str));
    }

    let list_agents: ListAgentsResponse = serde_json::from_value(
        observer
            .query(&bench.query("ListAgents", Some(proj_a), json!({"page_size": 50})))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    for expected_id in [ag_alpha, ag_beta, ag_gamma] {
        assert!(list_agents.items.iter().any(|a| a.agent_id == expected_id));
    }

    drop((cli, n1, n2, observer, c_a, c_b, c_c));
    bench.shutdown().await;
}

// ============================================================================
// T-F004-010 / REQ-ORCH-010
// ============================================================================

async fn git_cmd(repo: &Path, template: &Path, args: &[&str]) -> (bool, String, String) {
    let mut command = Command::new("git");
    command
        .current_dir(repo)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH requis"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TEMPLATE_DIR", template)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .kill_on_drop(true)
        .args([
            "--no-replace-objects",
            "-c",
            "protocol.allow=never",
            "-c",
            "user.name=Unleash Fixture",
            "-c",
            "user.email=fixture@unleash.invalid",
        ])
        .args(args);
    let output = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .unwrap()
        .unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    )
}

async fn git_ok(repo: &Path, template: &Path, args: &[&str]) -> String {
    let (ok, stdout, stderr) = git_cmd(repo, template, args).await;
    assert!(ok, "git {args:?} failed: stdout={stdout} stderr={stderr}");
    stdout
}

async fn git_oid(repo: &Path, template: &Path, rev: &str) -> GitObjectId {
    let hex = git_ok(repo, template, &["rev-parse", "--verify", rev]).await;
    GitObjectId::parse(GitObjectFormat::Sha1, &hex).unwrap()
}

#[tokio::test]
async fn t_f004_010_git_conflict_triggers_n2_arbitration_mission_and_attributed_observations() {
    let (data, rdv) = Bench::prepare_dirs("f004-010");
    let repo_dir = local_test_dir("f004-010-repo").unwrap();
    let tmpl_dir = local_test_dir("f004-010-tmpl").unwrap();
    let resolve_wt_dir = local_test_dir("f004-010-reswt").unwrap();
    let data_path = data.path().to_path_buf();

    // 1. Préparer un vrai conflit Git entre `refs/heads/integration` et `refs/heads/contribution`
    git_ok(
        repo_dir.path(),
        tmpl_dir.path(),
        &["init", "--object-format=sha1", "--initial-branch=workspace"],
    )
    .await;
    tokio::fs::write(repo_dir.path().join("shared.txt"), b"header\nvalue=base\n")
        .await
        .unwrap();
    git_ok(
        repo_dir.path(),
        tmpl_dir.path(),
        &["add", "--", "shared.txt"],
    )
    .await;
    git_ok(repo_dir.path(), tmpl_dir.path(), &["commit", "-m", "base"]).await;
    let base_oid = git_oid(repo_dir.path(), tmpl_dir.path(), "HEAD").await;

    git_ok(
        repo_dir.path(),
        tmpl_dir.path(),
        &["branch", "integration", &base_oid.hex],
    )
    .await;
    git_ok(repo_dir.path(), tmpl_dir.path(), &["switch", "integration"]).await;
    tokio::fs::write(
        repo_dir.path().join("shared.txt"),
        b"header\nvalue=integration_side\n",
    )
    .await
    .unwrap();
    git_ok(
        repo_dir.path(),
        tmpl_dir.path(),
        &["add", "--", "shared.txt"],
    )
    .await;
    git_ok(
        repo_dir.path(),
        tmpl_dir.path(),
        &["commit", "-m", "advance integration"],
    )
    .await;
    let target_head = git_oid(repo_dir.path(), tmpl_dir.path(), "HEAD").await;

    git_ok(
        repo_dir.path(),
        tmpl_dir.path(),
        &["switch", "-c", "contribution", &base_oid.hex],
    )
    .await;
    tokio::fs::write(
        repo_dir.path().join("shared.txt"),
        b"header\nvalue=contribution_side\n",
    )
    .await
    .unwrap();
    git_ok(
        repo_dir.path(),
        tmpl_dir.path(),
        &["add", "--", "shared.txt"],
    )
    .await;
    git_ok(
        repo_dir.path(),
        tmpl_dir.path(),
        &["commit", "-m", "diverging contribution"],
    )
    .await;
    let source_oid = git_oid(repo_dir.path(), tmpl_dir.path(), "HEAD").await;

    // Replacer HEAD sur workspace pour laisser `refs/heads/integration` libre de checkout
    git_ok(repo_dir.path(), tmpl_dir.path(), &["switch", "workspace"]).await;

    let repo_canon = repo_dir.path().canonicalize().unwrap();
    let repo_root_str = repo_canon.to_str().unwrap().to_owned();

    // Vérifier qu'une fusion réelle dans un worktree temporaire produit bien un conflit textuel
    let conflict_wt_path = resolve_wt_dir.path().join("probe-conflict");
    git_ok(
        repo_dir.path(),
        tmpl_dir.path(),
        &[
            "worktree",
            "add",
            "--detach",
            conflict_wt_path.to_str().unwrap(),
            &target_head.hex,
        ],
    )
    .await;
    let (merge_ok, merge_out, merge_err) = git_cmd(
        &conflict_wt_path,
        tmpl_dir.path(),
        &["merge", "--no-commit", "--no-ff", &source_oid.hex],
    )
    .await;
    assert!(
        !merge_ok,
        "le conflit Git attendu n'a pas échoué : {merge_out} {merge_err}"
    );
    let conflicted_bytes = tokio::fs::read_to_string(conflict_wt_path.join("shared.txt"))
        .await
        .unwrap();
    assert!(
        conflicted_bytes.contains("<<<<<<<") && conflicted_bytes.contains(">>>>>>>"),
        "marqueurs de conflit absents de shared.txt : {conflicted_bytes}"
    );

    // 2. Amorcer le store avec workflow.merge-only, GOAL_1 (owned by N2_AGENT), N2_AGENT,
    //    intégration-role, mission d'arbitrage et enregistrements pour observations & claims.
    let goal_id = GoalId::from_u128(0xF004_1010);
    let m_source = MissionId::from_u128(0xF004_1020);
    let m_arbitration = MissionId::from_u128(0xF004_1021);
    let obs_action_id = ActionId::from_u128(0xF004_1030);
    let worker_action_id = ActionId::from_u128(0xF004_1031);
    let ev_conflict = EvidenceId::from_u128(0xF004_1040);

    let integration_wf = include_str!("../../../.claude/examples/merge-only-workflow.json");
    let integration_skill_raw = include_str!("../../../.claude/examples/integration-skill.json");
    let contract_profile_raw = include_str!("../../../.claude/examples/contract-profile.json");

    let target_head_seed = target_head.clone();
    let source_oid_seed = source_oid.clone();
    let (proj_a, role_integrator_id, wf_digest, bundle_hash_str, cas_zero_hash) =
        tokio::task::spawn_blocking(move || {
        let mut cfg = StoreConfig::new(&data_path);
        cfg.owner_uid = effective_uid();
        let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();

        let mut wf_def: Map<String, Value> = serde_json::from_str(integration_wf).unwrap();
        wf_def.insert(
            String::from("bindings"),
            json!({"integrator": {"mode": "fixed", "role": {"id": "role.integrator", "version": 1}}}),
        );
        wf_def.insert(
            String::from("body"),
            json!({
                "id": "merge",
                "kind": "task",
                "binding": "integrator",
                "task_type": "integrate",
                "scope_key": "integration",
                "inputs": {
                    "source_missions": [m_source],
                    "target_ref": "refs/heads/integration",
                    "strategy": "ff_only",
                },
                "timeout_seconds": 60,
                "max_attempts": 1,
            }),
        );
        wf_def.insert(
            String::from("completion"),
            json!({
                "success_when": {
                    "op": "eq",
                    "path": "/results/merge/outputs/integrated",
                    "value": true
                }
            }),
        );
        let wf_val = Value::Object(wf_def);
        let wf_digest = canonical_sha256(&wf_val).unwrap();

        let mut skill: Value = serde_json::from_str(integration_skill_raw).unwrap();
        let mut profile: Map<String, Value> = serde_json::from_str(contract_profile_raw).unwrap();
        skill
            .pointer_mut("/input_schema/properties")
            .and_then(Value::as_object_mut)
            .unwrap()
            .insert(
                String::from("strategy"),
                json!({"type": "string", "enum": ["ff_only", "merge_commit_or_ff", "rebase_then_ff"]}),
            );
        let output_shape_rule = json!({
            "id": "output-shape",
            "validator": "json_schema",
            "phase": "completion",
            "severity": "required",
            "on_unknown": "block",
            "parameters": {"target": "output"}
        });
        *skill.pointer_mut("/contract").unwrap() = json!({
            "contract_id": "contract.fixture",
            "version": 1,
            "rules": [output_shape_rule]
        });
        *skill.pointer_mut("/acl/read_scopes").unwrap() = json!(["project"]);
        let input_schema = skill.get("input_schema").unwrap().clone();
        let output_schema = skill.get("output_schema").unwrap().clone();
        profile.insert(
            String::from("input_schema_sha256"),
            json!(canonical_sha256(&input_schema).unwrap().hex()),
        );
        profile.insert(
            String::from("output_schema_sha256"),
            json!(canonical_sha256(&output_schema).unwrap().hex()),
        );
        profile.insert(
            String::from("required_rules"),
            json!([{"id": "output-shape", "sha256": canonical_sha256(&output_shape_rule).unwrap().hex()}]),
        );
        profile.insert(String::from("allowed_extension_validators"), json!([]));
        profile.insert(String::from("profile_id"), json!("contract.fixture"));

        let (fixture, create_cmd, _caller) = workflow_run::prepare_with_role_and_entry_documents(
            cfg,
            actor.clone(),
            AgentLevel::N,
            move |wf, _, _| *wf = wf_val,
            |role| {
                role.as_object_mut()
                    .unwrap()
                    .insert(String::from("role_id"), json!("role.integrator"));
            },
            move |sk, pr| {
                if let Some(sc) = sk.get("scope") {
                    skill.as_object_mut().unwrap().insert(String::from("scope"), sc.clone());
                }
                *sk = skill;
                *pr = Value::Object(profile);
            },
        );
        let proj = create_cmd.project_id.unwrap();
        let role_ver_str = String::from("binding-integrator-1");
        let role_doc = workflow_run::workflow_task::fixture_role(
            "role.integrator",
            "disc-integrator",
            "N",
            proj,
            actor.as_str(),
        );
        workflow_run::publish_scoped_fixture_version(
            &fixture,
            actor.as_str(),
            "role",
            ("project", &proj.to_string()),
            "role.integrator",
            (&role_ver_str, 1),
            &role_doc,
        );

        let auth = fixture.store.active_authority_generation().unwrap();
        fixture
            .store
            .register_principal(actor.as_str(), "user", actor.as_str())
            .unwrap();
        fixture
            .store
            .register_principal(HARNESS_SERVICE_PRINCIPAL, "service", HARNESS_SERVICE_PRINCIPAL)
            .unwrap();
        seed_hierarchy_agent(
            &fixture.store,
            &actor,
            200,
            proj,
            N2_AGENT,
            AgentLevel::NPlus2,
            (None, None),
        );
        fixture
            .store
            .commit_command(CommitCommandRequest {
                actor_id: actor.clone(),
                envelope: CommandEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(201),
                    command_id: CommandId::from_u128(201),
                    authority_generation: auth,
                    actor_ref: None,
                    project_id: Some(proj),
                    aggregate_id: goal_id.as_uuid(),
                    expected_revision: Revision::INITIAL,
                    command_type: String::from("CreateGoal"),
                    payload: Map::new(),
                },
                target_aggregate: AggregateKind::Goal,
                operation_id: None,
                receipt_state: ReceiptState::Completed,
                result_ref: None,
                retention_days_override: None,
                fence_assertion: None,
                mutation: CommandMutation::CreateGoal {
                    goal_id,
                    project_id: proj,
                    owner_principal_id: None,
                    owner_agent_id: Some(N2_AGENT),
                    completion_policy: CompletionPolicy::OwnerAgent,
                    definition_ref: String::from("def.orch010"),
                },
                events: Vec::new(),
                capacity_reservations: Vec::new(),
                budget_reservations: Vec::new(),
            })
            .unwrap();

        let conflict_json = serde_json::to_vec(&json!({
            "kind": "git_merge_conflict",
            "file": "shared.txt",
            "target_ref": "refs/heads/integration",
            "target_oid": target_head_seed,
            "source_oid": source_oid_seed,
            "markers_detected": true,
        }))
        .unwrap();
        retain_evidence_bundle(
            &fixture.store,
            proj,
            ev_conflict,
            HARNESS_SERVICE_PRINCIPAL,
            &conflict_json,
        );

        let bundle_hash_str = retain_evidence_bundle(
            &fixture.store,
            proj,
            EvidenceId::from_u128(0xF004_1041),
            "system:bundle",
            b"{}",
        );

        fixture.store.shutdown().unwrap();
        (
            proj,
            role_ver_str,
            wf_digest,
            bundle_hash_str,
            bundle_hash_str,
        )
    })
    .await
    .unwrap();

    // Assurer existence de workflow_versions exacte + CreateRun/StartRun sur `RUN`
    let bench = Bench::start_from_dirs(data, rdv, proj_a).await;
    let mut cli = bench.connect(ClientKind::Cli, "operator").await;
    let mut n2 = bench.connect(ClientKind::Cli, "agent-n2").await;
    let mut harness = bench
        .connect_caps(
            ClientKind::Worker,
            "harness-service",
            vec![String::from("harness:service")],
        )
        .await;
    let mut integrator_worker = bench
        .connect_caps(
            ClientKind::Worker,
            "integrator-worker",
            vec![format!("worker:agent:{INTEGRATOR_N}")],
        )
        .await;

    // 3. Attacher dépôt Git + configurer politique + démarrer le run initial sur `m_source`
    let r_proj = cli
        .send_command(&bench.cmd(
            "ReviseProject",
            Some(proj_a),
            proj_a.as_uuid(),
            1,
            json!({
                "name": "F004-010 Integration Conflict Project",
                "description": "Arbitrage de conflit Git par N+2",
                "weight": 1,
                "primary_root_path": null,
                "sources": [],
                "repositories": [{
                    "repo_id": "repo-arb",
                    "root_path": repo_root_str,
                    "default_branch": "integration",
                }],
                "settings_json": {},
            }),
        ))
        .await
        .unwrap();
    assert_eq!(r_proj.new_revision, Revision::new(2));

    let r_pol = cli
        .send_command(&bench.cmd(
            "SetPolicy",
            Some(proj_a),
            proj_a.as_uuid(),
            0,
            json!({
                "scope_kind": "project",
                "scope_id": proj_a,
                "isolation_mode": "standard",
                "policy_version": "f004-010-pol-v1",
                "reason": "Politique arbitrage intégration F004-010"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(r_pol.new_revision, Revision::new(1));

    let r_assign_src = cli
        .send_command(&bench.cmd(
            "AssignMission",
            Some(proj_a),
            m_source.as_uuid(),
            0,
            json!({
                "completion_policy": "mechanical",
                "scopes": {"integration": {"kind": "project", "revision": r_proj.new_revision}}
            }),
        ))
        .await
        .unwrap();
    let scope_src: Sha256Digest = r_assign_src
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("mission-scope:")
        .unwrap()
        .parse()
        .unwrap();

    // Créer Run initial via source workflow_version (`workflow.fixture.m2-task:v1` ou `workflow.merge-only`)
    let r_crun = cli
        .send_command(&bench.cmd(
            "CreateRun",
            Some(proj_a),
            RUN.as_uuid(),
            0,
            json!({
                "mission_id": m_source,
                "source": {
                    "kind": "workflow_version",
                    "id": "workflow.merge-only",
                    "version": 1,
                    "digest": wf_digest
                },
                "purpose": "operational",
                "predecessor_run_id": null,
                "selection_reason": "Préparation intégration initiale avant détection de conflit",
                "scope_ref": scope_src
            }),
        ))
        .await
        .unwrap();
    let r_srun = cli
        .send_command(&bench.cmd(
            "StartRun",
            Some(proj_a),
            RUN.as_uuid(),
            r_crun.new_revision.as_u64(),
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(r_srun.state, ReceiptState::Completed);

    // 4. Tentative PrepareIntegration (ff_only) sur commits divergents -> REFUS propre (`PolicyRefused`)
    //    sans modification de refs/heads/integration ni création de candidat d'intégration !
    let attempt_conflict = Uuid::from_u128(0xF004_1050);
    let err_conflict = expect_ipc_error(
        cli.send_command(&bench.cmd(
            "PrepareIntegration",
            Some(proj_a),
            attempt_conflict,
            0,
            json!({
                "repo_id": "repo-arb",
                "mission_id": m_source,
                "source_oid": source_oid,
                "target_ref": "refs/heads/integration",
                "expected_target_oid": target_head,
                "strategy": "ff_only",
                "workflow_run_id": RUN,
                "policy_version": "f004-010-pol-v1",
                "required_validation_ids": []
            }),
        ))
        .await,
        ErrorCode::CapabilityDenied,
    );
    assert_eq!(err_conflict.reason_code, Some(ReasonCode::PolicyRefused));
    assert_eq!(
        git_oid(repo_dir.path(), tmpl_dir.path(), "refs/heads/integration").await,
        target_head,
        "le conflit ne doit pas altérer refs/heads/integration"
    );

    // 5. N+2 arbitre le conflit : crée la mission spécialisée d'arbitrage `m_arbitration` et
    //    délègue l'agent N spécialisé `INTEGRATOR_N` rattaché à `ev_conflict` !
    let r_arb_mission = cli
        .send_command(&bench.cmd(
            "AssignMission",
            Some(proj_a),
            m_arbitration.as_uuid(),
            0,
            json!({
                "goal_id": goal_id,
                "completion_policy": "owner_agent",
                "state": "active",
                "scopes": {"integration": {"kind": "project", "revision": r_proj.new_revision}}
            }),
        ))
        .await
        .unwrap();
    assert!(matches!(
        r_arb_mission.state,
        ReceiptState::Accepted | ReceiptState::Completed
    ));
    let scope_arb = r_arb_mission
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("mission-scope:")
        .unwrap()
        .to_owned();

    let role_integrator_uuid = deterministic_version_uuid(&role_integrator_id);
    let r_arb_agent = n2
        .send_command(&bench.cmd(
            "CreateAgent",
            Some(proj_a),
            INTEGRATOR_N.as_uuid(),
            0,
            json!({
                "level": "N",
                "organization_parent_id": N2_AGENT,
                "mission_id": m_arbitration,
                "owner_agent_id": N2_AGENT,
                "scope_ref": scope_arb,
                "role_binding_ref": role_integrator_uuid,
                "objective": "Arbitrage N+2 : résoudre conflit shared.txt en faveur de contribution_side puis valider intégration",
                "evidence_bundle_id": ev_conflict.to_string(),
                "mission_revision": 1
            }),
        ))
        .await
        .unwrap();
    assert_eq!(r_arb_agent.state, ReceiptState::Completed);

    // Vérifier chaîne de décision d'arbitrage attribuée à N+2
    let decisions: ListDecisionsResponse = serde_json::from_value(
        cli.query(&bench.query(
            "ListDecisions",
            Some(proj_a),
            json!({"subject_kind": "mission", "subject_id": m_arbitration.to_string()}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert!(
        decisions.items.iter().any(|d| {
            d.verdict == "delegate_agent"
                && d.evidence_bundle_id.as_deref() == Some(ev_conflict.to_string().as_str())
        }),
        "décision d'arbitrage N+2 absente : {:?}",
        decisions.items
    );

    // 6. L'agent N spécialisé résout réellement le conflit Git dans le worktree temporaire
    //    et produit le commit de fusion résolu à deux parents `resolved_oid`.
    tokio::fs::write(
        conflict_wt_path.join("shared.txt"),
        b"header\nvalue=arbitrated_resolution\n",
    )
    .await
    .unwrap();
    git_ok(
        &conflict_wt_path,
        tmpl_dir.path(),
        &["add", "--", "shared.txt"],
    )
    .await;
    git_ok(
        &conflict_wt_path,
        tmpl_dir.path(),
        &["commit", "-m", "Arbitrated conflict resolution"],
    )
    .await;
    let resolved_oid = git_oid(&conflict_wt_path, tmpl_dir.path(), "HEAD").await;
    let parents_line = git_ok(
        repo_dir.path(),
        tmpl_dir.path(),
        &["rev-list", "--parents", "--max-count=1", &resolved_oid.hex],
    )
    .await;
    let parents: Vec<&str> = parents_line.split_whitespace().collect();
    assert_eq!(
        parents,
        vec![
            resolved_oid.hex.as_str(),
            target_head.hex.as_str(),
            source_oid.hex.as_str()
        ],
        "le commit résolu doit être un commit de fusion à deux parents"
    );
    git_ok(
        repo_dir.path(),
        tmpl_dir.path(),
        &["worktree", "remove", conflict_wt_path.to_str().unwrap()],
    )
    .await;

    // Préparer et publier le candidat Git résolu via PrepareIntegration + PublishIntegration
    let attempt_resolved = Uuid::from_u128(0xF004_1051);
    let r_prep = cli
        .send_command(&bench.cmd(
            "PrepareIntegration",
            Some(proj_a),
            attempt_resolved,
            0,
            json!({
                "repo_id": "repo-arb",
                "mission_id": m_source,
                "source_oid": resolved_oid,
                "target_ref": "refs/heads/integration",
                "expected_target_oid": target_head,
                "strategy": "ff_only",
                "workflow_run_id": RUN,
                "policy_version": "f004-010-pol-v1",
                "required_validation_ids": []
            }),
        ))
        .await
        .unwrap();
    assert_eq!(r_prep.state, ReceiptState::Completed);
    let cand_id_str = r_prep
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("integration-candidate:")
        .unwrap()
        .to_owned();

    let r_pub = cli
        .send_command(&bench.cmd(
            "PublishIntegration",
            Some(proj_a),
            cand_id_str.parse::<Uuid>().unwrap(),
            0,
            json!({
                "target_ref": "refs/heads/integration",
                "candidate_id": cand_id_str,
                "candidate_revision": 0,
                "repo_id": "repo-arb"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(r_pub.state, ReceiptState::Completed);
    assert_eq!(
        git_oid(repo_dir.path(), tmpl_dir.path(), "refs/heads/integration").await,
        resolved_oid
    );

    let gi: GetIntegrationResponse = serde_json::from_value(
        cli.query(&bench.query(
            "GetIntegration",
            Some(proj_a),
            json!({"candidate_id": cand_id_str}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(gi.state, "published");

    // 7. Enregistrer invocation vivante de INTEGRATOR_N, puis faire émettre
    //    RecordClaim (worker:agent:INTEGRATOR_N), RecordObservation (harness) et
    //    RecordJudgment (harness) en vérifiant 3 auteurs distincts attribués !
    let (integ_sess_str, integ_sess_rev): (String, i64) = bench
        .open_ro()
        .query_row(
            "SELECT session_id, revision FROM sessions WHERE agent_id = ?1 LIMIT 1",
            [INTEGRATOR_N.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let integ_sess_uuid: Uuid = integ_sess_str.parse().unwrap();
    let compact_integ = cli
        .send_command(&bench.cmd(
            "RequestContextCompaction",
            Some(proj_a),
            integ_sess_uuid,
            u64::try_from(integ_sess_rev).unwrap(),
            json!({
                "session_id": integ_sess_uuid,
                "reason": "Manifeste de contexte initial de INTEGRATOR_N"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(compact_integ.state, ReceiptState::Completed);

    let inv_id = Uuid::from_u128(0xF004_1060);
    let att_id = Uuid::from_u128(0xF004_1061);
    let proc_id = String::from("proc-f004-010-n");
    let db_path = bench.data.path().join("unleash-authority.db");
    let auth_now = bench.auth.to_string();
    let epoch_now = i64::try_from(cli.hello().daemon_epoch.as_u64()).unwrap();
    let zero_hash_str = cas_zero_hash.as_prefixed_str();
    let bhash_str = bundle_hash_str.as_prefixed_str();
    let _ = zero_hash_str;
    tokio::task::spawn_blocking(move || {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.busy_timeout(Duration::from_secs(5)).unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        let sess_id: String = tx
            .query_row(
                "SELECT session_id FROM sessions WHERE agent_id = ?1 LIMIT 1",
                [INTEGRATOR_N.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        let manifest_id: String = tx
            .query_row(
                "SELECT head_manifest_id FROM sessions WHERE session_id = ?1",
                [&sess_id],
                |r| r.get(0),
            )
            .unwrap();
        let trig_ev_id: String = tx
            .query_row("SELECT event_id FROM events LIMIT 1", [], |r| r.get(0))
            .unwrap();
        let now_ms = 1_700_000_000_000_i64;
        tx.execute(
            "INSERT OR IGNORE INTO effective_bundles(
                bundle_hash, schema_version, role_version_id, workflow_version_id,
                requested_model_profile_version_id, allowed_model_policy_hash,
                initial_context_manifest_id, scope_id, scope_revision, content_object_hash
             ) VALUES(?1, 1, ?2, NULL, 'profile-v1', ?1, ?3, ?4, 1, ?1)",
            params![bhash_str, role_integrator_id, manifest_id, proj_a.to_string()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO invocations(
                invocation_id, agent_id, session_id, parent_invocation_id, trigger_event_id,
                task_id, run_id, step_id, effective_bundle_hash, context_manifest_id,
                state, wait_reason, admission_class, revision, created_at_ms
             ) VALUES(?1, ?2, ?3, NULL, ?4, NULL, ?5, NULL, ?6, ?7, 'running', NULL, 'work', 1, ?8)",
            params![
                inv_id.to_string(),
                INTEGRATOR_N.to_string(),
                sess_id,
                trig_ev_id,
                RUN.to_string(),
                bhash_str,
                manifest_id,
                now_ms,
            ],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO invocation_attempts(
                attempt_id, invocation_id, ordinal, authority_generation, daemon_epoch,
                fence, process_id, state, started_at_ms
             ) VALUES(?1, ?2, 1, ?3, ?4, 1, NULL, 'running', ?5)",
            params![
                att_id.to_string(),
                inv_id.to_string(),
                auth_now,
                epoch_now,
                now_ms,
            ],
        )
        .unwrap();
        for (aid, st) in [
            (obs_action_id, "observed_success"),
            (worker_action_id, "observed_success"),
        ] {
            tx.execute(
                "INSERT INTO actions(
                    action_id, origin_kind, control_principal_id, run_id, step_id,
                    invocation_id, attempt_id, replay_worker_id, action_type, payload_hash,
                    authorization_ref, policy_revision, resource_lease_id, authority_generation,
                    daemon_epoch, fence, state, reconcile_strategy, provider_idempotency_key,
                    revision, created_at_ms, project_id, updated_at_ms
                 ) VALUES(
                    ?1, 'invocation', NULL, ?2, NULL,
                    ?3, ?4, NULL, 'GitIntegrate', 'sha256:0000000000000000000000000000000000000000000000000000000000000000',
                    NULL, 0, NULL, ?5,
                    ?6, 1, ?7, 'observe_then_decide', NULL,
                    1, ?8, ?9, ?8
                 )",
                params![
                    aid.to_string(),
                    RUN.to_string(),
                    inv_id.to_string(),
                    att_id.to_string(),
                    auth_now,
                    epoch_now,
                    st,
                    now_ms,
                    proj_a.to_string(),
                ],
            )
            .unwrap();
        }
        tx.execute(
            "INSERT INTO processes(
                process_id, action_id, process_run_uuid, authority_generation, host_id,
                pid, pgid, boot_identity, start_identity, identity_backend, owner_uid,
                cwd_ref, worktree_id, state, last_observed_at_ms
             ) VALUES(?1, ?2, ?3, ?4, 'local', ?5, ?5, NULL, NULL, 'procfs', ?6, '/tmp', NULL, 'live', ?7)",
            params![
                proc_id,
                obs_action_id.to_string(),
                Uuid::from_u128(0xF004_1062).to_string(),
                auth_now,
                i64::from(std::process::id()),
                i64::from(effective_uid()),
                now_ms,
            ],
        )
        .unwrap();
        tx.execute(
            "INSERT OR IGNORE INTO principals(
                principal_id, principal_kind, actor_id, state, created_at_ms
             ) VALUES(?1, 'agent', ?1, 'active', ?2)",
            params![format!("worker:agent:{INTEGRATOR_N}"), now_ms],
        )
        .unwrap();
        tx.execute(
            "UPDATE invocation_attempts SET process_id = ?1 WHERE attempt_id = ?2",
            params![proc_id, att_id.to_string()],
        )
        .unwrap();
        tx.commit().unwrap();
    })
    .await
    .unwrap();

    let obs_bytes = canonicalize_to_vec(&json!({
        "resolved_oid": resolved_oid.hex,
        "target_ref": "refs/heads/integration",
        "two_parent_merge": true,
        "candidate_id": cand_id_str,
    }))
    .unwrap();
    let obs_hash = Sha256Digest::from_bytes(&obs_bytes);
    let obs_payload_json: Map<String, Value> = serde_json::from_slice(&obs_bytes).unwrap();
    let snap_id = format!("git:merge:{}", resolved_oid.hex);
    let snap_sha = Sha256Digest::from_bytes(resolved_oid.hex.as_bytes()).hex();
    let exp_sha = Sha256Digest::from_bytes(b"expectation:git-conflict-resolved").hex();

    let claim_subject = json!({
        "subject_id": cand_id_str,
        "subject_revision": 1,
        "scope_id": proj_a.to_string(),
        "scope_revision": 2,
        "snapshot_ref": {"kind": "git_tree", "id": snap_id, "sha256": snap_sha}
    });

    // a) Claim par worker de INTEGRATOR_N (`worker:agent:INTEGRATOR_N`)
    let r_claim = integrator_worker
        .send_command(&bench.cmd(
            "RecordClaim",
            Some(proj_a),
            Uuid::from_u128(0xF004_1070),
            0,
            json!({
                "schema_version": "unleash.contract-claim.v1",
                "subject": claim_subject,
                "statement": "Conflit résolu par fusion à deux parents selon arbitrage N+2",
                "proposition": {
                    "kind": "observable",
                    "predicate_ref": {"id": "test.expectation_satisfied", "version": 1},
                    "expectation_ref": {"id": "integration-conflict-resolution", "version": 1, "sha256": exp_sha},
                    "execution_binding_id": format!("integrator-{}", INTEGRATOR_N),
                    "asserted_value": true
                },
                "observation_ids": [],
                "run_id": RUN,
                "action_id": worker_action_id
            }),
        ))
        .await
        .unwrap();
    let claim_ev_id: EvidenceId = r_claim
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evidence:")
        .unwrap()
        .parse()
        .unwrap();

    // b) Observation indépendante par HARNESS_SERVICE_PRINCIPAL
    let r_obs = harness
        .send_command(&bench.cmd(
            "RecordObservation",
            Some(proj_a),
            Uuid::from_u128(0xF004_1071),
            0,
            json!({
                "adapter_id": "git-integration-observer",
                "adapter_provenance": "harness.v1",
                "action_id": obs_action_id,
                "run_id": RUN,
                "snapshot_ref": snap_id,
                "schema_version": 1,
                "content_hash": obs_hash,
                "observed_at_ms": 1_700_000_005_000_i64,
                "summary": "Fusion résolue et publiée atomiquement sur refs/heads/integration",
                "payload": obs_payload_json
            }),
        ))
        .await
        .unwrap();
    let obs_ev_id: EvidenceId = r_obs
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evidence:")
        .unwrap()
        .parse()
        .unwrap();

    // c) Jugement par HARNESS_SERVICE_PRINCIPAL corroborant le claim via l'observation
    let r_judg = harness
        .send_command(&bench.cmd(
            "RecordJudgment",
            Some(proj_a),
            Uuid::from_u128(0xF004_1072),
            0,
            json!({
                "contract_ref": {"kind": "contract", "id": "contract.fixture", "version": "1"},
                "subject": claim_subject,
                "verdict": "satisfied",
                "observation_ids": [obs_ev_id],
                "claim_ids": [claim_ev_id],
                "reason": "Résolution de conflit corroborée par l'observation Git du harness",
                "authority_ref": HARNESS_SERVICE_PRINCIPAL,
                "run_id": RUN
            }),
        ))
        .await
        .unwrap();
    let judg_ev_id: EvidenceId = r_judg
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evidence:")
        .unwrap()
        .parse()
        .unwrap();

    // Vérifier attribution distincte des auteurs sur toute la chaîne :
    // 1) Auteur de la décision d'arbitrage & création mission/agent N = `agent:{N2_AGENT}`
    // 2) Auteur du travail / claim de résolution = `worker:agent:{INTEGRATOR_N}`
    // 3) Producteur de l'observation & jugement = `harness:trusted-observer`
    let ev_claim_read: ReadEvidenceResponse = serde_json::from_value(
        cli.query(&bench.query(
            "ReadEvidence",
            Some(proj_a),
            json!({"evidence_id": claim_ev_id}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    let ev_obs_read: ReadEvidenceResponse = serde_json::from_value(
        cli.query(&bench.query(
            "ReadEvidence",
            Some(proj_a),
            json!({"evidence_id": obs_ev_id}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    let ev_judg_read: ReadEvidenceResponse = serde_json::from_value(
        cli.query(&bench.query(
            "ReadEvidence",
            Some(proj_a),
            json!({"evidence_id": judg_ev_id}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();

    let n2_actor = format!("agent:{N2_AGENT}");
    let n_worker_actor = format!("worker:agent:{INTEGRATOR_N}");
    assert_eq!(ev_claim_read.producer_id, n_worker_actor);
    assert_eq!(ev_obs_read.producer_id, HARNESS_SERVICE_PRINCIPAL);
    assert_eq!(ev_judg_read.producer_id, HARNESS_SERVICE_PRINCIPAL);
    assert_ne!(n2_actor, ev_claim_read.producer_id);
    assert_ne!(n2_actor, ev_obs_read.producer_id);
    assert_ne!(ev_claim_read.producer_id, ev_obs_read.producer_id);

    let arb_view = cli
        .query(&bench.query("GetAgent", Some(proj_a), json!({"agent_id": INTEGRATOR_N})))
        .await
        .unwrap()
        .result;
    assert_eq!(arb_view.get("created_by_agent_id"), Some(&json!(N2_AGENT)));
    assert_eq!(arb_view.get("level"), Some(&json!("N")));

    drop((cli, n2, harness, integrator_worker));
    bench.shutdown().await;
}
