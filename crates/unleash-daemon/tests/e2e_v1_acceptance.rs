// SPDX-License-Identifier: Apache-2.0
//! Suite d'acceptance E2E V1 complète sur vrai `UnleashDaemon` + `UnleashClient` + socket Unix
//! (`REQ-API-001`, `REQ-AUTO-001`, `REQ-SEC-001`, `REQ-SEC-003`, `REQ-REC-005`).

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing,
    clippy::similar_names,
    reason = "Suite d'acceptance E2E V1 sur vrai daemon et vrais sockets Unix"
)]

#[expect(
    dead_code,
    reason = "La fixture workflow_run partagée expose des helpers additionnels non utilisés ici"
)]
#[path = "../../unleash-store/tests/support/workflow_run.rs"]
mod workflow_run;

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rusqlite::{Connection, params};
use secrecy::SecretString;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use unleash_client::{
    ClientConfig, ClientError, CommandCorrelationQueue, EventStreamReader, RunPageRequest,
    UnleashClient,
};
use unleash_connectors::{EndpointSecurityPolicy, HttpTimeouts};
use unleash_daemon::{
    AuthVerifierPort, AuthenticatedSession, Capability, ConnectorOAuthClientConfig,
    ConnectorRuntimeConfig, DaemonConfig, DaemonHandle, DaemonStartOutcome,
    NotionConnectorEndpointConfig, PeerUidAuthVerifier, UnleashDaemon,
};
use unleash_domain::{
    ActionId, ActorId, AgentId, AgentLevel, AgentState, AuthorityGeneration, BackupId, CommandId,
    DaemonMode, DraftId, EvidenceId, GoalId, GoalState, InvocationId, MissionId, MissionState,
    ModelPolicy, ProjectId, RequestId, Revision, RunId, SecretRef, Sequence, Sha256Digest,
};
use unleash_platform::{KeyringPort, LocalSecureKeyring, PeerCredentials, effective_uid};
use unleash_protocol::dto::workflows_auto::{
    AutomationDataRevisionProjection, AutomationDraftOrigin, AutomationDraftProjection,
    AutomationDraftState, AutomationEvaluationProjection, AutomationEvaluationState,
    AutomationMode, AutomationVersionProjection, EvaluationTargetCategory, ListWorkflowsResponse,
    WorkflowSimulationProjection, WorkflowSimulationStatus, WorkflowVersionProjection,
};
use unleash_protocol::dto::{
    AccountConnectionProjection, AccountConnectionState, BrowseResourcesResponse,
    ConnectorAccountProjection, ConnectorAccountState, ConnectorProviderKind,
    ConversationMessageProjection, GetClientCapabilitiesResponse, GetIntegrationResponse,
    GoalProjection, GuidedSetupDraftProjection, GuidedSetupValidationProjection,
    GuidedSetupValidationStatus, ListAgentsResponse, ListGoalsResponse,
    ListGuidedTemplatesResponse, ListMissionsResponse, MessageAudience, PreviewResourceResponse,
    ReadEvidenceResponse, RegistryVersionProjection, RoleBindingProjection, SearchEventsResponse,
    SetupPreviewProjection,
};
use unleash_protocol::{
    ClientKind, ClientUploadSegment, CommandEnvelope, ErrorCode, EventCursor, GitObjectFormat,
    GitObjectId, HelloRequest, IpcError, MAX_CLIENT_UPLOAD_BYTES, ProtocolVersion, QueryEnvelope,
    QueryResponse, ReasonCode, ReceiptState, RetryClass, RunPage, SubscribeEventsFrame,
    SubscribeEventsRequest, canonicalize_to_vec, from_json_str_strict,
};
use unleash_store::{
    AggregateKind, CommandMutation, CommitCommandRequest, PrepareObjectRequest,
    PublishObjectReferenceRequest, StoreConfig, UnleashStore, WriteCriticality,
};
use unleash_testkit::{OwnedChild, local_test_dir};
use uuid::Uuid;
use workflow_run::RUN;

const HARNESS_SERVICE_PRINCIPAL: &str = "harness:trusted-observer";

struct AcceptanceAuthVerifier {
    scoped_project: ProjectId,
}

impl AuthVerifierPort for AcceptanceAuthVerifier {
    fn authenticate_peer(
        &self,
        peer: PeerCredentials,
        hello: &HelloRequest,
    ) -> Result<AuthenticatedSession, IpcError> {
        if hello.capabilities.iter().any(|c| c == "scope:a") {
            let mut caps = HashSet::new();
            caps.insert(Capability::QueryState);
            caps.insert(Capability::ManageProjects);
            caps.insert(Capability::ManageMissions);
            let mut allowed = HashSet::new();
            allowed.insert(self.scoped_project);
            let actor_ref = format!("scoped:uid:{}", peer.uid);
            let actor_id = ActorId::new(&actor_ref).map_err(|e| {
                IpcError::new(
                    ErrorCode::AuthenticationFailed,
                    None,
                    e.to_string(),
                    RetryClass::Never,
                )
            })?;
            return Ok(AuthenticatedSession {
                peer_creds: peer,
                client_kind: hello.client_kind,
                actor_ref,
                actor_id,
                capabilities: caps,
                allowed_projects: Some(allowed),
            });
        }
        if hello.client_kind == ClientKind::Worker
            && hello.capabilities.iter().any(|c| c == "harness:service")
        {
            let mut caps = HashSet::new();
            caps.insert(Capability::QueryDaemonDiagnostic);
            caps.insert(Capability::WorkerReport);
            let actor_id = ActorId::new(HARNESS_SERVICE_PRINCIPAL).map_err(|e| {
                IpcError::new(
                    ErrorCode::AuthenticationFailed,
                    None,
                    e.to_string(),
                    RetryClass::Never,
                )
            })?;
            return Ok(AuthenticatedSession {
                peer_creds: peer,
                client_kind: ClientKind::Worker,
                actor_ref: String::from(HARNESS_SERVICE_PRINCIPAL),
                actor_id,
                capabilities: caps,
                allowed_projects: None,
            });
        }
        PeerUidAuthVerifier.authenticate_peer(peer, hello)
    }
}

struct IdSeq(AtomicU64);

impl IdSeq {
    fn new(seed: u64) -> Self {
        Self(AtomicU64::new(seed))
    }

    fn next(&self) -> u128 {
        u128::from(self.0.fetch_add(1, Ordering::Relaxed))
    }
}

fn store_config(data_root: &Path) -> StoreConfig {
    let mut cfg = StoreConfig::new(data_root);
    cfg.owner_uid = effective_uid();
    cfg
}

async fn start_daemon(data_root: &Path, rdv_dir: &Path, scoped_project: ProjectId) -> DaemonHandle {
    std::fs::set_permissions(rdv_dir, PermissionsExt::from_mode(0o700)).unwrap();
    let cfg = DaemonConfig {
        data_root: Some(data_root.to_path_buf()),
        rendezvous_dir: Some(rdv_dir.to_path_buf()),
        auth_verifier: Arc::new(AcceptanceAuthVerifier { scoped_project }),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg).await.unwrap() else {
        panic!("Le daemon doit démarrer en mode Started");
    };
    handle
}

async fn connect_client(handle: &DaemonHandle, kind: ClientKind, caps: Vec<&str>) -> UnleashClient {
    let mut cfg = ClientConfig::new(handle.socket_path().to_path_buf(), kind, "e2e-v1-accept");
    if !caps.is_empty() {
        cfg = cfg.with_capabilities(caps.into_iter().map(ToOwned::to_owned).collect());
    }
    UnleashClient::connect(cfg).await.unwrap()
}

fn cmd_env(
    auth: AuthorityGeneration,
    seq: &IdSeq,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    expected_revision: Revision,
    command_type: &str,
    payload: Value,
) -> CommandEnvelope {
    let id = seq.next();
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: auth,
        actor_ref: None,
        project_id,
        aggregate_id,
        expected_revision,
        command_type: command_type.to_owned(),
        payload: serde_json::from_value(payload).unwrap(),
    }
}

fn qry_env(
    seq: &IdSeq,
    project_id: Option<ProjectId>,
    query_type: &str,
    payload: Value,
) -> QueryEnvelope {
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(seq.next()),
        query_type: query_type.to_owned(),
        project_id,
        payload: serde_json::from_value(payload).unwrap(),
    }
}

fn decode_query<T: serde::de::DeserializeOwned>(resp: QueryResponse) -> T {
    serde_json::from_value(resp.result).unwrap()
}

fn expect_remote_err<T: std::fmt::Debug>(res: Result<T, ClientError>) -> IpcError {
    match res {
        Err(ClientError::Remote(err)) => err,
        other => panic!("Erreur IPC distante attendue, reçu : {other:?}"),
    }
}

fn run_git_owned(repo: &Path, args: &[&str]) -> String {
    let child = Command::new("git")
        .args(args)
        .current_dir(repo)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut owned = OwnedChild::new(child);
    let stdout_pipe = owned.stdout.take().unwrap();
    let stderr_pipe = owned.stderr.take().unwrap();
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut std::io::BufReader::new(stdout_pipe), &mut buf).unwrap();
        buf
    });
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut std::io::BufReader::new(stderr_pipe), &mut buf).unwrap();
        buf
    });
    let status = owned.wait().unwrap();
    let stdout_bytes = out_reader.join().unwrap();
    let stderr_bytes = err_reader.join().unwrap();
    assert!(
        status.success(),
        "git {:?} échoué ({}): {}",
        args,
        status,
        String::from_utf8_lossy(&stderr_bytes)
    );
    String::from_utf8_lossy(&stdout_bytes).trim().to_owned()
}

async fn issue_f009_discovery_receipt(
    client: &mut UnleashClient,
    auth: AuthorityGeneration,
    seq: &IdSeq,
    pid: ProjectId,
    objective: &str,
) -> String {
    let intent_id = Uuid::from_u128(0x9000_0000_0000 + seq.next());
    let intent_rcpt = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(pid),
            intent_id,
            Revision::INITIAL,
            "DeclareWorkIntent",
            json!({
                "category": "technical_resource",
                "objective": objective,
                "mission_id": null,
                "constraints": [],
                "deadline_at": null
            }),
        ))
        .await
        .unwrap();

    let query_agg = Uuid::from_u128(0x9100_0000_0000 + seq.next());
    let disc_rcpt = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(pid),
            query_agg,
            Revision::INITIAL,
            "DiscoverResources",
            json!({
                "intent_id": intent_rcpt.aggregate_id,
                "intent_revision": intent_rcpt.new_revision,
                "resource_kinds": ["technical_resource"],
                "query": objective,
                "scope": {
                    "project_id": pid,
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

    let page_resp = client
        .query(&qry_env(
            seq,
            Some(pid),
            "GetCommandReceipt",
            json!({
                "command_id": disc_rcpt.command_id,
                "result_ref": disc_rcpt.result_ref.as_deref().unwrap()
            }),
        ))
        .await
        .unwrap();
    let query_id: Uuid = serde_json::from_value(page_resp.result["query_id"].clone()).unwrap();
    let catalog_revision = page_resp.result["catalog_revision"].as_u64().unwrap();

    let dec_id = Uuid::from_u128(0x9200_0000_0000 + seq.next());
    let dec_rcpt = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(pid),
            dec_id,
            Revision::INITIAL,
            "RecordDiscoveryDecision",
            json!({
                "intent_id": intent_rcpt.aggregate_id,
                "intent_revision": intent_rcpt.new_revision,
                "query_ids": [query_id],
                "purpose": "pre_creation",
                "decision": "create",
                "strategy": "new",
                "candidate_ids": [],
                "justification": "Création autorisée après recherche F009",
                "target_resource_id": null,
                "target_version_ref": null,
                "supersedes_receipt_id": null,
                "creation_use_id": null,
                "expected_catalog_revision": catalog_revision
            }),
        ))
        .await
        .unwrap();
    dec_rcpt.result_ref.unwrap()
}

fn sample_reconcile_template_draft(left: &str, right: &str) -> String {
    serde_json::to_string_pretty(&json!({
        "template_id": "template.reconcile-csv",
        "parameters": {
            "left_source": left,
            "right_source": right,
            "join_key": "id",
            "compare_columns": ["label"],
            "amount_columns": ["amount"],
            "separator": "comma",
            "duplicate_policy": "block",
            "max_items": 10_000,
            "max_bytes": 10_485_760
        }
    }))
    .unwrap()
}

fn v11_root_fail_workflow_doc(workflow_id: &str) -> Value {
    json!({
        "schema_version": "unleash.workflow.v1.1",
        "workflow_id": workflow_id,
        "version": 1,
        "name": "Workflow V1.1 déterministe",
        "description": "Définition locale bornée sans appel modèle.",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": 1,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 0
        },
        "body": {
            "id": "root",
            "kind": "fail",
            "code": "DONE",
            "message": "terminaison bornée"
        },
        "completion": {
            "success_when": { "op": "exists", "path": "/results/root/status" }
        }
    })
}

fn v12_forbidden_workflow_doc(workflow_id: &str) -> Value {
    json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": workflow_id,
        "version": 1,
        "name": "Workflow V1 déterministe",
        "description": "Workflow v1.2 déterministe.",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": 2,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 0
        },
        "body": {
            "id": "root",
            "kind": "sequence",
            "steps": [
                {
                    "id": "step_fail",
                    "kind": "fail",
                    "code": "DONE",
                    "message": "terminaison bornée"
                }
            ]
        },
        "completion": {
            "success_when": { "op": "exists", "path": "/results/root" }
        }
    })
}

fn seed_cas_live_object(
    store: &UnleashStore,
    bytes: &[u8],
    media_type: &str,
    owner_id: &str,
) -> Sha256Digest {
    let hash = Sha256Digest::from_bytes(bytes);
    let handle = store
        .prepare_object(PrepareObjectRequest {
            object_hash: hash,
            byte_length: u64::try_from(bytes.len()).unwrap(),
            media_type: media_type.to_owned(),
            owner_kind: "project".to_owned(),
            owner_id: owner_id.to_owned(),
        })
        .unwrap();
    if !handle.already_live && handle.is_physical_writer {
        store.write_prepared_object_bytes(&handle, bytes).unwrap();
    }
    store
        .publish_owned_object_reference(PublishObjectReferenceRequest {
            pin_id: handle.pin_id,
            object_hash: hash,
            object_generation: handle.object_generation,
            owner_kind: "project".to_owned(),
            owner_id: owner_id.to_owned(),
            source_field: "seed".to_owned(),
        })
        .unwrap();
    hash
}

// ============================================================================
// Parcours A–E : Core / Goals / Missions / Agents N+2..N / Conversations /
// Guided Setup Q-20 / Décisions sous quiescence
// ============================================================================
#[tokio::test]
async fn e2e_v1_parcours_a_e_core_goals_missions_agents_conversations_guided_setup() {
    let data = local_test_dir("e2e-ae-dat").unwrap();
    let rdv = local_test_dir("e2e-ae-rdv").unwrap();
    let seq = IdSeq::new(0xA000_0001);
    let pid = ProjectId::from_u128(0xE2EA_0001);

    let n2_global = AgentId::from_u128(0xE2EA_0101);
    let n2_proj = AgentId::from_u128(0xE2EA_0102);
    let n1_proj = AgentId::from_u128(0xE2EA_0103);
    let n0_proj = AgentId::from_u128(0xE2EA_0104);

    let handle = start_daemon(data.path(), rdv.path(), pid).await;
    let mut cli = connect_client(&handle, ClientKind::Cli, vec![]).await;
    let auth = cli.hello().authority_generation;

    // 1. Création projet réel via IPC
    let proj_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            pid.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({ "name": "Projet Acceptance E2E A-E", "weight": 2 }),
        ))
        .await
        .unwrap();
    assert_eq!(proj_rcpt.state, ReceiptState::Completed);

    // 2. Création Goal + révision via IPC
    let goal_id = GoalId::from_u128(0xE2EA_0201);
    let goal_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            goal_id.as_uuid(),
            Revision::INITIAL,
            "CreateGoal",
            json!({
                "title": "Goal E2E V1",
                "completion_policy": "human",
                "definition_ref": "def.e2e.v1",
                "criteria": ["conversations vérifiées", "guided setup appliqué"],
                "priority": 1
            }),
        ))
        .await
        .unwrap();
    assert_eq!(goal_rcpt.state, ReceiptState::Completed);

    let rev_goal = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            goal_id.as_uuid(),
            Revision::new(1),
            "ReviseGoal",
            json!({ "definition_ref": "def.e2e.v2", "reason": "Affinage critère V1" }),
        ))
        .await
        .unwrap();
    assert_eq!(rev_goal.new_revision, Revision::new(2));
    let goal_proj: GoalProjection = decode_query(
        cli.query(&qry_env(
            &seq,
            Some(pid),
            "GetGoal",
            json!({ "goal_id": goal_id }),
        ))
        .await
        .unwrap(),
    );
    assert_eq!(goal_proj.state, GoalState::Draft);
    assert_eq!(goal_proj.definition_ref, "def.e2e.v2");

    // 3. Arrêt contrôlé pour enregistrer la hiérarchie organisationnelle N+2 -> N+1 -> N + run forbidden
    //    (les agents de niveau N+2 / N+1 représentent la structure hiérarchique d'autorité)
    drop(cli);
    handle
        .shutdown_graceful("seed hierarchy N+2..N")
        .await
        .unwrap();

    let mission_id = MissionId::from_u128(0xE2EA_0301);
    let run_forb = RunId::from_u128(0xE2EA_0401);
    {
        let data_path = data.path().to_path_buf();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(store_config(&data_path)).unwrap();
            let actor_ref = format!("uid:{}", effective_uid());
            let auth_now = store.active_authority_generation().unwrap();
            let mut idx = 10_u128;
            let commit_cmd = |cmd_id_off: u128,
                              cmd_type: &str,
                              agg_kind: AggregateKind,
                              proj: Option<ProjectId>,
                              agg_id: Uuid,
                              mut_op: CommandMutation| {
                let cid = CommandId::from_u128(0xE2EA_F000 + cmd_id_off);
                let req = CommitCommandRequest {
                    actor_id: ActorId::new(&actor_ref).unwrap(),
                    envelope: CommandEnvelope {
                        protocol_version: ProtocolVersion,
                        request_id: RequestId::from_u128(0xE2EA_F000 + cmd_id_off),
                        command_id: cid,
                        authority_generation: auth_now,
                        actor_ref: Some(actor_ref.clone()),
                        project_id: proj,
                        aggregate_id: agg_id,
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
                    mutation: mut_op,
                    events: vec![],
                    capacity_reservations: vec![],
                    budget_reservations: vec![],
                };
                store.commit_command(req).unwrap();
            };

            for (aid, p, parent, level) in [
                (n2_global, None, None, AgentLevel::NPlus2),
                (n2_proj, Some(pid), Some(n2_global), AgentLevel::NPlus2),
                (n1_proj, Some(pid), Some(n2_proj), AgentLevel::NPlus1),
                (n0_proj, Some(pid), Some(n1_proj), AgentLevel::N),
            ] {
                idx += 1;
                commit_cmd(
                    idx,
                    "CreateAgent",
                    AggregateKind::Agent,
                    p,
                    aid.as_uuid(),
                    CommandMutation::CreateAgent {
                        agent_id: aid,
                        level,
                        organization_parent_id: parent,
                        created_by_agent_id: parent,
                        project_id: p,
                        state: AgentState::Dormant,
                    },
                );
            }

            let wf_bytes = serde_json::to_vec(&v12_forbidden_workflow_doc("wf.e2e.ae")).unwrap();
            let wf_hash =
                seed_cas_live_object(&store, &wf_bytes, "application/json", &pid.to_string());
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let ts = now.as_i64();
                    tx.execute(
                        "INSERT INTO workflow_versions(workflow_version_id,schema_version,visibility,content_hash,created_at_ms,publication_project_id)
                         VALUES('wf.ae@1',1,'published',?1,?2,?3)",
                        params![wf_hash.as_prefixed_str(), ts, pid.to_string()],
                    )?;
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }

    let handle = start_daemon(data.path(), rdv.path(), pid).await;
    let mut cli = connect_client(&handle, ClientKind::Cli, vec![]).await;
    let mut scoped = connect_client(&handle, ClientKind::Tui, vec!["scope:a"]).await;
    let auth = cli.hello().authority_generation;

    // Vérification hiérarchie N+2, N+1, N via ListAgents
    let agents_list: ListAgentsResponse = decode_query(
        scoped
            .query(&qry_env(
                &seq,
                Some(pid),
                "ListAgents",
                json!({ "page_size": 10 }),
            ))
            .await
            .unwrap(),
    );
    let levels: BTreeSet<AgentLevel> = agents_list.items.iter().map(|a| a.level).collect();
    assert!(levels.contains(&AgentLevel::NPlus2));
    assert!(levels.contains(&AgentLevel::NPlus1));
    assert!(levels.contains(&AgentLevel::N));

    // 4. AssignMission rattachée au Goal
    let assign_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            mission_id.as_uuid(),
            Revision::INITIAL,
            "AssignMission",
            json!({
                "completion_policy": "human",
                "state": "active",
                "goal_id": goal_id
            }),
        ))
        .await
        .unwrap();
    assert_eq!(assign_rcpt.state, ReceiptState::Accepted);

    // 5. SendHumanMessage direct vers N+1 -> visible_to_n2 == true + boîte aux lettres N+2
    let conv_id = Uuid::from_u128(0xE2EA_0501);
    let msg_rcpt = scoped
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            conv_id,
            Revision::INITIAL,
            "SendHumanMessage",
            json!({
                "mission_id": mission_id,
                "recipient_agent_id": n1_proj,
                "audience": "direct",
                "body": "Préparer le cadrage E2E sous supervision N+2"
            }),
        ))
        .await
        .unwrap();
    let msg_id = msg_rcpt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("message:")
        .unwrap()
        .to_owned();
    let msg_proj: ConversationMessageProjection = decode_query(
        scoped
            .query(&qry_env(
                &seq,
                Some(pid),
                "GetMessage",
                json!({ "message_id": msg_id, "conversation_id": conv_id.to_string() }),
            ))
            .await
            .unwrap(),
    );
    assert!(msg_proj.visible_to_n2);
    assert!(msg_proj.needs_processing);
    assert_eq!(msg_proj.audience, MessageAudience::Direct);

    // 6. Démarrer un run `model_policy = forbidden` lié à la mission -> SendHumanMessage direct refusé (ModelCallsForbidden)
    drop((cli, scoped));
    handle
        .shutdown_graceful("seed forbidden run on mission")
        .await
        .unwrap();
    {
        let data_path = data.path().to_path_buf();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(store_config(&data_path)).unwrap();
            let hash = seed_cas_live_object(
                &store,
                b"{\"ae\":\"forb\"}",
                "application/json",
                &pid.to_string(),
            )
            .as_prefixed_str();
            let actor_ref = format!("uid:{}", effective_uid());
            let auth_now = store.active_authority_generation().unwrap();
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let ts = now.as_i64();
                    tx.execute(
                        "INSERT INTO discovery_receipts(discovery_receipt_id,authority_generation,decision,content_hash,created_at_ms)
                         VALUES('disc-ae-forb',?1,'create',?2,?3)",
                        params![auth_now.to_string(), hash, ts],
                    )?;
                    tx.execute(
                        "INSERT INTO evaluation_reports(evaluation_report_id,subject_kind,subject_id,required_checks,judge_policy,result,content_hash,created_at_ms)
                         VALUES('eval-ae-forb','automation','auto.ae.forb','[]','det','passed',?1,?2)",
                        params![hash, ts],
                    )?;
                    tx.execute(
                        "INSERT INTO registry_entries(entry_kind,scope_kind,scope_owner_key,entry_id,state,revision)
                         VALUES('automation','global','global','auto.ae.forb','active',1)",
                        [],
                    )?;
                    tx.execute(
                        "INSERT INTO registry_versions(registry_version_id,entry_kind,scope_kind,scope_owner_key,entry_id,version,schema_version,content_hash,publication_state,author_principal_id,discovery_receipt_id,evaluation_report_id,published_at_ms)
                         VALUES('rv-ae-forb','automation','global','global','auto.ae.forb',1,1,?1,'published',?2,'disc-ae-forb','eval-ae-forb',?3)",
                        params![hash, actor_ref, ts],
                    )?;
                    tx.execute(
                        "INSERT INTO automation_versions(automation_version_id,registry_version_id,parameter_schema_hash,content_hash)
                         VALUES('av-ae-forb','rv-ae-forb',?1,?1)",
                        params![hash],
                    )?;
                    tx.execute(
                        "INSERT INTO automation_version_modes(automation_version_id,automation_mode,workflow_version_id,model_policy,driver_manifest_hash,contract_manifest_hash)
                         VALUES('av-ae-forb','replay','wf.ae@1','forbidden',?1,?1)",
                        params![hash],
                    )?;
                    tx.execute(
                        "INSERT INTO workflow_runs(run_id,mission_id,workflow_version_id,purpose,selection_reason,effective_bundle_hash,state,revision,started_at_ms)
                         VALUES(?1,?2,'wf.ae@1','operational','e2e forbidden',?3,'running',1,?4)",
                        params![run_forb.to_string(), mission_id.to_string(), hash, ts],
                    )?;
                    tx.execute(
                        "INSERT INTO mission_assignments(assignment_id,mission_id,agent_id,role_version_id,scope_id,scope_revision,assignment_epoch,state,revision)
                         VALUES(?1,?2,?3,'role.leader@1','scope.ae',0,0,'active',1)",
                        params![
                            Uuid::from_u128(0xE2EA_0601).to_string(),
                            mission_id.to_string(),
                            n1_proj.to_string()
                        ],
                    )?;
                    let rcpt_ae: String = tx.query_row(
                        "SELECT receipt_id FROM command_receipts LIMIT 1",
                        [],
                        |r| r.get(0),
                    )?;
                    tx.execute(
                        "INSERT INTO source_bindings(source_binding_id,project_id,kind,target_ref,state,revision,created_at_ms)
                         VALUES('sb-ae',?1,'csv','file:in.csv','active',1,?2)",
                        params![pid.to_string(), ts],
                    )?;
                    tx.execute(
                        "INSERT INTO automation_data_revisions(data_revision_id,source_binding_id,schema_hash,parser_profile_hash,content_hash,row_count,validation_receipt_id,created_at_ms)
                         VALUES('dr-ae','sb-ae',?1,?1,?1,1,?2,?3)",
                        params![hash, rcpt_ae, ts],
                    )?;
                    tx.execute(
                        "INSERT INTO automation_runs(run_id,automation_version_id,data_revision_id,automation_mode,model_policy,driver_manifest_hash)
                         VALUES(?1,'av-ae-forb','dr-ae','replay','forbidden',?2)",
                        params![run_forb.to_string(), hash],
                    )?;
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }

    let handle = start_daemon(data.path(), rdv.path(), pid).await;
    let mut cli = connect_client(&handle, ClientKind::Cli, vec![]).await;
    let mut scoped = connect_client(&handle, ClientKind::Tui, vec!["scope:a"]).await;
    let auth = cli.hello().authority_generation;

    let forb_msg_err = expect_remote_err(
        scoped
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                conv_id,
                Revision::new(1),
                "SendHumanMessage",
                json!({
                    "conversation_id": conv_id.to_string(),
                    "mission_id": mission_id,
                    "recipient_agent_id": n1_proj,
                    "audience": "direct",
                    "body": "Appel modèle interdit sous run forbidden"
                }),
            ))
            .await,
    );
    assert_eq!(forb_msg_err.code, ErrorCode::CapabilityDenied);
    assert_eq!(
        forb_msg_err.reason_code,
        Some(ReasonCode::ModelCallsForbidden)
    );

    // 7. Guided Setup Q-20 : CreateGuidedSetupDraft -> ValidateGuidedSetup -> GetSetupPreview -> ApplyGuidedSetup (sans StartRun implicite)
    let (runs_before, _): (RunPage, _) = scoped
        .list_runs(
            RequestId::from_u128(seq.next()),
            pid,
            &RunPageRequest::first(),
        )
        .await
        .unwrap();
    let tpls: ListGuidedTemplatesResponse = decode_query(
        scoped
            .query(&qry_env(&seq, Some(pid), "ListGuidedTemplates", json!({})))
            .await
            .unwrap(),
    );
    let tpl_digest = tpls
        .items
        .iter()
        .find(|t| t.template_id == "template.reconcile-csv")
        .unwrap()
        .digest;
    let gs_draft = DraftId::from_u128(0xE2EA_0701);
    scoped
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            gs_draft.as_uuid(),
            Revision::INITIAL,
            "CreateGuidedSetupDraft",
            json!({
                "template_id": "template.reconcile-csv",
                "template_version_id": "template.reconcile-csv@1",
                "template_digest": tpl_digest,
                "name": "Réconciliation Q-20",
                "goal": "Valider zéro divergence CSV",
                "completion_criteria": ["0 écart"],
                "sources": ["file:left.csv", "file:right.csv"],
                "mode": "forbidden"
            }),
        ))
        .await
        .unwrap();
    let gs_draft_proj: GuidedSetupDraftProjection = decode_query(
        scoped
            .query(&qry_env(
                &seq,
                Some(pid),
                "GetGuidedSetupDraft",
                json!({ "draft_id": gs_draft.to_string() }),
            ))
            .await
            .unwrap(),
    );
    let gs_val_rcpt = scoped
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            gs_draft.as_uuid(),
            Revision::new(1),
            "ValidateGuidedSetup",
            json!({
                "template_id": "template.reconcile-csv",
                "template_version_id": "template.reconcile-csv@1"
            }),
        ))
        .await
        .unwrap();
    let gs_val_id = gs_val_rcpt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("guided-validation:")
        .unwrap()
        .to_owned();
    let gs_val_proj: GuidedSetupValidationProjection = decode_query(
        scoped
            .query(&qry_env(
                &seq,
                Some(pid),
                "GetGuidedSetupValidation",
                json!({
                    "validation_id": gs_val_id,
                    "draft_id": gs_draft.to_string(),
                    "draft_revision": 1
                }),
            ))
            .await
            .unwrap(),
    );
    assert_eq!(gs_val_proj.status, GuidedSetupValidationStatus::Valid);

    let gs_preview: SetupPreviewProjection = decode_query(
        scoped
            .query(&qry_env(
                &seq,
                Some(pid),
                "GetSetupPreview",
                json!({
                    "draft_id": gs_draft.to_string(),
                    "template_id": "template.reconcile-csv",
                    "draft_revision": 1
                }),
            ))
            .await
            .unwrap(),
    );
    assert_eq!(gs_preview.source_mode, "replay");

    let apply_rcpt = scoped
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            gs_draft.as_uuid(),
            Revision::new(1),
            "ApplyGuidedSetup",
            json!({
                "template_id": "template.reconcile-csv",
                "draft_revision": 1,
                "content_hash": gs_draft_proj.content_hash,
                "validation_id": gs_val_id,
                "preview_digest": gs_preview.preview_digest,
                "model_policy": "forbidden",
                "mandate_ref": "mandate:e2e"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(apply_rcpt.state, ReceiptState::Completed);

    // Vérifier que ApplyGuidedSetup a créé Goal + Mission sans déclencher de StartRun implicite
    let goals_after: ListGoalsResponse = decode_query(
        scoped
            .query(&qry_env(&seq, Some(pid), "ListGoals", json!({})))
            .await
            .unwrap(),
    );
    let missions_after: ListMissionsResponse = decode_query(
        scoped
            .query(&qry_env(&seq, Some(pid), "ListMissions", json!({})))
            .await
            .unwrap(),
    );
    assert_eq!(goals_after.items.len(), 2);
    assert_eq!(missions_after.items.len(), 2);
    let gs_mission = missions_after
        .items
        .iter()
        .find(|m| m.mission_id != mission_id)
        .unwrap();
    assert_eq!(gs_mission.state, MissionState::Ready);
    let (runs_after, _): (RunPage, _) = scoped
        .list_runs(
            RequestId::from_u128(seq.next()),
            pid,
            &RunPageRequest::first(),
        )
        .await
        .unwrap();
    assert_eq!(runs_after.items, runs_before.items);
    assert!(
        !runs_after
            .items
            .iter()
            .any(|r| r.mission_id == gs_mission.mission_id),
        "ApplyGuidedSetup ne doit démarrer aucun run implicite"
    );

    // 8. Décisions sous quiescence : refusées tant que run_forb tourne, puis acceptées après CancelRun
    let non_quiescent = expect_remote_err(
        cli.send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            mission_id.as_uuid(),
            Revision::new(1),
            "RecordMissionDecision",
            json!({
                "verdict": "accept",
                "owner_epoch": 0,
                "reviewed_revision": 1,
                "confirmed_explicitly": true,
                "reason": "Run encore actif"
            }),
        ))
        .await,
    );
    assert_eq!(non_quiescent.code, ErrorCode::ContractViolation);
    assert_eq!(non_quiescent.reason_code, Some(ReasonCode::DoneNotMet));

    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(pid),
        run_forb.as_uuid(),
        Revision::new(1),
        "CancelRun",
        json!({ "run_id": run_forb, "reason": "Atteindre quiescence" }),
    ))
    .await
    .unwrap();

    // Le goal G1 ne peut être clos tant qu'une mission sœur n'est pas terminale ; clôturons mission_id d'abord
    let dec_m = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            mission_id.as_uuid(),
            Revision::new(1),
            "RecordMissionDecision",
            json!({
                "verdict": "accept",
                "owner_epoch": 0,
                "reviewed_revision": 1,
                "confirmed_explicitly": true,
                "reason": "Mission quiescente validée"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(dec_m.state, ReceiptState::Completed);

    let dec_g = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            goal_id.as_uuid(),
            Revision::new(2),
            "RecordGoalDecision",
            json!({
                "verdict": "accept",
                "owner_epoch": 0,
                "reviewed_revision": 2,
                "confirmed_explicitly": true,
                "reason": "Goal E2E clôturé sous quiescence"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(dec_g.state, ReceiptState::Completed);

    drop((scoped, cli));
    handle.shutdown_graceful("parcours A-E ok").await.unwrap();
}

// ============================================================================
// Parcours F–J : Workflows / Simulations / Runs / Discovery F009 / Roles & Skills /
// Worker Claims vs Harness Observations vs Contractual Judgments
// ============================================================================
#[tokio::test]
async fn e2e_v1_parcours_f_j_workflows_runs_discovery_roles_and_evidence_separation() {
    let data = local_test_dir("e2e-fj-dat").unwrap();
    let rdv = local_test_dir("e2e-fj-rdv").unwrap();
    let seq = IdSeq::new(0xB000_0001);

    let inv_id = InvocationId::from_u128(0xE2EB_0010);
    let attempt_id = Uuid::from_u128(0xE2EB_0011);
    let inv_action_ok = ActionId::from_u128(0xE2EB_0012);

    let (proj_a, pub_fixture_hash) = tokio::task::spawn_blocking({
        let data_path = data.path().to_path_buf();
        move || {
            let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
            let (fixture, create_run_cmd, caller) = workflow_run::prepare_with_role(
                store_config(&data_path),
                actor.clone(),
                AgentLevel::N,
                |wf, scope, project| {
                    *scope.pointer_mut("/scopes/implementation").unwrap() = json!({
                        "scope_id": project.to_string(),
                        "scope_revision": 1
                    });
                    *wf.pointer_mut("/bindings/future/capability_ceiling")
                        .unwrap() = json!(["fs.read"]);
                },
                |role| {
                    assert!(workflow_run::without_worktree(role));
                },
            );
            let proj_a = create_run_cmd.project_id.unwrap();
            let pub_fixture_hash: Sha256Digest = fixture
                .store
                .read_snapshot(|conn, _| {
                    let h: String = conn.query_row(
                        "SELECT content_hash FROM workflow_versions WHERE workflow_version_id = ?1",
                        [workflow_run::PUBLISHED],
                        |r| r.get(0),
                    )?;
                    Ok(h.parse()?)
                })
                .unwrap();

            // Skill & Role v2 tardifs pour BindRole réel
            let rule = json!({
                "id": "output-shape", "validator": "json_schema", "phase": "completion",
                "severity": "required", "on_unknown": "block", "parameters": {"target": "output"}
            });
            let skill_v2 = json!({
                "schema_version": "unleash.skill.v1",
                "skill_id": "skill.fixture",
                "version": 2,
                "scope": {"kind": "project", "owner_id": proj_a},
                "name": "Skill v2",
                "description": "Skill tardive E2E",
                "instructions": "Return JSON.",
                "input_schema": {"type": "object"},
                "output_schema": {"type": "object"},
                "requested_capabilities": ["fs.read"],
                "tools": [],
                "resources": [],
                "acl": {"read_scopes": ["project"], "requested_grants": []},
                "evaluation_policy": {"required_checks": ["schema"], "judge_policy": "none"},
                "contract": {"contract_id": "contract.fixture", "version": 1, "rules": [rule]},
                "provenance": {
                    "author": actor.to_string(),
                    "source_uri": null,
                    "license": "Apache-2.0",
                    "discovery_receipt_id": "skill-v2-disc",
                    "derived_from": []
                }
            });
            workflow_run::publish_scoped_fixture_version(
                &fixture,
                &actor.to_string(),
                "skill",
                ("project", &proj_a.to_string()),
                "skill.fixture",
                ("skill-v2", 2),
                &skill_v2,
            );
            let mut role_v2 = workflow_run::workflow_task::fixture_role(
                "role.fixture",
                "role-v2-disc",
                "N",
                proj_a,
                &actor.to_string(),
            );
            let skill_ref = json!({
                "id": "skill.fixture",
                "version": 2,
                "scope": {"kind": "project", "owner_id": proj_a}
            });
            let obj = role_v2.as_object_mut().unwrap();
            obj.insert("version".to_owned(), json!(2));
            obj.insert("entry_skill".to_owned(), skill_ref.clone());
            obj.insert("skills".to_owned(), json!([skill_ref]));
            obj.insert("requested_capabilities".to_owned(), json!(["fs.read"]));
            workflow_run::publish_scoped_fixture_version(
                &fixture,
                &actor.to_string(),
                "role",
                ("project", &proj_a.to_string()),
                "role.fixture",
                ("role-v2", 2),
                &role_v2,
            );

            let prepared = fixture
                .store
                .create_prepared_workflow_run(create_run_cmd, caller.clone())
                .unwrap();
            let mut start_cmd = fixture.envelope(
                23,
                RUN.as_uuid(),
                prepared.receipt().new_revision,
                "StartRun",
            );
            start_cmd.payload = Map::new();
            let _ = fixture
                .store
                .start_prepared_workflow_run(start_cmd, caller)
                .unwrap();

            fixture
                .store
                .register_principal(HARNESS_SERVICE_PRINCIPAL, "service", HARNESS_SERVICE_PRINCIPAL)
                .unwrap();

            let manifest_id = format!("manifest-{}", Uuid::from_u128(0xE2EB_0022));
            let cas_obj_hash = seed_cas_live_object(&fixture.store, b"{}", "application/json", &proj_a.to_string());
            fixture
                .store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let (auth_gen, stream_id): (String, String) = tx.query_row(
                        "SELECT authority_generation, stream_id FROM daemon_state WHERE singleton = 1",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?;
                    let agent_id = Uuid::from_u128(0xE2EB_0020).to_string();
                    let sess_id = Uuid::from_u128(0xE2EB_0021).to_string();
                    let bundle_hash: String = tx.query_row(
                        "SELECT effective_bundle_hash FROM workflow_runs WHERE run_id = ?1",
                        [RUN.to_string()],
                        |r| r.get(0),
                    )?;
                    let ev_id: String = tx.query_row(
                        "SELECT event_id FROM events WHERE stream_id = ?1 LIMIT 1",
                        [&stream_id],
                        |r| r.get(0),
                    )?;
                    tx.execute(
                        "INSERT INTO agents(agent_id,level,organization_parent_id,created_by_agent_id,project_id,state,revision)
                         VALUES(?1,'N',NULL,NULL,?2,'active',1)",
                        params![agent_id, proj_a.to_string()],
                    )?;
                    tx.execute(
                        "INSERT INTO sessions(session_id,agent_id,head_manifest_id,revision,state,created_at_ms)
                         VALUES(?1,?2,?3,1,'open',?4)",
                        params![sess_id, agent_id, manifest_id, now.as_i64()],
                    )?;
                    tx.execute(
                        "INSERT INTO context_manifests(manifest_id,session_id,parent_manifest_id,base_session_revision,content_hash,schema_version,created_at_ms)
                         VALUES(?1,?2,NULL,0,?3,1,?4)",
                        params![manifest_id, sess_id, cas_obj_hash.as_prefixed_str(), now.as_i64()],
                    )?;
                    tx.execute(
                        "INSERT OR IGNORE INTO effective_bundles(bundle_hash,schema_version,role_version_id,workflow_version_id,requested_model_profile_version_id,allowed_model_policy_hash,initial_context_manifest_id,scope_id,scope_revision,content_object_hash)
                         VALUES(?1,1,'role-v1',NULL,'profile-v1',?2,?3,?4,1,?2)",
                        params![bundle_hash, cas_obj_hash.as_prefixed_str(), manifest_id, proj_a.to_string()],
                    )?;
                    tx.execute(
                        "INSERT INTO invocations(invocation_id,agent_id,session_id,parent_invocation_id,trigger_event_id,task_id,run_id,step_id,effective_bundle_hash,context_manifest_id,state,wait_reason,admission_class,revision,created_at_ms)
                         VALUES(?1,?2,?3,NULL,?4,NULL,?5,NULL,?6,?7,'running',NULL,'work',1,?8)",
                        params![inv_id.to_string(), agent_id, sess_id, ev_id, RUN.to_string(), bundle_hash, manifest_id, now.as_i64()],
                    )?;
                    let proc_id = String::from("proc-worker-e2e");
                    tx.execute(
                        "INSERT INTO invocation_attempts(attempt_id,invocation_id,ordinal,authority_generation,daemon_epoch,fence,process_id,state,started_at_ms)
                         VALUES(?1,?2,1,?3,1,1,NULL,'running',?4)",
                        params![attempt_id.to_string(), inv_id.to_string(), auth_gen, now.as_i64()],
                    )?;
                    tx.execute(
                        "INSERT INTO actions(action_id,origin_kind,control_principal_id,run_id,step_id,invocation_id,attempt_id,replay_worker_id,action_type,payload_hash,authorization_ref,policy_revision,resource_lease_id,authority_generation,daemon_epoch,fence,state,reconcile_strategy,provider_idempotency_key,revision,created_at_ms,project_id,updated_at_ms)
                         VALUES(?1,'invocation',NULL,?2,NULL,?3,?4,NULL,'RunTests','sha256:0000000000000000000000000000000000000000000000000000000000000000',NULL,0,NULL,?5,1,1,'observed_success','observe_then_decide',NULL,1,?6,?7,?6)",
                        params![inv_action_ok.to_string(), RUN.to_string(), inv_id.to_string(), attempt_id.to_string(), auth_gen, now.as_i64(), proj_a.to_string()],
                    )?;
                    tx.execute(
                        "INSERT INTO processes(process_id,action_id,process_run_uuid,authority_generation,host_id,pid,pgid,boot_identity,start_identity,identity_backend,owner_uid,cwd_ref,worktree_id,state,last_observed_at_ms)
                         VALUES(?1,?2,?3,?4,'local',?5,?5,NULL,NULL,'procfs',?6,'/tmp',NULL,'live',?7)",
                        params![proc_id, inv_action_ok.to_string(), Uuid::from_u128(0xE2EB_0030).to_string(), auth_gen, i64::from(std::process::id()), i64::from(effective_uid()), now.as_i64()],
                    )?;
                    tx.execute(
                        "UPDATE invocation_attempts SET process_id = ?1 WHERE attempt_id = ?2",
                        params![proc_id, attempt_id.to_string()],
                    )?;
                    Ok(())
                })
                .unwrap();

            fixture.store.shutdown().unwrap();
            (proj_a, pub_fixture_hash)
        }
    })
    .await
    .unwrap();

    let handle = start_daemon(data.path(), rdv.path(), proj_a).await;
    let mut cli = connect_client(&handle, ClientKind::Cli, vec![]).await;
    let mut worker = connect_client(&handle, ClientKind::Worker, vec![]).await;
    let mut harness = connect_client(&handle, ClientKind::Worker, vec!["harness:service"]).await;
    let auth = cli.hello().authority_generation;

    // 1. Alignement de l'invocation, de sa tentative et du processus sur l'époque du daemon démarré
    {
        let db_path = data.path().join("unleash-authority.db");
        let epoch_now = i64::try_from(handle.daemon_epoch().as_u64()).unwrap();
        let auth_str = auth.to_string();
        let inv_str = inv_id.to_string();
        let att_str = attempt_id.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = Connection::open(&db_path).unwrap();
            conn.busy_timeout(Duration::from_secs(5)).unwrap();
            let tx = conn.unchecked_transaction().unwrap();
            tx.execute(
                "UPDATE invocations SET state = 'running' WHERE invocation_id = ?1",
                [&inv_str],
            )
            .unwrap();
            tx.execute(
                "UPDATE invocation_attempts
                    SET state = 'running', authority_generation = ?1, daemon_epoch = ?2
                  WHERE attempt_id = ?3",
                params![auth_str, epoch_now, att_str],
            )
            .unwrap();
            tx.execute(
                "UPDATE processes
                    SET state = 'live', authority_generation = ?1
                  WHERE process_id = 'proc-worker-e2e'",
                [&auth_str],
            )
            .unwrap();
            tx.commit().unwrap();
        })
        .await
        .unwrap();
    }

    // 2. Workflow complet : CreateWorkflowDraft -> ValidateWorkflowDraft -> PublishWorkflowVersion -> SimulateWorkflow
    let wf_draft = DraftId::from_u128(0xE2EB_1001);
    let wf_doc = v11_root_fail_workflow_doc("wf.e2e.fj");
    let wf_text = serde_json::to_string_pretty(&wf_doc).unwrap();

    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(proj_a),
        wf_draft.as_uuid(),
        Revision::INITIAL,
        "CreateWorkflowDraft",
        json!({ "source": { "kind": "text", "text": wf_text } }),
    ))
    .await
    .unwrap();

    let wf_val_id = Uuid::from_u128(0xE2EB_1002);
    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(proj_a),
        wf_val_id,
        Revision::INITIAL,
        "ValidateWorkflowDraft",
        json!({
            "draft_id": wf_draft,
            "draft_revision": 1,
            "catalogue_snapshot_ref": null
        }),
    ))
    .await
    .unwrap();

    let val_resp = cli
        .query(&qry_env(
            &seq,
            Some(proj_a),
            "GetWorkflowValidation",
            json!({ "validation_report_id": wf_val_id }),
        ))
        .await
        .unwrap();
    let wf_digest: Sha256Digest =
        serde_json::from_value(val_resp.result["normalized_digest"].clone()).unwrap();

    let sim_draft_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            wf_draft.as_uuid(),
            Revision::INITIAL,
            "SimulateWorkflow",
            json!({
                "draft_id": wf_draft,
                "validation_report_id": wf_val_id,
                "scenario_name": "draft-sim-fj",
                "seed": 42,
                "max_paths": 8,
                "fixtures": { "facts": { "done": true } }
            }),
        ))
        .await
        .unwrap();
    let sim_id = sim_draft_rcpt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("workflow-simulation:")
        .unwrap()
        .to_owned();
    let sim_proj: WorkflowSimulationProjection = decode_query(
        cli.query(&qry_env(
            &seq,
            Some(proj_a),
            "GetWorkflowSimulation",
            json!({ "simulation_id": sim_id }),
        ))
        .await
        .unwrap(),
    );
    // v11_root_fail_workflow_doc has a root `fail` node; truthful simulation reports Failed.
    assert_eq!(sim_proj.result_status, WorkflowSimulationStatus::Failed);

    let pub_wf_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            wf_draft.as_uuid(),
            Revision::new(1),
            "PublishWorkflowVersion",
            json!({
                "draft_id": wf_draft,
                "draft_revision": 1,
                "validation_report_id": wf_val_id,
                "normalized_digest": wf_digest,
                "workflow_id": "wf.e2e.fj",
                "expected_previous_version": 0
            }),
        ))
        .await
        .unwrap();
    let wf_ver_id = pub_wf_rcpt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("workflow-version:")
        .unwrap()
        .to_owned();

    let wf_list: ListWorkflowsResponse = decode_query(
        cli.query(&qry_env(
            &seq,
            Some(proj_a),
            "ListWorkflows",
            json!({ "visibility": "published", "page_size": 10 }),
        ))
        .await
        .unwrap(),
    );
    assert!(
        wf_list
            .items
            .iter()
            .any(|w| w.workflow_version_id == wf_ver_id)
    );

    let wf_ver: WorkflowVersionProjection = decode_query(
        cli.query(&qry_env(
            &seq,
            Some(proj_a),
            "GetWorkflowVersion",
            json!({ "workflow_version_id": wf_ver_id }),
        ))
        .await
        .unwrap(),
    );
    assert_eq!(wf_ver.workflow_id, "wf.e2e.fj");

    // 3. Cycle complet Run via IPC : AssignMission -> CreateRun -> StartRun -> PauseRun -> ResumeRun -> CancelRun
    let m_ctrl = MissionId::from_u128(0xE2EB_2001);
    let m_ctrl_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            m_ctrl.as_uuid(),
            Revision::INITIAL,
            "AssignMission",
            json!({
                "completion_policy": "mechanical",
                "scopes": { "implementation": { "kind": "project", "revision": 1 } }
            }),
        ))
        .await
        .unwrap();
    let scope_ref: Sha256Digest = m_ctrl_rcpt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("mission-scope:")
        .unwrap()
        .parse()
        .unwrap();

    let run_ctrl = RunId::from_u128(0xE2EB_2002);
    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(proj_a),
        run_ctrl.as_uuid(),
        Revision::INITIAL,
        "CreateRun",
        json!({
            "mission_id": m_ctrl,
            "source": {
                "kind": "workflow_version",
                "id": "workflow.merge-only",
                "version": 1,
                "digest": pub_fixture_hash
            },
            "purpose": "operational",
            "predecessor_run_id": null,
            "selection_reason": "Cycle complet run E2E",
            "scope_ref": scope_ref
        }),
    ))
    .await
    .unwrap();
    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(proj_a),
        run_ctrl.as_uuid(),
        Revision::new(1),
        "StartRun",
        json!({}),
    ))
    .await
    .unwrap();
    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(proj_a),
        run_ctrl.as_uuid(),
        Revision::new(2),
        "PauseRun",
        json!({ "run_id": run_ctrl, "reason": "pause E2E" }),
    ))
    .await
    .unwrap();
    assert_eq!(
        cli.get_run(RequestId::from_u128(seq.next()), proj_a, run_ctrl)
            .await
            .unwrap()
            .state(),
        Some("paused")
    );
    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(proj_a),
        run_ctrl.as_uuid(),
        Revision::new(3),
        "ResumeRun",
        json!({ "run_id": run_ctrl, "reason": "reprise E2E" }),
    ))
    .await
    .unwrap();
    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(proj_a),
        run_ctrl.as_uuid(),
        Revision::new(4),
        "CancelRun",
        json!({ "run_id": run_ctrl, "reason": "annulation E2E" }),
    ))
    .await
    .unwrap();
    assert_eq!(
        cli.get_run(RequestId::from_u128(seq.next()), proj_a, run_ctrl)
            .await
            .unwrap()
            .state(),
        Some("cancelled")
    );

    // 4. Découverte F009 réelle : DeclareWorkIntent -> DiscoverResources -> RecordDiscoveryDecision(create)
    let disc_receipt_id =
        issue_f009_discovery_receipt(&mut cli, auth, &seq, proj_a, "role.e2e.reviewer").await;

    // 5. CreateRoleDraft -> ValidateRole -> PublishRoleVersion -> BindRole (sur RUN)
    let role_draft_id = Uuid::from_u128(0xE2EB_3001);
    let role_cr = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            role_draft_id,
            Revision::INITIAL,
            "CreateRoleDraft",
            json!({
                "role_id": "role.e2e.reviewer",
                "scope_kind": "project",
                "skills": ["skill-v2"],
                "content": "Rôle reviewer E2E",
                "discovery_receipt_id": disc_receipt_id
            }),
        ))
        .await
        .unwrap();
    let role_vr = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            role_draft_id,
            role_cr.new_revision,
            "ValidateRole",
            json!({ "draft_id": role_draft_id.to_string() }),
        ))
        .await
        .unwrap();
    let role_pub = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            role_draft_id,
            role_cr.new_revision,
            "PublishRoleVersion",
            json!({
                "draft_id": role_draft_id.to_string(),
                "evaluation_report_id": role_vr.result_ref.as_deref().unwrap().strip_prefix("evaluation-report:").unwrap(),
                "discovery_receipt_id": disc_receipt_id
            }),
        ))
        .await
        .unwrap();
    assert!(
        role_pub
            .result_ref
            .as_deref()
            .is_some_and(|s| s.starts_with("registry-version:"))
    );
    let role_ver: RegistryVersionProjection = decode_query(
        cli.query(&qry_env(
            &seq,
            Some(proj_a),
            "GetRoleVersion",
            json!({ "role_id": "role.e2e.reviewer", "version": 1 }),
        ))
        .await
        .unwrap(),
    );
    assert_eq!(role_ver.id, "role.e2e.reviewer");

    let bind_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            RUN.as_uuid(),
            Revision::new(2),
            "BindRole",
            json!({
                "run_id": RUN.to_string(),
                "slot_id": "future",
                "role_ref": { "id": "role.fixture", "version": 2, "scope": { "kind": "project", "owner_id": proj_a } },
                "discovery_receipt_id": disc_receipt_id
            }),
        ))
        .await
        .unwrap();
    assert_eq!(bind_rcpt.state, ReceiptState::Completed);
    let binding: RoleBindingProjection = decode_query(
        cli.query(&qry_env(
            &seq,
            Some(proj_a),
            "GetBinding",
            json!({ "run_id": RUN, "slot_id": "future" }),
        ))
        .await
        .unwrap(),
    );
    assert_eq!(binding.state, "bound");

    // 6. Séparation stricte RecordClaim (worker ancré) vs RecordObservation / RecordJudgment (harness:service)
    let snap_id = "snap-e2e-fj-01";
    let snap_sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let exp_sha = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    let claim_payload = json!({
        "schema_version": "unleash.contract-claim.v1",
        "subject": {
            "subject_id": "cand-e2e",
            "subject_revision": 1,
            "scope_id": proj_a.to_string(),
            "scope_revision": 1,
            "snapshot_ref": { "kind": "git_tree", "id": snap_id, "sha256": snap_sha }
        },
        "statement": "Tests workspace verts",
        "proposition": {
            "kind": "observable",
            "predicate_ref": { "id": "process.exit_code", "version": 1 },
            "expectation_ref": { "id": "workspace-tests", "version": 1, "sha256": exp_sha },
            "execution_binding_id": "exec-e2e-1",
            "asserted_value": 0
        },
        "observation_ids": [],
        "run_id": RUN,
        "action_id": inv_action_ok
    });

    // Client humain refusé sur RecordClaim
    assert_eq!(
        expect_remote_err(
            cli.send_command(&cmd_env(
                auth,
                &seq,
                Some(proj_a),
                Uuid::from_u128(0xE2EB_4001),
                Revision::INITIAL,
                "RecordClaim",
                claim_payload.clone(),
            ))
            .await
        )
        .code,
        ErrorCode::CapabilityDenied
    );

    // Worker ancré émet RecordClaim
    let r_claim = worker
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            Uuid::from_u128(0xE2EB_4002),
            Revision::INITIAL,
            "RecordClaim",
            claim_payload.clone(),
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

    // Worker applicatif refusé sur RecordObservation & RecordJudgment
    let obs_bytes = canonicalize_to_vec(&json!({ "exit_code": 0, "ok": true })).unwrap();
    let obs_hash = Sha256Digest::from_bytes(&obs_bytes);
    let obs_map: Map<String, Value> = serde_json::from_slice(&obs_bytes).unwrap();
    assert_eq!(
        expect_remote_err(
            worker
                .send_command(&cmd_env(
                    auth,
                    &seq,
                    Some(proj_a),
                    Uuid::from_u128(0xE2EB_4003),
                    Revision::INITIAL,
                    "RecordObservation",
                    json!({
                        "adapter_id": "cargo-test",
                        "adapter_provenance": "harness.v1",
                        "action_id": inv_action_ok,
                        "run_id": RUN,
                        "snapshot_ref": snap_id,
                        "schema_version": 1,
                        "content_hash": obs_hash,
                        "observed_at_ms": 1_700_000_001_000_i64,
                        "summary": "worker usurpation observation",
                        "payload": obs_map
                    }),
                ))
                .await
        )
        .code,
        ErrorCode::CapabilityDenied
    );

    // Harness service émet RecordObservation puis RecordJudgment (refusant promotion d'un claim en observation)
    let r_obs = harness
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            Uuid::from_u128(0xE2EB_4004),
            Revision::INITIAL,
            "RecordObservation",
            json!({
                "adapter_id": "cargo-test",
                "adapter_provenance": "harness.v1",
                "action_id": inv_action_ok,
                "run_id": RUN,
                "snapshot_ref": snap_id,
                "schema_version": 1,
                "content_hash": obs_hash,
                "observed_at_ms": 1_700_000_001_000_i64,
                "summary": "tests exécutés (exit=0)",
                "payload": obs_map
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

    // Tentative de passer un claim_id dans observation_ids refusée
    assert!(
        harness
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(proj_a),
                Uuid::from_u128(0xE2EB_4005),
                Revision::INITIAL,
                "RecordJudgment",
                json!({
                    "contract_ref": { "kind": "contract", "id": "contract.fixture", "version": "1" },
                    "subject": claim_payload["subject"],
                    "verdict": "satisfied",
                    "observation_ids": [claim_ev_id],
                    "claim_ids": [claim_ev_id],
                    "reason": "anti-promotion claim->observation",
                    "authority_ref": HARNESS_SERVICE_PRINCIPAL,
                    "run_id": RUN
                }),
            ))
            .await
            .is_err()
    );

    let r_judg = harness
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            Uuid::from_u128(0xE2EB_4006),
            Revision::INITIAL,
            "RecordJudgment",
            json!({
                "contract_ref": { "kind": "contract", "id": "contract.fixture", "version": "1" },
                "subject": claim_payload["subject"],
                "verdict": "satisfied",
                "observation_ids": [obs_ev_id],
                "claim_ids": [claim_ev_id],
                "reason": "Corroboration complète harness:service",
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

    for (eid, expected_kind) in [
        (claim_ev_id, "claim"),
        (obs_ev_id, "observation"),
        (judg_ev_id, "judgment"),
    ] {
        let ev: ReadEvidenceResponse = decode_query(
            cli.query(&qry_env(
                &seq,
                Some(proj_a),
                "ReadEvidence",
                json!({ "evidence_id": eid, "offset": 0, "max_bytes": 128 }),
            ))
            .await
            .unwrap(),
        );
        assert_eq!(ev.kind, expected_kind);
    }

    drop((harness, worker, cli));
    handle.shutdown_graceful("parcours F-J ok").await.unwrap();
}

// ============================================================================
// Parcours K–O : Connecteurs / Rapports & Bundles (rédaction) / Git & OutcomeUnknown /
// Backup & ValidateBackup (check_fk=true) & RestoreBackup (ReadOnlyRecovery)
// ============================================================================
#[tokio::test]
async fn e2e_v1_parcours_k_o_connectors_reports_git_unknown_backup_restore() {
    let data = local_test_dir("e2e-ko-dat").unwrap();
    let rdv = local_test_dir("e2e-ko-rdv").unwrap();
    let repo_dir: TempDir = local_test_dir("e2e-ko-git").unwrap();
    let seq = IdSeq::new(0xC000_0001);

    let proj_a = ProjectId::from_u128(0xE2EC_0001);
    let sec_ref_id = Uuid::from_u128(0xE2EC_0101).to_string();
    let acc_agg = Uuid::from_u128(0xE2EC_0201);
    let acc_id = acc_agg.to_string();
    let res_a_id = String::from("res-e2e-ko-a");
    let snap_a_id = String::from("snap-e2e-ko-a");

    // Préparer un vrai dépôt Git local via OwnedChild (RETEX-013)
    run_git_owned(repo_dir.path(), &["init"]);
    run_git_owned(repo_dir.path(), &["config", "user.name", "Unleash E2E"]);
    run_git_owned(
        repo_dir.path(),
        &["config", "user.email", "e2e@unleash.local"],
    );
    std::fs::write(repo_dir.path().join("README.md"), b"init e2e\n").unwrap();
    run_git_owned(repo_dir.path(), &["add", "README.md"]);
    run_git_owned(repo_dir.path(), &["commit", "-m", "initial commit"]);
    let old_oid_hex = run_git_owned(repo_dir.path(), &["rev-parse", "HEAD"]);
    run_git_owned(repo_dir.path(), &["branch", "integration_ok"]);
    run_git_owned(repo_dir.path(), &["branch", "integration_unk"]);
    std::fs::write(repo_dir.path().join("README.md"), b"next e2e\n").unwrap();
    run_git_owned(repo_dir.path(), &["add", "README.md"]);
    run_git_owned(repo_dir.path(), &["commit", "-m", "candidate commit"]);
    let new_oid_hex = run_git_owned(repo_dir.path(), &["rev-parse", "HEAD"]);
    run_git_owned(repo_dir.path(), &["reset", "--hard", &old_oid_hex]);

    let cand_ok_uuid = Uuid::from_u128(0xE2EC_0301);
    let cand_unk_uuid = Uuid::from_u128(0xE2EC_0302);
    let repo_root_str = repo_dir
        .path()
        .canonicalize()
        .unwrap()
        .display()
        .to_string();

    {
        let data_path = data.path().to_path_buf();
        let old_oid_c = old_oid_hex.clone();
        let new_oid_c = new_oid_hex.clone();
        let repo_root_c = repo_root_str.clone();
        let sec_ref_c = sec_ref_id.clone();
        let acc_c = acc_id.clone();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(store_config(&data_path)).unwrap();
            store.initialize_daemon_principals().unwrap();
            let actor = format!("uid:{}", effective_uid());
            store.register_principal(&actor, "user", &actor).unwrap();
            let old_obj = serde_json::to_string(
                &GitObjectId::parse(GitObjectFormat::Sha1, &old_oid_c).unwrap(),
            )
            .unwrap();
            let new_obj = serde_json::to_string(
                &GitObjectId::parse(GitObjectFormat::Sha1, &new_oid_c).unwrap(),
            )
            .unwrap();
            let prof_digest = Sha256Digest::from_bytes(b"git-profile-e2e").as_prefixed_str();

            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let ts = now.as_i64();
                    tx.execute(
                        "INSERT INTO projects(project_id,name,weight,state,repositories_json,revision,created_at_ms)
                         VALUES(?1,'Projet E2E K-O',1,'active',?2,1,?3)",
                        params![
                            proj_a.to_string(),
                            json!([{"repo_id": "repo-main", "root_path": repo_root_c}]).to_string(),
                            ts,
                        ],
                    )?;
                    tx.execute(
                        "INSERT INTO secret_references(secret_ref_id,opaque_secret_ref,namespace,purpose,secret_kind,target_kind,target_id,scope_kind,scope_id,backend_kind,status,revision,created_at_ms,updated_at_ms)
                         VALUES(?1,'keychain://ovpt/e2e/notion','connectors','connector_auth','api_token','connector',?2,'user','default','local_keyring','active',1,?3,?3)",
                        params![sec_ref_c, acc_c, ts],
                    )?;
                    for (cid, ref_name) in [
                        (cand_ok_uuid, "refs/heads/integration_ok"),
                        (cand_unk_uuid, "refs/heads/integration_unk"),
                    ] {
                        tx.execute(
                            "INSERT INTO integration_candidates(candidate_id,project_id,project_revision,revision,repo_id,repository_root_path,target_ref,git_profile_digest,old_oid_json,source_oid_json,new_oid_json)
                             VALUES(?1,?2,1,0,'repo-main',?3,?4,?5,?6,?6,?7)",
                            params![
                                cid.to_string(),
                                proj_a.to_string(),
                                repo_root_c,
                                ref_name,
                                prof_digest,
                                old_obj,
                                new_obj,
                            ],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }

    let notion_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let notion_port = notion_listener.local_addr().unwrap().port();
    let notion_task = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = notion_listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0_u8; 2048];
                let _ = stream.read(&mut buf).await;
                let body = serde_json::to_vec(&json!({
                    "object": "user",
                    "id": "bot-e2e-notion",
                    "type": "bot",
                    "bot": { "workspace_id": "ws-e2e", "workspace_name": "Workspace E2E" },
                    "scopes": ["read_content"]
                }))
                .unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.write_all(&body).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    let e2e_keyring = Arc::new(LocalSecureKeyring::new());
    e2e_keyring
        .store(
            &SecretRef::new("keychain://ovpt/e2e/notion").unwrap(),
            SecretString::new("tok-e2e-notion".into()),
        )
        .unwrap();

    std::fs::set_permissions(rdv.path(), PermissionsExt::from_mode(0o700)).unwrap();
    let connector_runtime = Arc::new(ConnectorRuntimeConfig {
        official_google: Some(ConnectorOAuthClientConfig {
            client_id: "ovpt-e2e-google-client".to_owned(),
            public_client_credential: None,
            authorization_endpoint: "http://127.0.0.1:9/google/oauth2/v2/auth".to_owned(),
            token_endpoint: "http://127.0.0.1:9/google/token".to_owned(),
            jwks_endpoint: Some("http://127.0.0.1:9/jwks".to_owned()),
            static_jwks: None,
            userinfo_endpoint: Some("http://127.0.0.1:9/google/userinfo".to_owned()),
            api_base_url: "http://127.0.0.1:9/drive/v3".to_owned(),
            expected_issuer: None,
            security_policy: EndpointSecurityPolicy::LoopbackHttpForTest,
            timeouts: HttpTimeouts::default(),
        }),
        notion: NotionConnectorEndpointConfig {
            api_base_url: format!("http://127.0.0.1:{notion_port}/notion/v1"),
            notion_version: "2022-06-28".to_owned(),
            security_policy: EndpointSecurityPolicy::LoopbackHttpForTest,
            timeouts: HttpTimeouts::default(),
        },
        ..ConnectorRuntimeConfig::default()
    });
    let cfg = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        auth_verifier: Arc::new(AcceptanceAuthVerifier {
            scoped_project: proj_a,
        }),
        provider_keyring: Arc::clone(&e2e_keyring) as Arc<dyn KeyringPort>,
        connector_runtime: Arc::clone(&connector_runtime),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg).await.unwrap() else {
        panic!("Le daemon doit démarrer en mode Started");
    };
    let mut cli = connect_client(&handle, ClientKind::Cli, vec![]).await;
    let auth = cli.hello().authority_generation;

    // 1. ConnectAccount PKCE S256
    let pkce_agg = Uuid::from_u128(0xE2EC_0401);
    cli.send_command(&cmd_env(
        auth,
        &seq,
        None,
        pkce_agg,
        Revision::INITIAL,
        "ConnectAccount",
        json!({
            "provider": "google_drive",
            "client_profile": "ovpt_official",
            "requested_scopes": ["drive.readonly"],
            "pkce": true
        }),
    ))
    .await
    .unwrap();
    let conn_pkce_id = format!("conn-{pkce_agg}");
    let pkce_proj: AccountConnectionProjection = decode_query(
        cli.query(&qry_env(
            &seq,
            None,
            "GetAccountConnection",
            json!({ "connection_id": conn_pkce_id }),
        ))
        .await
        .unwrap(),
    );
    assert_eq!(pkce_proj.state, AccountConnectionState::UserActionRequired);
    let consent_url = pkce_proj.consent_url.as_deref().unwrap();
    assert!(consent_url.contains("client_id=ovpt-e2e-google-client"));
    assert!(consent_url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A"));
    assert!(!consent_url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A0%2F"));
    assert!(consent_url.contains("code_challenge_method=S256"));
    assert!(!consent_url.contains("code_verifier"));

    // 2. ConnectAccount via secret_ref actif + AssignResource + AssignDocumentScope + DisconnectAccount cascade
    cli.send_command(&cmd_env(
        auth,
        &seq,
        None,
        acc_agg,
        Revision::INITIAL,
        "ConnectAccount",
        json!({
            "provider": "notion",
            "auth_mode": "secret_ref",
            "secret_ref_id": sec_ref_id,
            "requested_scopes": ["read_content"]
        }),
    ))
    .await
    .unwrap();
    let acc_proj: ConnectorAccountProjection = decode_query(
        cli.query(&qry_env(
            &seq,
            None,
            "GetConnectorAccount",
            json!({ "connector_account_id": acc_id }),
        ))
        .await
        .unwrap(),
    );
    assert_eq!(acc_proj.status, ConnectorAccountState::Active);
    assert_eq!(acc_proj.provider, ConnectorProviderKind::Notion);

    drop(cli);
    handle
        .shutdown_graceful("seed connector resource")
        .await
        .unwrap();
    {
        let data_path = data.path().to_path_buf();
        let acc_c = acc_id.clone();
        let res_c = res_a_id.clone();
        let snap_c = snap_a_id.clone();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(store_config(&data_path)).unwrap();
            let doc_bytes = b"# Spec E2E K-O\nContenu documentaire verifie";
            let doc_hash =
                seed_cas_live_object(&store, doc_bytes, "text/markdown", &proj_a.to_string());
            let doc_len = i64::try_from(doc_bytes.len()).unwrap();
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let ts = now.as_i64();
                    tx.execute(
                        "INSERT INTO connector_resources(resource_id,connector_account_id,provider_kind,resource_kind,provider_object_id,container_id,title,mime_type,parent_refs_json,capabilities_json,access_state,permissions_observed_at_ms,updated_at_ms)
                         VALUES(?1,?2,'notion','page',?3,'ws-e2e','Spec E2E K-O','text/markdown','[]','[\"preview\"]','accessible',?4,?4)",
                        params![res_c, acc_c, format!("ext-{res_c}"), ts],
                    )?;
                    tx.execute(
                        "INSERT INTO connector_resource_snapshots(snapshot_id,resource_id,connector_account_id,auth_generation,revision_ref,content_hash,extraction_version,capture_consistency,byte_count,observed_at_ms)
                         VALUES(?1,?2,?3,1,'rev-0',?4,'md.v1','immutable_version_coherent',?5,?6)",
                        params![snap_c, res_c, acc_c, doc_hash.as_prefixed_str(), doc_len, ts],
                    )?;
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }

    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        auth_verifier: Arc::new(AcceptanceAuthVerifier {
            scoped_project: proj_a,
        }),
        provider_keyring: e2e_keyring,
        connector_runtime,
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("Le daemon doit démarrer en mode Started");
    };
    notion_task.abort();
    let mut cli = connect_client(&handle, ClientKind::Cli, vec![]).await;
    let auth = cli.hello().authority_generation;

    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(proj_a),
        Uuid::from_u128(0xE2EC_0410),
        Revision::INITIAL,
        "AssignResource",
        json!({
            "connector_account_id": acc_id,
            "resource_id": res_a_id,
            "owner_type": "project",
            "owner_id": proj_a,
            "access_mode": "read_only",
            "revision_policy": "latest_at_activation"
        }),
    ))
    .await
    .unwrap();
    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(proj_a),
        Uuid::from_u128(0xE2EC_0411),
        Revision::INITIAL,
        "AssignDocumentScope",
        json!({
            "connector_account_id": acc_id,
            "root": "/Specs",
            "access_mode": "read_only"
        }),
    ))
    .await
    .unwrap();

    let browsed: BrowseResourcesResponse = decode_query(
        cli.query(&qry_env(
            &seq,
            Some(proj_a),
            "BrowseResources",
            json!({ "connector_account_id": acc_id }),
        ))
        .await
        .unwrap(),
    );
    assert_eq!(browsed.items.len(), 1);
    let preview: PreviewResourceResponse = decode_query(
        cli.query(&qry_env(
            &seq,
            Some(proj_a),
            "PreviewResource",
            json!({ "resource_id": res_a_id, "max_bytes": 14 }),
        ))
        .await
        .unwrap(),
    );
    assert!(preview.truncated);

    // DisconnectAccount cascade atomique -> lectures bloquées
    cli.send_command(&cmd_env(
        auth,
        &seq,
        None,
        acc_agg,
        Revision::new(1),
        "DisconnectAccount",
        json!({
            "connector_account_id": acc_id,
            "revocation": "local_and_remote",
            "reason": "fin mandat E2E"
        }),
    ))
    .await
    .unwrap();
    assert_eq!(
        expect_remote_err(
            cli.query(&qry_env(
                &seq,
                None,
                "BrowseResources",
                json!({ "connector_account_id": acc_id }),
            ))
            .await
        )
        .code,
        ErrorCode::CapabilityDenied
    );

    // 3. CreateRoleDraft (avec secrets canaris) -> ExportReport & ExportBundle -> rédaction vérifiée
    let disc_id =
        issue_f009_discovery_receipt(&mut cli, auth, &seq, proj_a, "role.e2e.bundle").await;
    let role_draft = Uuid::from_u128(0xE2EC_0501);
    let role_cr = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            role_draft,
            Revision::INITIAL,
            "CreateRoleDraft",
            json!({
                "role_id": "role.e2e.bundle",
                "scope_kind": "project",
                "content": serde_json::to_string(&json!({
                    "title": "Rôle avec secrets canaris à rédiger",
                    "instructions_markdown": "https://tokcanary@vault.invalid/x access_token=canary_tok_ko",
                    "contract": {},
                    "permissions": [],
                    "dependencies": [],
                    "metadata": {
                        "api_key": "sk-live-canary-ko-999",
                        "pem": "-----BEGIN PRIVATE KEY-----\nMIIBVQIBADANBgkqhkiG9w0BAQEFAASCAT8=\n-----END PRIVATE KEY-----",
                        "discovery_receipt_id": disc_id
                    }
                })).unwrap()
            }),
        ))
        .await
        .unwrap();
    let role_vr = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            role_draft,
            role_cr.new_revision,
            "ValidateRole",
            json!({ "draft_id": role_draft.to_string() }),
        ))
        .await
        .unwrap();
    let role_pub = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            role_draft,
            role_cr.new_revision,
            "PublishRoleVersion",
            json!({
                "draft_id": role_draft.to_string(),
                "evaluation_report_id": role_vr.result_ref.as_deref().unwrap().strip_prefix("evaluation-report:").unwrap(),
                "discovery_receipt_id": disc_id
            }),
        ))
        .await
        .unwrap();
    let pub_role_ver = role_pub
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("registry-version:")
        .unwrap()
        .to_owned();

    let rep_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            Uuid::from_u128(0xE2EC_0510),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({
                "subject": { "kind": "project", "id": proj_a },
                "boundary": "current_transactional_snapshot",
                "format": "json",
                "sections": ["outcome", "deliverables", "evidence"]
            }),
        ))
        .await
        .unwrap();
    let rep_id = rep_rcpt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .to_owned();
    let exp_rep = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            Uuid::from_u128(0xE2EC_0511),
            Revision::INITIAL,
            "ExportReport",
            json!({ "report_id": rep_id, "format": "markdown", "include_evidence_refs": true }),
        ))
        .await
        .unwrap();
    assert_eq!(exp_rep.state, ReceiptState::Completed);

    let exp_bundle = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            Uuid::from_u128(0xE2EC_0512),
            Revision::INITIAL,
            "ExportBundle",
            json!({
                "target_ref": { "kind": "role", "id": pub_role_ver },
                "format": "json",
                "include_dependencies": true
            }),
        ))
        .await
        .unwrap();
    let bundle_hash: Sha256Digest = exp_bundle
        .result_ref
        .as_deref()
        .unwrap()
        .split(':')
        .skip(2)
        .collect::<Vec<_>>()
        .join(":")
        .parse()
        .unwrap();

    // 4. Git Integration : PublishIntegration succès + OutcomeUnknown sur lockfile
    let pub_git = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            cand_ok_uuid,
            Revision::INITIAL,
            "PublishIntegration",
            json!({
                "target_ref": "refs/heads/integration_ok",
                "candidate_id": cand_ok_uuid.to_string(),
                "candidate_revision": 0,
                "repo_id": "repo-main"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(pub_git.state, ReceiptState::Completed);
    let gi_ok: GetIntegrationResponse = decode_query(
        cli.query(&qry_env(
            &seq,
            Some(proj_a),
            "GetIntegration",
            json!({ "candidate_id": cand_ok_uuid.to_string() }),
        ))
        .await
        .unwrap(),
    );
    assert_eq!(gi_ok.state, "published");
    assert_eq!(
        run_git_owned(repo_dir.path(), &["rev-parse", "refs/heads/integration_ok"]),
        new_oid_hex
    );

    let unk_lock = repo_dir.path().join(".git/refs/heads/integration_unk.lock");
    std::fs::write(&unk_lock, b"lock-e2e\n").unwrap();
    let err_unk = expect_remote_err(
        cli.send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            cand_unk_uuid,
            Revision::INITIAL,
            "PublishIntegration",
            json!({
                "target_ref": "refs/heads/integration_unk",
                "candidate_id": cand_unk_uuid.to_string()
            }),
        ))
        .await,
    );
    let _ = std::fs::remove_file(&unk_lock);
    assert_eq!(err_unk.code, ErrorCode::OutcomeUnknown);
    assert_eq!(err_unk.reason_code, Some(ReasonCode::GitOutcomeUnknown));
    let gi_unk: GetIntegrationResponse = decode_query(
        cli.query(&qry_env(
            &seq,
            Some(proj_a),
            "GetIntegration",
            json!({ "candidate_id": cand_unk_uuid.to_string() }),
        ))
        .await
        .unwrap(),
    );
    assert_eq!(gi_unk.state, "outcome_unknown");

    // 5. Backup & ValidateBackup (check_fk=true) & RestoreBackup (CapsuleCoverage::Complete + ReadOnlyRecovery)
    let backup_id = BackupId::from_u128(0xE2EC_0601);
    let bkp_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            None,
            backup_id.as_uuid(),
            Revision::INITIAL,
            "RequestBackup",
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(bkp_rcpt.state, ReceiptState::Accepted);

    let manifest_digest_str = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let res = cli
                .query(&qry_env(
                    &seq,
                    None,
                    "GetBackupManifest",
                    json!({ "backup_id": backup_id }),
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

    let val_bkp = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            None,
            backup_id.as_uuid(),
            Revision::INITIAL,
            "ValidateBackup",
            json!({
                "backup_id": backup_id,
                "expected_manifest_digest": manifest_digest
            }),
        ))
        .await
        .unwrap();
    assert_eq!(val_bkp.state, ReceiptState::Completed);

    let restore_cmd = cmd_env(
        auth,
        &seq,
        None,
        backup_id.as_uuid(),
        Revision::INITIAL,
        "RestoreBackup",
        json!({
            "backup_id": backup_id,
            "expected_manifest_digest": manifest_digest,
            "confirm_exclusive_recovery": true,
            "reason": "Validation bascule ReadOnlyRecovery E2E"
        }),
    );
    let restore_rcpt = cli.send_command(&restore_cmd).await.unwrap();
    assert_eq!(restore_rcpt.state, ReceiptState::Accepted);

    let status_after = cli
        .query(&qry_env(&seq, None, "GetDaemonStatus", json!({})))
        .await
        .unwrap();
    let mode_after: DaemonMode =
        serde_json::from_value(status_after.result["mode"].clone()).unwrap();
    assert_eq!(mode_after, DaemonMode::ReadOnlyRecovery);

    drop(cli);
    handle.shutdown_graceful("parcours K-O ok").await.unwrap();

    // Vérification post-arrêt du contenu exporté rédigé et de CapsuleCoverage::Complete sur la base restaurée
    let target_root = data
        .path()
        .join("restored")
        .join(restore_cmd.command_id.to_string());
    let data_root_ro = data.path().to_path_buf();
    let (bundle_text, restored_cov, restored_auth) = tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(store_config(&data_root_ro)).unwrap();
        let bytes = store.read_verified_object_bytes(bundle_hash).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        store.shutdown().unwrap();

        let restored = UnleashStore::open(StoreConfig::new(&target_root)).unwrap();
        let new_auth = restored.active_authority_generation().unwrap();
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
        (text, cov, new_auth)
    })
    .await
    .unwrap();

    for canary in [
        "sk-live-canary-ko-999",
        "canary_tok_ko",
        "tokcanary",
        "MIIBVQIBADANBgkqhkiG9w0BAQEFAASCAT8=",
    ] {
        assert!(
            !bundle_text.contains(canary),
            "Secret {canary} exposé dans ExportBundle : {bundle_text}"
        );
    }
    assert!(bundle_text.contains("[REDACTED]"));
    assert_eq!(restored_cov, "complete");
    assert_ne!(restored_auth, auth);
}

async fn fetch_events_window(
    cli: &mut UnleashClient,
    seq: &IdSeq,
    project_filter: Option<ProjectId>,
    after_seq: Option<Sequence>,
    before_seq: Sequence,
) -> Vec<(u64, Uuid, String, Option<ProjectId>)> {
    let mut cursor_opt: Option<String> = None;
    let mut collected = Vec::new();
    loop {
        let mut payload = json!({
            "before_sequence": before_seq,
            "page_size": 200
        });
        if let Some(after) = after_seq {
            payload["after_sequence"] = json!(after);
        }
        if let Some(ref cur) = cursor_opt {
            payload["opaque_cursor"] = json!(cur);
        }
        let resp: SearchEventsResponse = decode_query(
            cli.query(&qry_env(seq, project_filter, "SearchEvents", payload))
                .await
                .unwrap(),
        );
        collected.extend(resp.items);
        match resp.next_cursor {
            Some(next) => cursor_opt = Some(next),
            None => break,
        }
    }
    collected.sort_by_key(|ev| ev.sequence.as_u64());
    collected
        .into_iter()
        .map(|ev| {
            (
                ev.sequence.as_u64(),
                ev.event_id,
                ev.event_type,
                ev.project_id,
            )
        })
        .collect()
}

// ============================================================================
// Parcours Q-20 & Parité 204/204 :
// ClientUploadSegment (via unleash-client) -> ImportAutomationData -> ValidateAutomationData ->
// EvaluateAutomationDraft -> PublishAutomationVersion (model_policy=forbidden) +
// GetClientCapabilities 204/204 + SubscribeEvents
// ============================================================================
#[tokio::test]
async fn e2e_v1_parcours_q20_client_upload_segment_and_parity_204() {
    let data = local_test_dir("e2e-q20-dat").unwrap();
    let rdv = local_test_dir("e2e-q20-rdv").unwrap();
    let seq = IdSeq::new(0xD000_0001);
    let pid = ProjectId::from_u128(0xE2ED_0001);

    let handle = start_daemon(data.path(), rdv.path(), pid).await;
    let client_cfg = ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "e2e-q20",
    );
    let mut cli = UnleashClient::connect(client_cfg.clone()).await.unwrap();
    let auth = cli.hello().authority_generation;

    // 1. Parité 204/204 via GetClientCapabilities
    let caps_resp = cli
        .query(&qry_env(&seq, None, "GetClientCapabilities", json!({})))
        .await
        .unwrap();
    let caps: GetClientCapabilitiesResponse =
        from_json_str_strict(&serde_json::to_string(&caps_resp.result).unwrap()).unwrap();
    assert_eq!(caps.protocol_version, "unleash.ipc.v2");
    assert_eq!(caps.catalog_revision, "R7");
    assert_eq!(caps.supported_operations.len(), 204);

    // Création du projet autorisé (`pid`) et d'un projet hors périmètre (`pid_other`)
    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(pid),
        pid.as_uuid(),
        Revision::INITIAL,
        "CreateProject",
        json!({ "name": "Projet E2E Q-20", "weight": 1 }),
    ))
    .await
    .unwrap();
    let pid_other = ProjectId::from_u128(0xE2ED_FFFF);
    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(pid_other),
        pid_other.as_uuid(),
        Revision::INITIAL,
        "CreateProject",
        json!({ "name": "Projet Hors Périmètre Q-20", "weight": 1 }),
    ))
    .await
    .unwrap();

    // 2. Abonnement SubscribeEvents réel scopé (`scope:a`, sans filtre client `project_id`) :
    //    draine activement le flux et enregistre chaque événement + le curseur exact.
    let scoped_cfg = ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Tui,
        "e2e-q20-scoped",
    )
    .with_capabilities(vec![String::from("scope:a")]);
    let mut sub = EventStreamReader::subscribe(
        &scoped_cfg,
        &SubscribeEventsRequest {
            stream_id: cli.hello().stream_id,
            after_sequence: Sequence::new(0),
            project_id: None,
            aggregate_id: None,
            batch_limit: 64,
        },
    )
    .await
    .unwrap();
    let sub_task = tokio::spawn(async move {
        let mut observed_events: Vec<(u64, Uuid, String, Option<ProjectId>)> = Vec::new();
        let mut last_seq = 0_u64;
        let mut last_cursor: Option<EventCursor> = None;
        let mut seen_validated = false;
        while !seen_validated {
            let frame = sub
                .next_frame()
                .await
                .map_err(|err| {
                    format!(
                        "Erreur SubscribeEvents ({err}); observed={}, last_seq={last_seq}",
                        observed_events.len()
                    )
                })?
                .ok_or_else(|| {
                    format!(
                        "Flux SubscribeEvents fermé avant AutomationDataValidated; observed={}, last_seq={last_seq}",
                        observed_events.len()
                    )
                })?;
            if let SubscribeEventsFrame::Events { events, cursor } = frame {
                for ev in events {
                    let s = ev.sequence.as_u64();
                    if s <= last_seq {
                        return Err(format!(
                            "Séquence SubscribeEvents non monotone: {s} <= {last_seq}"
                        ));
                    }
                    last_seq = s;
                    if ev.event_type == "AutomationDataValidated" {
                        seen_validated = true;
                    }
                    observed_events.push((s, ev.event_id, ev.event_type, ev.project_id));
                }
                last_cursor = Some(cursor);
            }
        }
        drop(sub);
        let cursor = last_cursor
            .ok_or_else(|| String::from("Aucun EventCursor reçu avec AutomationDataValidated"))?;
        Ok::<(Vec<(u64, Uuid, String, Option<ProjectId>)>, EventCursor), String>((
            observed_events,
            cursor,
        ))
    });

    // 3. Transfert réel ClientUploadSegment multi-segments (> 1 MiB, <= 10 MiB, <= 10_000 lignes)
    let mut csv_buf = String::from("id,label,amount\n");
    let pad = "x".repeat(240);
    for row in 1..=5_000_u32 {
        let _ = writeln!(csv_buf, "{row},row-{row}-{pad},{}", row * 10);
    }
    let csv_bytes = csv_buf.into_bytes();
    assert!(
        csv_bytes.len() > usize::try_from(cli.hello().suggested_segment_bytes).unwrap(),
        "Le CSV de test doit déclencher au moins 2 segments ClientUploadSegment"
    );
    let csv_len = u64::try_from(csv_bytes.len()).unwrap();
    let csv_sha = Sha256Digest::from_bytes(&csv_bytes);

    let mut queue = CommandCorrelationQueue::in_memory();
    let import_cid = CommandId::from_u128(0xE2ED_1001);
    let import_env = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(seq.next()),
        command_id: import_cid,
        authority_generation: auth,
        actor_ref: None,
        project_id: Some(pid),
        aggregate_id: Uuid::from_u128(0xE2ED_1001),
        expected_revision: Revision::INITIAL,
        command_type: "ImportAutomationData".to_owned(),
        payload: serde_json::from_value(json!({
            "source": {
                "kind": "client_upload",
                "byte_length": csv_len,
                "sha256": csv_sha
            },
            "parser_profile": "rfc4180",
            "max_rows": 10_000
        }))
        .unwrap(),
    };
    queue.enqueue(import_env.clone(), 1_000).unwrap();
    let (summary, import_rcpt) = cli
        .upload_and_submit(
            &mut queue,
            import_cid,
            RequestId::from_u128(seq.next()),
            &csv_bytes,
            1_001,
        )
        .await
        .unwrap();
    assert!(summary.total_segments >= 2);
    assert_eq!(summary.byte_length, csv_len);
    assert_eq!(summary.sha256, csv_sha);
    assert_eq!(import_rcpt.state, ReceiptState::Completed);

    let dr_id = import_rcpt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("automation-data:")
        .unwrap()
        .to_owned();
    let dr_proj: AutomationDataRevisionProjection = decode_query(
        cli.query(&qry_env(
            &seq,
            Some(pid),
            "GetAutomationDataRevision",
            json!({ "data_revision_id": dr_id }),
        ))
        .await
        .unwrap(),
    );
    assert_eq!(dr_proj.row_count, 5_000);
    assert_eq!(dr_proj.content_hash, csv_sha);

    // Rejeu idempotent après upload_and_submit (nouvelle file locale, segments réémis + même command_id)
    let mut replay_queue = CommandCorrelationQueue::in_memory();
    let mut import_replay_env = import_env;
    import_replay_env.request_id = RequestId::from_u128(seq.next());
    replay_queue.enqueue(import_replay_env, 1_002).unwrap();
    let (_replay_summary, replay_rcpt) = cli
        .upload_and_submit(
            &mut replay_queue,
            import_cid,
            RequestId::from_u128(seq.next()),
            &csv_bytes,
            1_002,
        )
        .await
        .unwrap();
    assert_eq!(replay_rcpt.receipt_id, import_rcpt.receipt_id);

    // 4. Rejets négatifs ClientUploadSegment :
    // 4a) > 10 MiB côté client avant I/O
    let oversized = vec![b'a'; usize::try_from(MAX_CLIENT_UPLOAD_BYTES).unwrap() + 1];
    let oversized_err = cli
        .upload_and_submit(
            &mut queue,
            CommandId::from_u128(0xE2ED_1002),
            RequestId::from_u128(seq.next()),
            &oversized,
            1_003,
        )
        .await
        .unwrap_err();
    assert!(matches!(oversized_err, ClientError::UploadTooLarge { .. }));

    // 4b) SHA-256 divergent multi-segments via upload_and_submit -> InvalidArgument / CLIENT_UPLOAD_MISMATCH
    let bad_sha_cid = CommandId::from_u128(0xE2ED_1003);
    let sample_csv = b"id,label,amount\n1,A,10\n";
    let bad_sha_env = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(seq.next()),
        command_id: bad_sha_cid,
        authority_generation: auth,
        actor_ref: None,
        project_id: Some(pid),
        aggregate_id: Uuid::from_u128(0xE2ED_1003),
        expected_revision: Revision::INITIAL,
        command_type: "ImportAutomationData".to_owned(),
        payload: serde_json::from_value(json!({
            "source": {
                "kind": "client_upload",
                "byte_length": csv_len,
                "sha256": Sha256Digest::from_bytes(b"different-content")
            }
        }))
        .unwrap(),
    };
    queue.enqueue(bad_sha_env, 1_004).unwrap();
    let bad_sha_err = expect_remote_err(
        cli.upload_and_submit(
            &mut queue,
            bad_sha_cid,
            RequestId::from_u128(seq.next()),
            &csv_bytes,
            1_005,
        )
        .await,
    );
    assert_eq!(bad_sha_err.code, ErrorCode::InvalidArgument);
    assert_eq!(
        bad_sha_err.reason_code,
        Some(ReasonCode::ClientUploadMismatch)
    );

    // 4c) E3 : autre command_id et réutilisation d'un objet CAS `automation_data_revision` -> InvalidArgument / CLIENT_UPLOAD_MISMATCH
    let upload_only_cid = CommandId::from_u128(0xE2ED_1004);
    let other_cid = CommandId::from_u128(0xE2ED_1005);
    let seg_a = ClientUploadSegment::from_bytes(upload_only_cid, 0, 1, 0, sample_csv).unwrap();
    cli.connection_mut()
        .send_json_frame(&seg_a, "ClientUploadSegment")
        .await
        .unwrap();
    let other_cmd_err = expect_remote_err(
        cli.send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(seq.next()),
            command_id: other_cid,
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(pid),
            aggregate_id: Uuid::from_u128(0xE2ED_1005),
            expected_revision: Revision::INITIAL,
            command_type: "ImportAutomationData".to_owned(),
            payload: serde_json::from_value(json!({
                "source": {
                    "kind": "client_upload",
                    "byte_length": sample_csv.len(),
                    "sha256": Sha256Digest::from_bytes(sample_csv)
                }
            }))
            .unwrap(),
        })
        .await,
    );
    assert_eq!(other_cmd_err.code, ErrorCode::InvalidArgument);
    assert_eq!(
        other_cmd_err.reason_code,
        Some(ReasonCode::ClientUploadMismatch)
    );
    let cas_hijack_err = expect_remote_err(
        cli.send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            Uuid::from_u128(0xE2ED_1055),
            Revision::INITIAL,
            "ImportAutomationData",
            json!({
                "source": {
                    "kind": "client_upload",
                    "byte_length": csv_len,
                    "sha256": csv_sha
                }
            }),
        ))
        .await,
    );
    assert_eq!(cas_hijack_err.code, ErrorCode::InvalidArgument);
    assert_eq!(
        cas_hijack_err.reason_code,
        Some(ReasonCode::ClientUploadMismatch)
    );

    // 4d) Upload incomplet (segment 0/2 seul) suivi de ImportAutomationData pour le même command_id -> CLIENT_UPLOAD_MISMATCH
    // Reconnecter cli pour libérer le slot unique laissé ouvert par upload_only_cid en 4c (MAX_ACTIVE_UPLOADS = 1).
    cli.reconnect().await.unwrap();
    let incomplete_cid = CommandId::from_u128(0xE2ED_1006);
    let seg_inc = ClientUploadSegment::from_bytes(incomplete_cid, 0, 2, 0, b"id,label\n").unwrap();
    cli.connection_mut()
        .send_json_frame(&seg_inc, "ClientUploadSegment")
        .await
        .unwrap();
    let inc_err = expect_remote_err(
        cli.send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(seq.next()),
            command_id: incomplete_cid,
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(pid),
            aggregate_id: Uuid::from_u128(0xE2ED_1006),
            expected_revision: Revision::INITIAL,
            command_type: "ImportAutomationData".to_owned(),
            payload: serde_json::from_value(json!({
                "source": {
                    "kind": "client_upload",
                    "byte_length": 9,
                    "sha256": Sha256Digest::from_bytes(b"id,label\n")
                }
            }))
            .unwrap(),
        })
        .await,
    );
    assert_eq!(inc_err.code, ErrorCode::InvalidArgument);
    assert_eq!(inc_err.reason_code, Some(ReasonCode::ClientUploadMismatch));

    // 4e) Désordre de segment et trou d'offset -> IpcError + fermeture propre de connexion (zéro désync)
    let mut bad_order_cli = UnleashClient::connect(client_cfg.clone()).await.unwrap();
    let ooo_cid = CommandId::from_u128(0xE2ED_1007);
    let ooo_seg = ClientUploadSegment::from_bytes(ooo_cid, 1, 2, 0, b"a").unwrap();
    bad_order_cli
        .connection_mut()
        .send_json_frame(&ooo_seg, "ClientUploadSegment")
        .await
        .unwrap();
    let ooo_err = expect_remote_err(
        bad_order_cli
            .connection_mut()
            .read_json_response::<QueryResponse>("IpcError")
            .await,
    );
    assert_eq!(ooo_err.code, ErrorCode::InvalidArgument);
    assert_eq!(ooo_err.reason_code, Some(ReasonCode::ClientUploadMismatch));
    assert!(
        matches!(
            bad_order_cli
                .connection_mut()
                .read_json_response::<QueryResponse>("EOF")
                .await,
            Err(ClientError::Disconnected { .. })
        ),
        "Le daemon doit fermer la connexion après rejet d'un segment hors ordre"
    );

    let mut gap_cli = UnleashClient::connect(client_cfg.clone()).await.unwrap();
    let gap_cid = CommandId::from_u128(0xE2ED_1008);
    let g0 = ClientUploadSegment::from_bytes(gap_cid, 0, 2, 0, b"ab").unwrap();
    let g1 = ClientUploadSegment::from_bytes(gap_cid, 1, 2, 42, b"cd").unwrap();
    gap_cli
        .connection_mut()
        .send_json_frame(&g0, "ClientUploadSegment")
        .await
        .unwrap();
    gap_cli
        .connection_mut()
        .send_json_frame(&g1, "ClientUploadSegment")
        .await
        .unwrap();
    let gap_err = expect_remote_err(
        gap_cli
            .connection_mut()
            .read_json_response::<QueryResponse>("IpcError")
            .await,
    );
    assert_eq!(gap_err.code, ErrorCode::InvalidArgument);
    assert_eq!(gap_err.reason_code, Some(ReasonCode::ClientUploadMismatch));
    assert!(matches!(
        gap_cli
            .connection_mut()
            .read_json_response::<QueryResponse>("EOF")
            .await,
        Err(ClientError::Disconnected { .. })
    ));

    // 4f) MAX_ACTIVE_UPLOADS_PER_CONNECTION = 1 + zéro désync via UnleashClient::upload_and_submit
    cli.reconnect().await.unwrap();
    let open_cid = CommandId::from_u128(0xE2ED_1009);
    let open_seg0 = ClientUploadSegment::from_bytes(open_cid, 0, 2, 0, b"id,label\n").unwrap();
    cli.connection_mut()
        .send_json_frame(&open_seg0, "ClientUploadSegment")
        .await
        .unwrap();

    let blocked_cid = CommandId::from_u128(0xE2ED_100A);
    let mut blocked_q = CommandCorrelationQueue::in_memory();
    blocked_q
        .enqueue(
            CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(seq.next()),
                command_id: blocked_cid,
                authority_generation: auth,
                actor_ref: None,
                project_id: Some(pid),
                aggregate_id: Uuid::from_u128(0xE2ED_100A),
                expected_revision: Revision::INITIAL,
                command_type: "ImportAutomationData".to_owned(),
                payload: serde_json::from_value(json!({
                    "source": {
                        "kind": "client_upload",
                        "byte_length": csv_len,
                        "sha256": csv_sha
                    }
                }))
                .unwrap(),
            },
            1_006,
        )
        .unwrap();
    let slot_err = expect_remote_err(
        cli.upload_and_submit(
            &mut blocked_q,
            blocked_cid,
            RequestId::from_u128(seq.next()),
            &csv_bytes,
            1_007,
        )
        .await,
    );
    assert_eq!(slot_err.code, ErrorCode::ResourceBusy);
    assert_eq!(slot_err.reason_code, Some(ReasonCode::Backpressure));

    // Reconnexion fraîche : la commande rejetée par Backpressure sur segment n'a jamais été exécutée
    cli.reconnect().await.unwrap();
    let blocked_rcpt_q = expect_remote_err(
        cli.query(&qry_env(
            &seq,
            Some(pid),
            "GetCommandReceipt",
            json!({ "command_id": blocked_cid }),
        ))
        .await,
    );
    assert_eq!(blocked_rcpt_q.code, ErrorCode::NotFoundOrHidden);

    // 4g) Même garantie sur payload 1-segment (<= 1 MiB) : Backpressure retourne ClientError::Remote (jamais Disconnected)
    let open_single_cid = CommandId::from_u128(0xE2ED_100C);
    let open_single_seg0 =
        ClientUploadSegment::from_bytes(open_single_cid, 0, 2, 0, b"id,label\n").unwrap();
    cli.connection_mut()
        .send_json_frame(&open_single_seg0, "ClientUploadSegment")
        .await
        .unwrap();

    assert!(sample_csv.len() <= usize::try_from(cli.hello().suggested_segment_bytes).unwrap());
    let single_blocked_cid = CommandId::from_u128(0xE2ED_100D);
    let mut single_blocked_q = CommandCorrelationQueue::in_memory();
    single_blocked_q
        .enqueue(
            CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(seq.next()),
                command_id: single_blocked_cid,
                authority_generation: auth,
                actor_ref: None,
                project_id: Some(pid),
                aggregate_id: Uuid::from_u128(0xE2ED_100D),
                expected_revision: Revision::INITIAL,
                command_type: "ImportAutomationData".to_owned(),
                payload: serde_json::from_value(json!({
                    "source": {
                        "kind": "client_upload",
                        "byte_length": sample_csv.len(),
                        "sha256": Sha256Digest::from_bytes(sample_csv)
                    }
                }))
                .unwrap(),
            },
            1_008,
        )
        .unwrap();
    let single_slot_err = expect_remote_err(
        cli.upload_and_submit(
            &mut single_blocked_q,
            single_blocked_cid,
            RequestId::from_u128(seq.next()),
            sample_csv,
            1_009,
        )
        .await,
    );
    assert_eq!(single_slot_err.code, ErrorCode::ResourceBusy);
    assert_eq!(single_slot_err.reason_code, Some(ReasonCode::Backpressure));

    cli.reconnect().await.unwrap();
    let single_blocked_rcpt_q = expect_remote_err(
        cli.query(&qry_env(
            &seq,
            Some(pid),
            "GetCommandReceipt",
            json!({ "command_id": single_blocked_cid }),
        ))
        .await,
    );
    assert_eq!(single_blocked_rcpt_q.code, ErrorCode::NotFoundOrHidden);

    let mut reuse_q = CommandCorrelationQueue::in_memory();
    let reuse_env = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(seq.next()),
        command_id: upload_only_cid,
        authority_generation: auth,
        actor_ref: None,
        project_id: Some(pid),
        aggregate_id: Uuid::from_u128(0xE2ED_100B),
        expected_revision: Revision::INITIAL,
        command_type: "ImportAutomationData".to_owned(),
        payload: serde_json::from_value(json!({
            "source": {
                "kind": "client_upload",
                "byte_length": sample_csv.len(),
                "sha256": Sha256Digest::from_bytes(sample_csv)
            }
        }))
        .unwrap(),
    };
    reuse_q.enqueue(reuse_env, 1_010).unwrap();
    let (_, small_rcpt) = cli
        .upload_and_submit(
            &mut reuse_q,
            upload_only_cid,
            RequestId::from_u128(seq.next()),
            sample_csv,
            1_011,
        )
        .await
        .unwrap();
    assert_eq!(small_rcpt.state, ReceiptState::Completed);

    // 5. Chaîne Q-20 complète : CreateAutomationDraft (reçu F009 réel) -> Save -> Validate ->
    //    EvaluateAutomationDraft (replay, model_policy=forbidden) -> PublishAutomationVersion -> ValidateAutomationData
    let disc_receipt_id =
        issue_f009_discovery_receipt(&mut cli, auth, &seq, pid, "auto.e2e.reconcile").await;
    let draft_uuid = Uuid::from_u128(0xE2ED_2001);
    let draft_id = draft_uuid.to_string();
    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(pid),
        draft_uuid,
        Revision::INITIAL,
        "CreateAutomationDraft",
        json!({
            "entry_id": "auto.e2e.reconcile",
            "origin_kind": "manual",
            "discovery_receipt_id": disc_receipt_id,
            "supported_modes": ["replay"],
            "content": "{\"placeholder\":true}"
        }),
    ))
    .await
    .unwrap();
    let draft_proj: AutomationDraftProjection = decode_query(
        cli.query(&qry_env(
            &seq,
            Some(pid),
            "GetAutomationDraft",
            json!({ "draft_id": draft_id, "revision": 1 }),
        ))
        .await
        .unwrap(),
    );
    assert_eq!(draft_proj.origin_kind, AutomationDraftOrigin::Manual);
    assert_eq!(draft_proj.state, AutomationDraftState::Draft);

    let template_doc = sample_reconcile_template_draft("data/uploaded.csv", "data/uploaded.csv");
    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(pid),
        draft_uuid,
        Revision::new(1),
        "SaveAutomationDraft",
        json!({
            "content": template_doc,
            "supported_modes": ["replay"],
            "reason": "Paramètres reconcile-csv Q-20"
        }),
    ))
    .await
    .unwrap();
    let val_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            draft_uuid,
            Revision::new(2),
            "ValidateAutomationDraft",
            json!({ "draft_id": draft_id, "draft_revision": 2 }),
        ))
        .await
        .unwrap();
    let vr_id = val_rcpt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evaluation-report:")
        .unwrap()
        .to_owned();

    let eval_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            draft_uuid,
            Revision::new(3),
            "EvaluateAutomationDraft",
            json!({
                "draft_id": draft_id,
                "template_id": "template.reconcile-csv",
                "draft_revision": 3,
                "data_revision_id": dr_id,
                "automation_mode": "replay",
                "model_policy": "forbidden",
                "target": "fixture",
                "target_ref": "fixture://reconcile-csv",
                "dry_run": true,
                "explicit_real_target_confirmed": false,
                "oracles": ["schema", "bounds"],
                "budget_micros": 0,
                "seed": 7
            }),
        ))
        .await
        .unwrap();
    let eval_id = eval_rcpt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("automation-evaluation:")
        .unwrap()
        .to_owned();
    let eval_proj: AutomationEvaluationProjection = decode_query(
        cli.query(&qry_env(
            &seq,
            Some(pid),
            "GetAutomationEvaluation",
            json!({ "evaluation_id": eval_id }),
        ))
        .await
        .unwrap(),
    );
    assert_eq!(eval_proj.state, AutomationEvaluationState::Passed);
    assert_eq!(eval_proj.automation_mode, AutomationMode::Replay);
    assert_eq!(eval_proj.model_policy, ModelPolicy::Forbidden);
    assert_eq!(eval_proj.model_dispatch_count, 0);
    assert_eq!(eval_proj.target_category, EvaluationTargetCategory::Fixture);

    let pub_auto_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            draft_uuid,
            Revision::new(3),
            "PublishAutomationVersion",
            json!({
                "draft_id": draft_id,
                "draft_revision": 3,
                "validation_report_id": vr_id,
                "evaluation_id": eval_id,
                "expected_previous_version": 0,
                "release_notes": "Version E2E Q-20"
            }),
        ))
        .await
        .unwrap();
    let av_id = pub_auto_rcpt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("automation-version:")
        .unwrap()
        .to_owned();
    let av_proj: AutomationVersionProjection = decode_query(
        cli.query(&qry_env(
            &seq,
            Some(pid),
            "GetAutomationVersion",
            json!({ "automation_version_id": av_id }),
        ))
        .await
        .unwrap(),
    );
    assert_eq!(av_proj.modes.len(), 1);
    assert_eq!(av_proj.modes[0].automation_mode, AutomationMode::Replay);
    assert_eq!(av_proj.modes[0].model_policy, ModelPolicy::Forbidden);

    // Mutation hors périmètre intercalée avant ValidateAutomationData pour vérifier l'isolation et la continuité sans trou
    let other_intent_id = Uuid::from_u128(0xE2ED_FF01);
    let other_intent_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid_other),
            other_intent_id,
            Revision::INITIAL,
            "DeclareWorkIntent",
            json!({
                "category": "technical_resource",
                "objective": "out-of-scope-isolation-oracle",
                "mission_id": null,
                "constraints": [],
                "deadline_at": null
            }),
        ))
        .await
        .unwrap();
    assert_eq!(other_intent_rcpt.state, ReceiptState::Completed);

    // ValidateAutomationData sur les données multi-segments importées (model_policy = forbidden)
    let val_data_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            Uuid::from_u128(0xE2ED_3001),
            Revision::INITIAL,
            "ValidateAutomationData",
            json!({
                "data_revision_id": dr_id,
                "automation_version_id": av_id,
                "automation_mode": "replay",
                "parameters": {
                    "join_key": "id",
                    "amount_columns": ["amount"],
                    "separator": "comma",
                    "duplicate_policy": "block"
                }
            }),
        ))
        .await
        .unwrap();
    assert_eq!(val_data_rcpt.state, ReceiptState::Completed);

    // 6. Oracle exact sans trou (DOC-005) :
    //    Comparer la totalité des événements autorisés reçus par SubscribeEvents contre SearchEvents,
    //    vérifier l'exclusion des événements hors périmètre, puis tester une reconnexion sur EventCursor.
    let (observed_events, sub_cursor) = tokio::time::timeout(Duration::from_secs(10), sub_task)
        .await
        .unwrap_or_else(|e| {
            panic!(
                "Timeout attente SubscribeEvents ({e}); val_cursor={:?}",
                val_data_rcpt.event_cursor
            )
        })
        .unwrap()
        .unwrap_or_else(|msg| panic!("{msg}; val_cursor={:?}", val_data_rcpt.event_cursor));
    assert_eq!(sub_cursor, val_data_rcpt.event_cursor);
    assert!(
        observed_events
            .iter()
            .all(|(_, _, _, proj)| *proj == Some(pid)),
        "Aucun événement hors périmètre ne doit fuiter dans SubscribeEvents"
    );

    let expected_authorized = fetch_events_window(
        &mut cli,
        &seq,
        Some(pid),
        None,
        val_data_rcpt.event_cursor.sequence,
    )
    .await;
    assert_eq!(
        observed_events, expected_authorized,
        "SubscribeEvents doit livrer exactement tous les événements autorisés sans trou"
    );
    let observed_types: BTreeSet<&str> = observed_events
        .iter()
        .map(|(_, _, ty, _)| ty.as_str())
        .collect();
    assert!(observed_types.contains("ProjectCreated"));
    assert!(observed_types.contains("AutomationDataImported"));
    assert!(observed_types.contains("AutomationVersionPublished"));
    assert!(observed_types.contains("AutomationDataValidated"));

    let all_journal_events = fetch_events_window(
        &mut cli,
        &seq,
        None,
        None,
        val_data_rcpt.event_cursor.sequence,
    )
    .await;
    let out_of_scope_ids: Vec<Uuid> = all_journal_events
        .iter()
        .filter(|(_, _, _, proj)| *proj != Some(pid))
        .map(|(_, id, _, _)| *id)
        .collect();
    assert!(
        all_journal_events
            .iter()
            .any(|(s, _, _, proj)| *proj == Some(pid_other)
                && *s == other_intent_rcpt.event_cursor.sequence.as_u64()),
        "Le journal doit bien contenir la mutation hors périmètre intercalée"
    );
    assert!(
        !observed_events
            .iter()
            .any(|(_, id, _, _)| out_of_scope_ids.contains(id)),
        "Aucun événement hors périmètre ou global ne doit apparaître dans SubscribeEvents scopé"
    );

    // 7. Reconnexion réelle avec le dernier EventCursor confirmé + nouvelle mutation après reconnexion
    let mut sub_reconnected = EventStreamReader::subscribe(
        &scoped_cfg,
        &SubscribeEventsRequest {
            stream_id: sub_cursor.stream_id,
            after_sequence: sub_cursor.sequence,
            project_id: None,
            aggregate_id: None,
            batch_limit: 64,
        },
    )
    .await
    .unwrap();

    let other_after_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid_other),
            Uuid::from_u128(0xE2ED_FF02),
            Revision::INITIAL,
            "DeclareWorkIntent",
            json!({
                "category": "technical_resource",
                "objective": "out-of-scope-after-reconnect",
                "mission_id": null,
                "constraints": [],
                "deadline_at": null
            }),
        ))
        .await
        .unwrap();
    let pid_after_id = Uuid::from_u128(0xE2ED_3099);
    let pid_after_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            pid_after_id,
            Revision::INITIAL,
            "DeclareWorkIntent",
            json!({
                "category": "technical_resource",
                "objective": "post-reconnect-authorized-oracle",
                "mission_id": null,
                "constraints": [],
                "deadline_at": null
            }),
        ))
        .await
        .unwrap();
    assert_eq!(pid_after_rcpt.state, ReceiptState::Completed);

    let reconnected_events = tokio::time::timeout(Duration::from_secs(10), async {
        let mut received = Vec::new();
        let mut last_seq = sub_cursor.sequence.as_u64();
        let mut done = false;
        while !done {
            let frame = sub_reconnected
                .next_frame()
                .await
                .unwrap()
                .expect("Flux reconnecté fermé avant réception post-reconnexion");
            if let SubscribeEventsFrame::Events { events, cursor } = frame {
                assert_eq!(cursor.stream_id, sub_cursor.stream_id);
                for ev in events {
                    let s = ev.sequence.as_u64();
                    assert!(
                        s > last_seq,
                        "Événement dupliqué ou antérieur après reconnexion: {s} <= {last_seq}"
                    );
                    assert_eq!(
                        ev.project_id,
                        Some(pid),
                        "Fuite hors périmètre après reconnexion"
                    );
                    last_seq = s;
                    if s >= pid_after_rcpt.event_cursor.sequence.as_u64() {
                        done = true;
                    }
                    received.push((s, ev.event_id, ev.event_type, ev.project_id));
                }
            }
        }
        received
    })
    .await
    .unwrap();

    let expected_post_reconnect = fetch_events_window(
        &mut cli,
        &seq,
        Some(pid),
        Some(sub_cursor.sequence),
        pid_after_rcpt.event_cursor.sequence,
    )
    .await;
    assert_eq!(
        reconnected_events, expected_post_reconnect,
        "La reconnexion avec EventCursor doit reprendre sans trou ni rejeu"
    );
    assert!(
        !reconnected_events
            .iter()
            .any(|(s, _, _, _)| *s == other_after_rcpt.event_cursor.sequence.as_u64()),
        "La mutation hors périmètre post-reconnexion doit rester filtrée"
    );

    drop(sub_reconnected);
    drop(cli);
    handle.shutdown_graceful("parcours Q-20 ok").await.unwrap();
}
