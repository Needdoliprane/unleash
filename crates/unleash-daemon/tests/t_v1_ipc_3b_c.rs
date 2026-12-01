// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration IPC sur vrai socket Unix pour les 26 opérations `workflows_auto`
//! (8 requêtes, 18 commandes) — Wave 3B-C (`REQ-API-001`, `REQ-WF-001`, `REQ-AUTO-001`).

#![expect(
    clippy::expect_used,
    clippy::too_many_lines,
    reason = "Tests d'intégration IPC bout-en-bout sur 26 opérations : assertions directes sur fixtures"
)]

use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use rusqlite::params;
use serde_json::{Map, Value, json};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{
    AuthVerifierPort, AuthenticatedSession, Capability, DaemonConfig, DaemonHandle,
    DaemonStartOutcome, PeerUidAuthVerifier, UnleashDaemon,
};
use unleash_domain::{
    ActionId, ActorId, AgentId, AuthorityGeneration, CommandId, DraftId, EvidenceId, ManifestId,
    MissionId, ModelPolicy, ProjectId, RequestId, Revision, RunId, SessionId, Sha256Digest, StepId,
};
use unleash_platform::{PeerCredentials, current_boot_identity, effective_uid};
use unleash_protocol::dto::workflows_auto::{
    AutomationDataRevisionProjection, AutomationDraftOrigin, AutomationDraftProjection,
    AutomationDraftState, AutomationEvaluationProjection, AutomationEvaluationState,
    AutomationMode, AutomationVersionProjection, EvaluationTargetCategory, ListWorkflowsResponse,
    SearchAutomationsResponse, WorkflowSimulationProjection, WorkflowSimulationStatus,
    WorkflowVersionProjection,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, HelloRequest, IpcError,
    ProtocolVersion, QueryEnvelope, QueryResponse, ReasonCode, RetryClass,
};
use unleash_store::{StoreConfig, UnleashStore, WriteCriticality};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

struct ScopedTestAuthVerifier {
    allowed_project: ProjectId,
}

impl AuthVerifierPort for ScopedTestAuthVerifier {
    fn authenticate_peer(
        &self,
        peer: PeerCredentials,
        hello: &HelloRequest,
    ) -> Result<AuthenticatedSession, IpcError> {
        if hello.capabilities.iter().any(|c| c == "scope:restricted") {
            let mut caps = HashSet::new();
            caps.insert(Capability::QueryState);
            caps.insert(Capability::ManageProjects);
            caps.insert(Capability::ManageMissions);
            let mut allowed = HashSet::new();
            allowed.insert(self.allowed_project);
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
        PeerUidAuthVerifier.authenticate_peer(peer, hello)
    }
}

fn obj(val: Value) -> Map<String, Value> {
    match val {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn cmd_id(n: u128) -> CommandId {
    CommandId::from_uuid(Uuid::from_u128(0x3BC0_0000_0000_0000 + n))
}

fn req_id(n: u128) -> RequestId {
    RequestId::from_uuid(Uuid::from_u128(0x3BC1_0000_0000_0000 + n))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Constructeur complet de CommandEnvelope pour les tests IPC"
)]
fn cmd_env(
    auth: AuthorityGeneration,
    cmd: u128,
    req: u128,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    expected_revision: Revision,
    command_type: &str,
    payload: Value,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: req_id(req),
        command_id: cmd_id(cmd),
        authority_generation: auth,
        actor_ref: None,
        project_id,
        aggregate_id,
        expected_revision,
        command_type: command_type.to_owned(),
        payload: obj(payload),
    }
}

fn qry_env(
    req: u128,
    project_id: Option<ProjectId>,
    query_type: &str,
    payload: Value,
) -> QueryEnvelope {
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: req_id(req),
        query_type: query_type.to_owned(),
        project_id,
        payload: obj(payload),
    }
}

async fn start_daemon_with_verifier(
    data_root: &Path,
    rendezvous_root: &Path,
    verifier: Option<Arc<dyn AuthVerifierPort>>,
) -> (DaemonHandle, UnleashClient) {
    let mut config = DaemonConfig {
        data_root: Some(data_root.to_path_buf()),
        rendezvous_dir: Some(rendezvous_root.to_path_buf()),
        ..DaemonConfig::default()
    };
    if let Some(v) = verifier {
        config.auth_verifier = v;
    }
    let outcome = UnleashDaemon::start(config)
        .await
        .expect("daemon isolé doit démarrer");
    let handle = match outcome {
        DaemonStartOutcome::Started(handle) => Some(handle),
        _ => None,
    }
    .expect("daemon attendu démarré");
    let client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "0.1.0",
    ))
    .await
    .expect("client IPC connecté");
    (handle, client)
}

async fn create_project(
    client: &mut UnleashClient,
    auth: AuthorityGeneration,
    pid: ProjectId,
    cmd_seq: u128,
    name: &str,
    root_path: Option<&str>,
) {
    client
        .send_command(&cmd_env(
            auth,
            cmd_seq,
            cmd_seq,
            Some(pid),
            pid.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({ "name": name, "weight": 2 }),
        ))
        .await
        .expect("CreateProject réussi");
    if let Some(path) = root_path {
        client
            .send_command(&cmd_env(
                auth,
                cmd_seq + 1000,
                cmd_seq + 1000,
                Some(pid),
                pid.as_uuid(),
                Revision::new(1),
                "ReviseProject",
                json!({
                    "name": name,
                    "description": "projet test 3bc",
                    "weight": 2,
                    "primary_root_path": path,
                    "sources": [],
                    "repositories": [],
                    "settings_json": {}
                }),
            ))
            .await
            .expect("ReviseProject primary_root_path réussi");
    }
}

fn local_store_config(path: &Path) -> StoreConfig {
    let mut cfg = StoreConfig::new(path);
    cfg.owner_uid = effective_uid();
    current_boot_identity()
        .expect("boot identity")
        .as_str()
        .clone_into(&mut cfg.boot_identity);
    cfg
}

fn remote_err<T: std::fmt::Debug>(res: Result<T, ClientError>) -> IpcError {
    let msg = format!("erreur IPC distante attendue, reçu {res:?}");
    res.err()
        .and_then(|err| match err {
            ClientError::Remote(ipc) => Some(ipc),
            _ => None,
        })
        .expect(&msg)
}

fn decode_query<T: serde::de::DeserializeOwned>(resp: QueryResponse) -> T {
    serde_json::from_value(resp.result).expect("projection DTO fermée valide")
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
            "max_items": 100,
            "max_bytes": 1_048_576
        }
    }))
    .expect("JSON draft valide")
}

async fn assert_workflow_sim_and_list(
    client: &mut UnleashClient,
    auth: AuthorityGeneration,
    pid: ProjectId,
    draft_id: DraftId,
    report_id: Uuid,
) -> (CommandReceipt, WorkflowSimulationProjection) {
    let xor_both = client
        .send_command(&cmd_env(
            auth,
            10,
            10,
            Some(pid),
            draft_id.as_uuid(),
            Revision::INITIAL,
            "SimulateWorkflow",
            json!({
                "draft_id": draft_id,
                "workflow_version_id": "wv-both",
                "validation_report_id": report_id.to_string(),
                "max_paths": 4
            }),
        ))
        .await;
    assert_eq!(remote_err(xor_both).code, ErrorCode::InvalidArgument);

    let zero_paths = client
        .send_command(&cmd_env(
            auth,
            11,
            11,
            Some(pid),
            draft_id.as_uuid(),
            Revision::INITIAL,
            "SimulateWorkflow",
            json!({
                "draft_id": draft_id,
                "validation_report_id": report_id.to_string(),
                "max_paths": 0
            }),
        ))
        .await;
    assert_eq!(remote_err(zero_paths).code, ErrorCode::InvalidArgument);

    let no_report = client
        .send_command(&cmd_env(
            auth,
            12,
            12,
            Some(pid),
            draft_id.as_uuid(),
            Revision::INITIAL,
            "SimulateWorkflow",
            json!({
                "draft_id": draft_id,
                "max_paths": 4
            }),
        ))
        .await;
    assert_eq!(remote_err(no_report).code, ErrorCode::ContractViolation);

    let sim_cmd = cmd_env(
        auth,
        13,
        13,
        Some(pid),
        draft_id.as_uuid(),
        Revision::INITIAL,
        "SimulateWorkflow",
        json!({
            "draft_id": draft_id,
            "validation_report_id": report_id.to_string(),
            "scenario_name": "nominal-intent",
            "seed": 42,
            "max_paths": 8,
            "fixtures": { "facts": { "done": true } }
        }),
    );
    let sim_rcpt = client
        .send_command(&sim_cmd)
        .await
        .expect("SimulateWorkflow brouillon réussi");
    let mut sim_retry = sim_cmd.clone();
    sim_retry.request_id = req_id(13_001);
    assert_eq!(
        client
            .send_command(&sim_retry)
            .await
            .expect("rejeu SimulateWorkflow")
            .receipt_id,
        sim_rcpt.receipt_id
    );

    let mut sim_conflict = sim_cmd;
    sim_conflict.request_id = req_id(13_002);
    sim_conflict.payload.insert("seed".to_owned(), json!(99));
    assert_eq!(
        remote_err(client.send_command(&sim_conflict).await).code,
        ErrorCode::IdempotencyConflict
    );

    let sim_id = sim_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("workflow-simulation:"))
        .expect("result_ref workflow-simulation")
        .to_owned();
    let sim_by_id: WorkflowSimulationProjection = decode_query(
        client
            .query(&qry_env(
                14,
                Some(pid),
                "GetWorkflowSimulation",
                json!({ "simulation_id": sim_id }),
            ))
            .await
            .expect("GetWorkflowSimulation par simulation_id"),
    );
    assert_eq!(sim_by_id.result_status, WorkflowSimulationStatus::Completed);
    assert!(sim_by_id.explored_paths_count >= 1);

    let sim_by_draft: WorkflowSimulationProjection = decode_query(
        client
            .query(&qry_env(
                15,
                Some(pid),
                "GetWorkflowSimulation",
                json!({ "draft_id": draft_id }),
            ))
            .await
            .expect("GetWorkflowSimulation par draft_id"),
    );
    assert_eq!(sim_by_draft.simulation_id, sim_by_id.simulation_id);
    (sim_rcpt, sim_by_id)
}

#[tokio::test]
async fn t_3bc_workflows_intent_normalize_simulate_list_get_version() {
    let data = local_test_dir("3bc-wf-data").expect("dir data");
    let rdv = local_test_dir("3bc-wf-rdv").expect("dir rdv");
    std::fs::set_permissions(rdv.path(), PermissionsExt::from_mode(0o700)).expect("chmod");
    let (handle, mut client) = start_daemon_with_verifier(data.path(), rdv.path(), None).await;
    let auth = client.hello().authority_generation;
    let pid = ProjectId::from_u128(0xA101);
    let draft_id = DraftId::from_u128(0xA102);
    let report_id = Uuid::from_u128(0xA103);

    create_project(&mut client, auth, pid, 1, "Projet Workflows 3BC", None).await;

    // 1. DraftWorkflowFromIntent (unknown field, empty intent, success + replay + conflict)
    let bad_unknown = client
        .send_command(&cmd_env(
            auth,
            2,
            2,
            Some(pid),
            draft_id.as_uuid(),
            Revision::INITIAL,
            "DraftWorkflowFromIntent",
            json!({ "intent_text": "Tester", "unexpected": 1 }),
        ))
        .await;
    assert_eq!(remote_err(bad_unknown).code, ErrorCode::InvalidArgument);

    let bad_empty = client
        .send_command(&cmd_env(
            auth,
            3,
            3,
            Some(pid),
            draft_id.as_uuid(),
            Revision::INITIAL,
            "DraftWorkflowFromIntent",
            json!({ "intent_text": "   " }),
        ))
        .await;
    assert_eq!(remote_err(bad_empty).code, ErrorCode::InvalidArgument);

    let intent_cmd = cmd_env(
        auth,
        4,
        4,
        Some(pid),
        draft_id.as_uuid(),
        Revision::INITIAL,
        "DraftWorkflowFromIntent",
        json!({
            "intent_id": "int-3bc",
            "intent_text": "Valider et simuler le flux local",
            "provider_profile_ref": "prof-local",
            "budget_micros": 0,
            "target_workflow_id": "wf.intent.local"
        }),
    );
    let created_rcpt = client
        .send_command(&intent_cmd)
        .await
        .expect("DraftWorkflowFromIntent réussi");
    assert_eq!(created_rcpt.new_revision, Revision::new(1));

    let mut intent_replay = intent_cmd.clone();
    intent_replay.request_id = req_id(4_001);
    assert_eq!(
        client
            .send_command(&intent_replay)
            .await
            .expect("rejeu DraftWorkflowFromIntent")
            .receipt_id,
        created_rcpt.receipt_id
    );

    let mut intent_conflict = intent_cmd;
    intent_conflict.request_id = req_id(4_002);
    intent_conflict
        .payload
        .insert("budget_micros".to_owned(), json!(123));
    assert_eq!(
        remote_err(client.send_command(&intent_conflict).await).code,
        ErrorCode::IdempotencyConflict
    );

    // 2. NormalizeWorkflowDraft (stale revision + success + replay)
    let stale_norm = client
        .send_command(&cmd_env(
            auth,
            5,
            5,
            Some(pid),
            draft_id.as_uuid(),
            Revision::new(9),
            "NormalizeWorkflowDraft",
            json!({ "draft_id": draft_id, "draft_revision": 9 }),
        ))
        .await;
    assert_eq!(remote_err(stale_norm).code, ErrorCode::RevisionConflict);

    let norm_cmd = cmd_env(
        auth,
        6,
        6,
        Some(pid),
        draft_id.as_uuid(),
        Revision::new(1),
        "NormalizeWorkflowDraft",
        json!({ "draft_id": draft_id, "draft_revision": 1 }),
    );
    let norm_rcpt = client
        .send_command(&norm_cmd)
        .await
        .expect("NormalizeWorkflowDraft réussi");
    assert_eq!(norm_rcpt.new_revision, Revision::new(2));

    let mut norm_replay = norm_cmd;
    norm_replay.request_id = req_id(6_001);
    assert_eq!(
        client
            .send_command(&norm_replay)
            .await
            .expect("rejeu NormalizeWorkflowDraft")
            .receipt_id,
        norm_rcpt.receipt_id
    );

    // 3. ValidateWorkflowDraft (op existante) pour pouvoir simuler et publier
    client
        .send_command(&cmd_env(
            auth,
            7,
            7,
            Some(pid),
            report_id,
            Revision::INITIAL,
            "ValidateWorkflowDraft",
            json!({
                "draft_id": draft_id,
                "draft_revision": 2,
                "catalogue_snapshot_ref": null
            }),
        ))
        .await
        .expect("ValidateWorkflowDraft réussi");

    let val_resp = client
        .query(&qry_env(
            8,
            Some(pid),
            "GetWorkflowValidation",
            json!({ "validation_report_id": report_id }),
        ))
        .await
        .expect("GetWorkflowValidation");
    let norm_digest = val_resp
        .result
        .get("normalized_digest")
        .and_then(Value::as_str)
        .expect("normalized_digest valide")
        .to_owned();

    // 4. SimulateWorkflow + GetWorkflowSimulation
    let (_sim_rcpt, _sim_proj) =
        assert_workflow_sim_and_list(&mut client, auth, pid, draft_id, report_id).await;

    // 5. PublishWorkflowVersion + ListWorkflows + GetWorkflowVersion + SimulateWorkflow(PublishedVersion)
    let pub_rcpt = client
        .send_command(&cmd_env(
            auth,
            20,
            20,
            Some(pid),
            draft_id.as_uuid(),
            Revision::new(2),
            "PublishWorkflowVersion",
            json!({
                "draft_id": draft_id,
                "draft_revision": 2,
                "validation_report_id": report_id,
                "normalized_digest": norm_digest,
                "workflow_id": "wf.intent.local",
                "expected_previous_version": 0
            }),
        ))
        .await
        .expect("PublishWorkflowVersion réussi");
    let wf_ver_id = pub_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("workflow-version:"))
        .expect("result_ref workflow-version")
        .to_owned();

    let bad_page = client
        .query(&qry_env(
            21,
            Some(pid),
            "ListWorkflows",
            json!({ "page_size": 0 }),
        ))
        .await;
    assert_eq!(remote_err(bad_page).code, ErrorCode::InvalidArgument);

    let list_wf: ListWorkflowsResponse = decode_query(
        client
            .query(&qry_env(
                22,
                Some(pid),
                "ListWorkflows",
                json!({ "visibility": "published", "page_size": 10 }),
            ))
            .await
            .expect("ListWorkflows réussi"),
    );
    let first_wf = list_wf.items.first().expect("au moins 1 workflow publié");
    assert_eq!(first_wf.workflow_id, "wf.intent.local");
    assert_eq!(first_wf.workflow_version_id, wf_ver_id);
    assert_eq!(first_wf.version, 1);

    let got_by_id: WorkflowVersionProjection = decode_query(
        client
            .query(&qry_env(
                23,
                Some(pid),
                "GetWorkflowVersion",
                json!({ "workflow_version_id": wf_ver_id }),
            ))
            .await
            .expect("GetWorkflowVersion par id"),
    );
    assert_eq!(got_by_id.workflow_id, "wf.intent.local");

    let got_by_key: WorkflowVersionProjection = decode_query(
        client
            .query(&qry_env(
                24,
                Some(pid),
                "GetWorkflowVersion",
                json!({ "workflow_id": "wf.intent.local", "version": 1 }),
            ))
            .await
            .expect("GetWorkflowVersion par (workflow_id, version)"),
    );
    assert_eq!(
        got_by_key.workflow_version_id,
        got_by_id.workflow_version_id
    );

    let bad_ver_qry = client
        .query(&qry_env(25, Some(pid), "GetWorkflowVersion", json!({})))
        .await;
    assert_eq!(remote_err(bad_ver_qry).code, ErrorCode::InvalidArgument);

    let pub_sim_rcpt = client
        .send_command(&cmd_env(
            auth,
            26,
            26,
            Some(pid),
            draft_id.as_uuid(),
            Revision::INITIAL,
            "SimulateWorkflow",
            json!({
                "workflow_version_id": wf_ver_id,
                "scenario_name": "published-check",
                "seed": 7,
                "max_paths": 4
            }),
        ))
        .await
        .expect("SimulateWorkflow sur PublishedVersion réussi");
    assert!(
        pub_sim_rcpt
            .result_ref
            .as_deref()
            .is_some_and(|s| s.starts_with("workflow-simulation:"))
    );

    handle
        .shutdown_graceful("wf 3bc ok")
        .await
        .expect("arrêt propre");
}

struct RunSeedIds {
    pid: ProjectId,
    clean_run: RunId,
    dirty_run: RunId,
    clean_step: StepId,
    dirty_step: StepId,
    action_id: ActionId,
}

async fn seed_run_control_fixture(data_root: &Path) -> RunSeedIds {
    let root = data_root.to_path_buf();
    tokio::task::spawn_blocking(move || seed_run_control_fixture_sync(&root))
        .await
        .expect("seed run fixture")
}

fn seed_run_control_fixture_sync(data_root: &Path) -> RunSeedIds {
    let pid = ProjectId::from_u128(0xB101);
    let mission = MissionId::from_u128(0xB102);
    let agent = AgentId::from_u128(0xB103);
    let session = SessionId::from_u128(0xB104);
    let manifest = ManifestId::from_u128(0xB105);
    let clean_run = RunId::from_u128(0xB106);
    let dirty_run = RunId::from_u128(0xB107);
    let clean_step = StepId::from_u128(0xB108);
    let dirty_step = StepId::from_u128(0xB109);
    let action_id = ActionId::from_u128(0xB10A);

    let store = UnleashStore::open(local_store_config(data_root)).expect("store seed");
    store
        .initialize_daemon_principals()
        .expect("principals daemon");
    let actor = format!("uid:{}", effective_uid());
    store
        .register_principal(&actor, "user", &actor)
        .expect("register actor principal");
    let obj_hash = Sha256Digest::from_bytes(b"{\"wf\":\"seed\"}");
    let bundle_hash = Sha256Digest::from_bytes(b"{\"bundle\":\"seed\"}");
    let daemon = store.daemon_state().expect("daemon state");
    let auth_str = daemon.authority_generation.to_string();

    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let t = now.as_i64();
            tx.execute(
                "INSERT OR IGNORE INTO object_records
                 (object_hash, object_generation, relative_path, byte_length, media_type, state, created_at_ms)
                 VALUES (?1, 1, 'objects/seed/obj', 13, 'application/json', 'live', ?2),
                        (?3, 1, 'objects/seed/bnd', 17, 'application/json', 'live', ?2)",
                params![obj_hash.as_prefixed_str(), t, bundle_hash.as_prefixed_str()],
            )?;
            tx.execute(
                "INSERT INTO projects (project_id, name, weight, state, revision, created_at_ms, updated_at_ms)
                 VALUES (?1, 'Projet Runs 3BC', 2, 'active', 1, ?2, ?2)",
                params![pid.to_string(), t],
            )?;
            tx.execute(
                "INSERT INTO agents (agent_id, level, project_id, state, revision)
                 VALUES (?1, 'N', ?2, 'active', 1)",
                params![agent.to_string(), pid.to_string()],
            )?;
            tx.execute(
                "INSERT INTO sessions (session_id, agent_id, head_manifest_id, revision, state, created_at_ms)
                 VALUES (?1, ?2, ?3, 1, 'open', ?4)",
                params![session.to_string(), agent.to_string(), manifest.to_string(), t],
            )?;
            tx.execute(
                "INSERT INTO context_manifests
                 (manifest_id, session_id, parent_manifest_id, base_session_revision, content_hash, schema_version, created_at_ms)
                 VALUES (?1, ?2, NULL, 1, ?3, 1, ?4)",
                params![manifest.to_string(), session.to_string(), obj_hash.as_prefixed_str(), t],
            )?;
            tx.execute(
                "INSERT INTO missions
                 (mission_id, project_id, owner_kind, owner_user_id, completion_policy, state, revision)
                 VALUES (?1, ?2, 'user', ?3, 'human', 'active', 1)",
                params![mission.to_string(), pid.to_string(), actor],
            )?;
            tx.execute(
                "INSERT INTO workflow_versions
                 (workflow_version_id, schema_version, visibility, content_hash, created_at_ms, publication_project_id)
                 VALUES ('wv-run-seed', 1, 'published', ?1, ?2, ?3)",
                params![obj_hash.as_prefixed_str(), t, pid.to_string()],
            )?;
            tx.execute(
                "INSERT INTO workflow_runs
                 (run_id, mission_id, workflow_version_id, purpose, selection_reason, effective_bundle_hash,
                  state, revision, started_at_ms)
                 VALUES (?1, ?3, 'wv-run-seed', 'operational', 'clean run', ?4, 'running', 1, ?5),
                        (?2, ?3, 'wv-run-seed', 'operational', 'dirty run', ?4, 'running', 1, ?5)",
                params![
                    clean_run.to_string(),
                    dirty_run.to_string(),
                    mission.to_string(),
                    bundle_hash.as_prefixed_str(),
                    t
                ],
            )?;
            tx.execute(
                "INSERT INTO step_instances
                 (step_id, run_id, definition_node_id, iteration_vector, step_attempt, state, revision)
                 VALUES (?1, ?3, 'node-clean', '[]', 1, 'awaiting_decision', 1),
                        (?2, ?4, 'node-dirty', '[]', 1, 'awaiting_decision', 1)",
                params![
                    clean_step.to_string(),
                    dirty_step.to_string(),
                    clean_run.to_string(),
                    dirty_run.to_string(),
                ],
            )?;
            tx.execute(
                "INSERT INTO actions
                 (action_id, origin_kind, control_principal_id, run_id, step_id, action_type, payload_hash,
                  policy_revision, authority_generation, daemon_epoch, fence, state, reconcile_strategy,
                  revision, created_at_ms, project_id, updated_at_ms)
                 VALUES (?1, 'control_plane', ?2, ?3, ?4, 'process.launch', ?5, 1, ?6, 1, 1, 'outcome_unknown',
                         'observe_then_decide', 1, ?7, ?8, ?7)",
                params![
                    action_id.to_string(),
                    actor,
                    dirty_run.to_string(),
                    dirty_step.to_string(),
                    obj_hash.as_prefixed_str(),
                    auth_str,
                    t,
                    pid.to_string(),
                ],
            )?;
            Ok(())
        })
        .expect("seed transaction");
    store.shutdown().expect("shutdown seed store");

    RunSeedIds {
        pid,
        clean_run,
        dirty_run,
        clean_step,
        dirty_step,
        action_id,
    }
}

#[tokio::test]
async fn t_3bc_runs_lifecycle_pause_resume_cancel_accept_step_outcome_unknown() {
    let data = local_test_dir("3bc-runs-data").expect("dir data");
    let rdv = local_test_dir("3bc-runs-rdv").expect("dir rdv");
    std::fs::set_permissions(rdv.path(), PermissionsExt::from_mode(0o700)).expect("chmod");
    let seed = seed_run_control_fixture(data.path()).await;

    let (handle, mut client) = start_daemon_with_verifier(data.path(), rdv.path(), None).await;
    let auth = client.hello().authority_generation;

    // 1. Clean run: AcceptStep (awaiting_decision -> running) + replay + conflict + unknown field
    let bad_accept_unknown = client
        .send_command(&cmd_env(
            auth,
            101,
            101,
            Some(seed.pid),
            seed.clean_step.as_uuid(),
            Revision::new(1),
            "AcceptStep",
            json!({ "step_id": seed.clean_step, "reason": "ok", "extra": true }),
        ))
        .await;
    assert_eq!(
        remote_err(bad_accept_unknown).code,
        ErrorCode::InvalidArgument
    );

    let accept_cmd = cmd_env(
        auth,
        102,
        102,
        Some(seed.pid),
        seed.clean_step.as_uuid(),
        Revision::new(1),
        "AcceptStep",
        json!({
            "run_id": seed.clean_run,
            "step_id": seed.clean_step,
            "step_attempt": 1,
            "evidence_ids": [EvidenceId::from_u128(0xB201)],
            "reason": "Validation humaine explicite"
        }),
    );
    let accept_rcpt = client
        .send_command(&accept_cmd)
        .await
        .expect("AcceptStep réussi");
    assert_eq!(accept_rcpt.new_revision, Revision::new(2));
    assert!(
        accept_rcpt
            .result_ref
            .as_deref()
            .is_some_and(|s| s.starts_with("domain-decision:"))
    );

    let mut accept_replay = accept_cmd.clone();
    accept_replay.request_id = req_id(102_001);
    assert_eq!(
        client
            .send_command(&accept_replay)
            .await
            .expect("rejeu AcceptStep")
            .receipt_id,
        accept_rcpt.receipt_id
    );

    let mut accept_conflict = accept_cmd;
    accept_conflict.request_id = req_id(102_002);
    accept_conflict
        .payload
        .insert("reason".to_owned(), json!("autre motif"));
    assert_eq!(
        remote_err(client.send_command(&accept_conflict).await).code,
        ErrorCode::IdempotencyConflict
    );

    // 2. Clean run: PauseRun -> Paused -> ResumeRun -> Running -> CancelRun -> Cancelled
    let pause_clean = client
        .send_command(&cmd_env(
            auth,
            103,
            103,
            Some(seed.pid),
            seed.clean_run.as_uuid(),
            Revision::new(1),
            "PauseRun",
            json!({ "run_id": seed.clean_run, "reason": "pause maintenance" }),
        ))
        .await
        .expect("PauseRun clean réussi");
    assert_eq!(pause_clean.new_revision, Revision::new(2));

    let clean_proj: Value = client
        .query(&qry_env(
            104,
            Some(seed.pid),
            "GetRun",
            json!({ "run_id": seed.clean_run }),
        ))
        .await
        .expect("GetRun after PauseRun")
        .result;
    assert_eq!(
        clean_proj.get("state").and_then(Value::as_str),
        Some("paused")
    );

    let resume_clean = client
        .send_command(&cmd_env(
            auth,
            105,
            105,
            Some(seed.pid),
            seed.clean_run.as_uuid(),
            Revision::new(2),
            "ResumeRun",
            json!({ "run_id": seed.clean_run, "reason": "reprise" }),
        ))
        .await
        .expect("ResumeRun clean réussi");
    assert_eq!(resume_clean.new_revision, Revision::new(3));

    let cancel_clean = client
        .send_command(&cmd_env(
            auth,
            106,
            106,
            Some(seed.pid),
            seed.clean_run.as_uuid(),
            Revision::new(3),
            "CancelRun",
            json!({ "run_id": seed.clean_run, "reason": "arrêt propre" }),
        ))
        .await
        .expect("CancelRun clean réussi");
    assert_eq!(cancel_clean.new_revision, Revision::new(4));

    let clean_cancelled: Value = client
        .query(&qry_env(
            107,
            Some(seed.pid),
            "GetRun",
            json!({ "run_id": seed.clean_run }),
        ))
        .await
        .expect("GetRun after CancelRun")
        .result;
    assert_eq!(
        clean_cancelled.get("state").and_then(Value::as_str),
        Some("cancelled")
    );

    // 3. Dirty run with `outcome_unknown` action:
    // - AcceptStep refused with OutcomeUnknown / UnresolvedEffect
    // - PauseRun forced to `blocked`
    // - ResumeRun refused with OutcomeUnknown / UnresolvedEffect
    // - CancelRun stays `cancelling` (not `cancelled`)
    let unknown_accept = client
        .send_command(&cmd_env(
            auth,
            108,
            108,
            Some(seed.pid),
            seed.dirty_step.as_uuid(),
            Revision::new(1),
            "AcceptStep",
            json!({
                "run_id": seed.dirty_run,
                "step_id": seed.dirty_step,
                "reason": "tentative sur outcome_unknown"
            }),
        ))
        .await;
    let err = remote_err(unknown_accept);
    assert_eq!(err.code, ErrorCode::OutcomeUnknown);
    assert_eq!(err.reason_code, Some(ReasonCode::UnresolvedEffect));

    let pause_dirty = client
        .send_command(&cmd_env(
            auth,
            109,
            109,
            Some(seed.pid),
            seed.dirty_run.as_uuid(),
            Revision::new(1),
            "PauseRun",
            json!({ "run_id": seed.dirty_run, "reason": "pause avec outcome_unknown" }),
        ))
        .await
        .expect("PauseRun dirty passe en blocked");
    assert_eq!(pause_dirty.new_revision, Revision::new(2));
    let dirty_paused_proj: Value = client
        .query(&qry_env(
            110,
            Some(seed.pid),
            "GetRun",
            json!({ "run_id": seed.dirty_run }),
        ))
        .await
        .expect("GetRun dirty blocked")
        .result;
    assert_eq!(
        dirty_paused_proj.get("state").and_then(Value::as_str),
        Some("blocked")
    );

    let resume_dirty = client
        .send_command(&cmd_env(
            auth,
            111,
            111,
            Some(seed.pid),
            seed.dirty_run.as_uuid(),
            Revision::new(2),
            "ResumeRun",
            json!({ "run_id": seed.dirty_run, "reason": "reprise bloquée" }),
        ))
        .await;
    assert_eq!(remote_err(resume_dirty).code, ErrorCode::OutcomeUnknown);

    let cancel_dirty = client
        .send_command(&cmd_env(
            auth,
            112,
            112,
            Some(seed.pid),
            seed.dirty_run.as_uuid(),
            Revision::new(2),
            "CancelRun",
            json!({ "run_id": seed.dirty_run, "reason": "annulation en attente réconciliation" }),
        ))
        .await
        .expect("CancelRun dirty bascule en cancelling");
    assert_eq!(cancel_dirty.new_revision, Revision::new(3));
    let dirty_cancel_proj: Value = client
        .query(&qry_env(
            113,
            Some(seed.pid),
            "GetRun",
            json!({ "run_id": seed.dirty_run }),
        ))
        .await
        .expect("GetRun dirty cancelling")
        .result;
    assert_eq!(
        dirty_cancel_proj.get("state").and_then(Value::as_str),
        Some("cancelling")
    );

    // 4. Clean step mismatch vs state checks
    let _ = seed.action_id;
    let stale_pause = client
        .send_command(&cmd_env(
            auth,
            114,
            114,
            Some(seed.pid),
            seed.dirty_run.as_uuid(),
            Revision::new(99),
            "PauseRun",
            json!({ "run_id": seed.dirty_run, "reason": "stale" }),
        ))
        .await;
    assert_eq!(remote_err(stale_pause).code, ErrorCode::RevisionConflict);

    handle
        .shutdown_graceful("runs 3bc ok")
        .await
        .expect("arrêt propre");
}

async fn assert_import_data_gates(
    client: &mut UnleashClient,
    auth: AuthorityGeneration,
    pid: ProjectId,
    root_dir: &Path,
) -> (String, String, String) {
    for bad_path in [
        "../outside.csv",
        "/etc/passwd",
        ".claude/brief.md",
        ".env.local",
    ] {
        let rej = client
            .send_command(&cmd_env(
                auth,
                201,
                201,
                Some(pid),
                Uuid::from_u128(0xC201),
                Revision::INITIAL,
                "ImportAutomationData",
                json!({ "source": { "kind": "project_file", "path": bad_path } }),
            ))
            .await;
        assert_eq!(
            remote_err(rej).code,
            ErrorCode::InvalidArgument,
            "chemin dangereux refusé : {bad_path}"
        );
    }

    std::fs::write(root_dir.join("broken.csv"), b"id,name\n\"unclosed").expect("write broken csv");
    let broken_rej = client
        .send_command(&cmd_env(
            auth,
            202,
            202,
            Some(pid),
            Uuid::from_u128(0xC202),
            Revision::INITIAL,
            "ImportAutomationData",
            json!({ "source": { "kind": "project_file", "path": "broken.csv" } }),
        ))
        .await;
    assert_eq!(remote_err(broken_rej).code, ErrorCode::InvalidArgument);

    let upload_err = client
        .send_command(&cmd_env(
            auth,
            203,
            203,
            Some(pid),
            Uuid::from_u128(0xC203),
            Revision::INITIAL,
            "ImportAutomationData",
            json!({
                "source": {
                    "kind": "client_upload",
                    "byte_length": 4,
                    "sha256": Sha256Digest::from_bytes(b"missing-cas")
                }
            }),
        ))
        .await;
    let uerr = remote_err(upload_err);
    assert_eq!(uerr.code, ErrorCode::InvalidArgument);
    assert_eq!(uerr.reason_code, Some(ReasonCode::ClientUploadMismatch));

    let import_cmd = cmd_env(
        auth,
        204,
        204,
        Some(pid),
        Uuid::from_u128(0xC204),
        Revision::INITIAL,
        "ImportAutomationData",
        json!({
            "source": { "kind": "project_file", "path": "data/left.csv" },
            "parser_profile": "rfc4180",
            "max_rows": 100
        }),
    );
    let imp_rcpt = client
        .send_command(&import_cmd)
        .await
        .expect("ImportAutomationData réussi");
    let dr_1 = imp_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-data:"))
        .expect("result_ref automation-data")
        .to_owned();

    // Mutate file on disk BEFORE replay to verify replay uses committed receipt
    std::fs::write(
        root_dir.join("data/left.csv"),
        b"id,label,amount\n1,X,999\n",
    )
    .expect("overwrite file");
    let mut imp_replay = import_cmd.clone();
    imp_replay.request_id = req_id(204_001);
    assert_eq!(
        client
            .send_command(&imp_replay)
            .await
            .expect("rejeu ImportAutomationData")
            .receipt_id,
        imp_rcpt.receipt_id
    );

    let mut imp_conflict = import_cmd;
    imp_conflict.request_id = req_id(204_002);
    imp_conflict
        .payload
        .insert("max_rows".to_owned(), json!(50));
    assert_eq!(
        remote_err(client.send_command(&imp_conflict).await).code,
        ErrorCode::IdempotencyConflict
    );

    let rev_proj: AutomationDataRevisionProjection = decode_query(
        client
            .query(&qry_env(
                205,
                Some(pid),
                "GetAutomationDataRevision",
                json!({ "data_revision_id": dr_1 }),
            ))
            .await
            .expect("GetAutomationDataRevision par data_revision_id"),
    );
    assert_eq!(rev_proj.row_count, 2);
    assert!(rev_proj.validation_report_id.is_none());

    let corr_rcpt = client
        .send_command(&cmd_env(
            auth,
            206,
            206,
            Some(pid),
            Uuid::from_u128(0xC206),
            Revision::INITIAL,
            "ImportAutomationData",
            json!({
                "source": { "kind": "project_file", "path": "data/right.csv" },
                "source_binding_id": rev_proj.source_binding_id,
                "parent_data_revision_ref": dr_1,
                "correction_provenance_ref": "operator:fix-row2"
            }),
        ))
        .await
        .expect("ImportAutomationData correction réussi");
    let dr_2 = corr_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-data:"))
        .expect("dr_2")
        .to_owned();
    let second_rev_proj: AutomationDataRevisionProjection = decode_query(
        client
            .query(&qry_env(
                207,
                Some(pid),
                "GetAutomationDataRevision",
                json!({ "source_binding_id": rev_proj.source_binding_id }),
            ))
            .await
            .expect("GetAutomationDataRevision par source_binding_id"),
    );
    assert_eq!(second_rev_proj.data_revision_id, dr_2);
    assert_eq!(
        second_rev_proj.parent_data_revision_id.as_deref(),
        Some(dr_1.as_str())
    );
    (dr_1, dr_2, rev_proj.source_binding_id)
}

#[tokio::test]
async fn t_3bc_automations_full_lifecycle_q20_and_guards() {
    let data = local_test_dir("3bc-auto-data").expect("dir data");
    let rdv = local_test_dir("3bc-auto-rdv").expect("dir rdv");
    let proj_root = local_test_dir("3bc-auto-proj").expect("dir proj");
    std::fs::set_permissions(rdv.path(), PermissionsExt::from_mode(0o700)).expect("chmod");
    std::fs::create_dir_all(proj_root.path().join("data")).expect("mkdir data");
    std::fs::write(
        proj_root.path().join("data/left.csv"),
        b"id,label,amount\n1,Facture A,100\n2,Facture B,250\n",
    )
    .expect("write left.csv");
    std::fs::write(
        proj_root.path().join("data/right.csv"),
        b"id,label,amount\n1,Facture A,100\n2,Facture B,250\n",
    )
    .expect("write right.csv");
    std::fs::write(proj_root.path().join(".env.local"), b"SECRET=nope\n").expect("write .env");

    let (handle, mut client) = start_daemon_with_verifier(data.path(), rdv.path(), None).await;
    let auth = client.hello().authority_generation;
    let pid = ProjectId::from_u128(0xC101);
    create_project(
        &mut client,
        auth,
        pid,
        200,
        "Projet Automations 3BC",
        Some(&proj_root.path().display().to_string()),
    )
    .await;

    // 1. ImportAutomationData & GetAutomationDataRevision
    let (dr_1, _dr_2, _sb_id) =
        assert_import_data_gates(&mut client, auth, pid, proj_root.path()).await;

    // 2. CreateAutomationDraft + GetAutomationDraft + SaveAutomationDraft
    let draft_uuid = Uuid::from_u128(0xC301);
    let draft_id = draft_uuid.to_string();
    let invalid_draft_uuid = Uuid::from_u128(0xC302);
    let create_draft_cmd = cmd_env(
        auth,
        210,
        210,
        Some(pid),
        draft_uuid,
        Revision::INITIAL,
        "CreateAutomationDraft",
        json!({
            "entry_id": "auto.reconcile.invoices",
            "origin_kind": "manual",
            "supported_modes": ["replay"],
            "content": "{\"placeholder\":true}"
        }),
    );
    let c_rcpt = client
        .send_command(&create_draft_cmd)
        .await
        .expect("CreateAutomationDraft réussi");
    assert_eq!(c_rcpt.new_revision, Revision::new(1));

    let mut c_replay = create_draft_cmd;
    c_replay.request_id = req_id(210_001);
    assert_eq!(
        client
            .send_command(&c_replay)
            .await
            .expect("rejeu CreateAutomationDraft")
            .receipt_id,
        c_rcpt.receipt_id
    );

    let draft_proj: AutomationDraftProjection = decode_query(
        client
            .query(&qry_env(
                211,
                Some(pid),
                "GetAutomationDraft",
                json!({ "draft_id": draft_id, "revision": 1 }),
            ))
            .await
            .expect("GetAutomationDraft réussi"),
    );
    assert_eq!(draft_proj.origin_kind, AutomationDraftOrigin::Manual);
    assert_eq!(draft_proj.state, AutomationDraftState::Draft);

    let valid_content = sample_reconcile_template_draft("data/left.csv", "data/right.csv");
    let save_rcpt = client
        .send_command(&cmd_env(
            auth,
            212,
            212,
            Some(pid),
            draft_uuid,
            Revision::new(1),
            "SaveAutomationDraft",
            json!({
                "content": valid_content,
                "supported_modes": ["replay"],
                "reason": "Paramètres Q-20 complets"
            }),
        ))
        .await
        .expect("SaveAutomationDraft réussi");
    assert_eq!(save_rcpt.new_revision, Revision::new(2));

    // 3. ValidateAutomationDraft -> Validated (et blocage publication sans évaluation)
    let val_cmd = cmd_env(
        auth,
        213,
        213,
        Some(pid),
        draft_uuid,
        Revision::new(2),
        "ValidateAutomationDraft",
        json!({ "draft_id": draft_id, "draft_revision": 2 }),
    );
    let val_rcpt = client
        .send_command(&val_cmd)
        .await
        .expect("ValidateAutomationDraft réussi");
    assert_eq!(val_rcpt.new_revision, Revision::new(3));
    let vr_id = val_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("evaluation-report:"))
        .expect("result_ref evaluation-report")
        .to_owned();

    let pub_no_eval = client
        .send_command(&cmd_env(
            auth,
            214,
            214,
            Some(pid),
            draft_uuid,
            Revision::new(3),
            "PublishAutomationVersion",
            json!({
                "draft_id": draft_id,
                "draft_revision": 3,
                "validation_report_id": vr_id,
                "expected_previous_version": 0
            }),
        ))
        .await;
    let pub_err = remote_err(pub_no_eval);
    assert_eq!(pub_err.code, ErrorCode::ContractViolation);
    assert_eq!(pub_err.reason_code, Some(ReasonCode::EvidenceUnavailable));

    // Brouillon invalide ne peut pas devenir Validated ni être publié
    client
        .send_command(&cmd_env(
            auth,
            215,
            215,
            Some(pid),
            invalid_draft_uuid,
            Revision::INITIAL,
            "CreateAutomationDraft",
            json!({
                "entry_id": "auto.broken",
                "supported_modes": ["replay"],
                "content": "not valid json"
            }),
        ))
        .await
        .expect("brouillon invalide créé");
    client
        .send_command(&cmd_env(
            auth,
            216,
            216,
            Some(pid),
            invalid_draft_uuid,
            Revision::new(1),
            "ValidateAutomationDraft",
            json!({ "draft_id": invalid_draft_uuid.to_string(), "draft_revision": 1 }),
        ))
        .await
        .expect("ValidateAutomationDraft produit un rapport invalid");
    let invalid_draft_proj: AutomationDraftProjection = decode_query(
        client
            .query(&qry_env(
                217,
                Some(pid),
                "GetAutomationDraft",
                json!({ "draft_id": invalid_draft_uuid.to_string() }),
            ))
            .await
            .expect("GetAutomationDraft invalide"),
    );
    assert_eq!(invalid_draft_proj.state, AutomationDraftState::Draft);

    // 4. EvaluateAutomationDraft (refus cible réelle sans confirmation + refus replay+allowed_bounded + succès dry-run Q-20)
    let live_unconfirmed = client
        .send_command(&cmd_env(
            auth,
            218,
            218,
            Some(pid),
            draft_uuid,
            Revision::new(3),
            "EvaluateAutomationDraft",
            json!({
                "draft_id": draft_id,
                "template_id": "template.reconcile-csv",
                "draft_revision": 3,
                "automation_mode": "replay",
                "model_policy": "forbidden",
                "target": "live",
                "target_ref": "https://prod.example.local",
                "explicit_real_target_confirmed": false
            }),
        ))
        .await;
    assert_eq!(
        remote_err(live_unconfirmed).code,
        ErrorCode::ContractViolation
    );

    let replay_with_model = client
        .send_command(&cmd_env(
            auth,
            219,
            219,
            Some(pid),
            draft_uuid,
            Revision::new(3),
            "EvaluateAutomationDraft",
            json!({
                "draft_id": draft_id,
                "template_id": "template.reconcile-csv",
                "draft_revision": 3,
                "automation_mode": "replay",
                "model_policy": "allowed_bounded",
                "target": "fixture",
                "dry_run": true
            }),
        ))
        .await;
    assert_eq!(
        remote_err(replay_with_model).code,
        ErrorCode::ContractViolation
    );

    let eval_cmd = cmd_env(
        auth,
        220,
        220,
        Some(pid),
        draft_uuid,
        Revision::new(3),
        "EvaluateAutomationDraft",
        json!({
            "draft_id": draft_id,
            "template_id": "template.reconcile-csv",
            "draft_revision": 3,
            "data_revision_id": dr_1,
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
    );
    let eval_rcpt = client
        .send_command(&eval_cmd)
        .await
        .expect("EvaluateAutomationDraft dry-run Q-20 réussi");
    let eval_id = eval_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-evaluation:"))
        .expect("result_ref automation-evaluation")
        .to_owned();

    let mut eval_replay = eval_cmd.clone();
    eval_replay.request_id = req_id(220_001);
    assert_eq!(
        client
            .send_command(&eval_replay)
            .await
            .expect("rejeu EvaluateAutomationDraft")
            .receipt_id,
        eval_rcpt.receipt_id
    );
    let mut eval_conflict = eval_cmd;
    eval_conflict.request_id = req_id(220_002);
    eval_conflict.payload.insert("seed".to_owned(), json!(123));
    assert_eq!(
        remote_err(client.send_command(&eval_conflict).await).code,
        ErrorCode::IdempotencyConflict
    );

    let eval_proj: AutomationEvaluationProjection = decode_query(
        client
            .query(&qry_env(
                221,
                Some(pid),
                "GetAutomationEvaluation",
                json!({ "evaluation_id": eval_id }),
            ))
            .await
            .expect("GetAutomationEvaluation"),
    );
    assert_eq!(eval_proj.state, AutomationEvaluationState::Passed);
    assert_eq!(eval_proj.automation_mode, AutomationMode::Replay);
    assert_eq!(eval_proj.model_policy, ModelPolicy::Forbidden);
    assert_eq!(eval_proj.model_dispatch_count, 0);
    assert_eq!(eval_proj.target_category, EvaluationTargetCategory::Fixture);

    // 5. PublishAutomationVersion + GetAutomationVersion + SearchAutomations
    let pub_cmd = cmd_env(
        auth,
        222,
        222,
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
            "release_notes": "v1 initiale"
        }),
    );
    let pub_rcpt = client
        .send_command(&pub_cmd)
        .await
        .expect("PublishAutomationVersion réussi");
    assert_eq!(pub_rcpt.new_revision, Revision::new(1));
    let av_id = pub_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-version:"))
        .expect("result_ref automation-version")
        .to_owned();

    // Replay PublishAutomationVersion succeeds even though draft is now Published
    let mut pub_replay = pub_cmd;
    pub_replay.request_id = req_id(222_001);
    assert_eq!(
        client
            .send_command(&pub_replay)
            .await
            .expect("rejeu PublishAutomationVersion")
            .receipt_id,
        pub_rcpt.receipt_id
    );

    let av_proj: AutomationVersionProjection = decode_query(
        client
            .query(&qry_env(
                223,
                Some(pid),
                "GetAutomationVersion",
                json!({ "automation_version_id": av_id }),
            ))
            .await
            .expect("GetAutomationVersion par id"),
    );
    assert_eq!(av_proj.modes.len(), 1);
    let mode_entry = av_proj.modes.first().expect("mode replay présent");
    assert_eq!(mode_entry.automation_mode, AutomationMode::Replay);
    assert_eq!(mode_entry.model_policy, ModelPolicy::Forbidden);

    let av_by_entry: AutomationVersionProjection = decode_query(
        client
            .query(&qry_env(
                224,
                Some(pid),
                "GetAutomationVersion",
                json!({ "entry_id": "auto.reconcile.invoices", "version": 1 }),
            ))
            .await
            .expect("GetAutomationVersion par entry_id+version"),
    );
    assert_eq!(av_by_entry.automation_version_id, av_id);

    let search_res: SearchAutomationsResponse = decode_query(
        client
            .query(&qry_env(
                225,
                Some(pid),
                "SearchAutomations",
                json!({
                    "query": "reconcile.invoices",
                    "scope_kind": "project",
                    "mode": "replay",
                    "status": "published",
                    "page_size": 10
                }),
            ))
            .await
            .expect("SearchAutomations"),
    );
    assert_eq!(search_res.items.len(), 1);
    assert_eq!(
        search_res.items.first().map(|i| i.automation_id.as_str()),
        Some("auto.reconcile.invoices")
    );

    // 6. ValidateAutomationData (mode replay sans modèle, une seule attache possible)
    let val_data_cmd = cmd_env(
        auth,
        226,
        226,
        Some(pid),
        Uuid::from_u128(0xC204),
        Revision::INITIAL,
        "ValidateAutomationData",
        json!({
            "data_revision_id": dr_1,
            "automation_version_id": av_id,
            "automation_mode": "replay",
            "parameters": {
                "left_source": "data/left.csv",
                "right_source": "data/right.csv",
                "join_key": "id"
            }
        }),
    );
    let val_data_rcpt = client
        .send_command(&val_data_cmd)
        .await
        .expect("ValidateAutomationData réussi");
    let mut val_data_replay = val_data_cmd;
    val_data_replay.request_id = req_id(226_001);
    assert_eq!(
        client
            .send_command(&val_data_replay)
            .await
            .expect("rejeu ValidateAutomationData")
            .receipt_id,
        val_data_rcpt.receipt_id
    );

    let second_val_data = client
        .send_command(&cmd_env(
            auth,
            227,
            227,
            Some(pid),
            Uuid::from_u128(0xC204),
            Revision::INITIAL,
            "ValidateAutomationData",
            json!({
                "data_revision_id": dr_1,
                "automation_version_id": av_id,
                "automation_mode": "replay"
            }),
        ))
        .await;
    let svd_err = remote_err(second_val_data);
    assert_eq!(svd_err.code, ErrorCode::ContractViolation);
    assert_eq!(svd_err.reason_code, Some(ReasonCode::TerminalImmutable));

    // 7. LearnAutomation & RepairAutomation
    let learn_draft_id = Uuid::from_u128(0xC401);
    client
        .send_command(&cmd_env(
            auth,
            228,
            228,
            Some(pid),
            learn_draft_id,
            Revision::INITIAL,
            "LearnAutomation",
            json!({
                "draft_id": draft_id,
                "draft_revision": 4,
                "target_ref": "https://fixture.local/portal",
                "provenance_ref": "guided-recording",
                "model_policy": "allowed_bounded",
                "provider_profile_ref": "prof-local",
                "budget_micros": 0,
                "max_steps": 10
            }),
        ))
        .await
        .expect("LearnAutomation réussi");
    let learned_proj: AutomationDraftProjection = decode_query(
        client
            .query(&qry_env(
                229,
                Some(pid),
                "GetAutomationDraft",
                json!({ "draft_id": learn_draft_id.to_string() }),
            ))
            .await
            .expect("GetAutomationDraft learn"),
    );
    assert_eq!(learned_proj.origin_kind, AutomationDraftOrigin::Learn);

    let repair_draft_id = Uuid::from_u128(0xC402);
    client
        .send_command(&cmd_env(
            auth,
            230,
            230,
            Some(pid),
            repair_draft_id,
            Revision::INITIAL,
            "RepairAutomation",
            json!({
                "source_automation_version_id": av_id,
                "source_report_id": "inc-1",
                "incident_evidence_ids": [EvidenceId::from_u128(0xC409)],
                "mandate_ref": "mandate-1",
                "scope": "selector",
                "budget_micros": 0,
                "reason": "Sélecteur modifié"
            }),
        ))
        .await
        .expect("RepairAutomation réussi");
    let repaired_proj: AutomationDraftProjection = decode_query(
        client
            .query(&qry_env(
                231,
                Some(pid),
                "GetAutomationDraft",
                json!({ "draft_id": repair_draft_id.to_string() }),
            ))
            .await
            .expect("GetAutomationDraft repair"),
    );
    assert_eq!(repaired_proj.origin_kind, AutomationDraftOrigin::Repair);
    assert_eq!(
        repaired_proj.source_automation_version_id.as_deref(),
        Some(av_id.as_str())
    );

    // 8. DeprecateAutomationVersion -> RevokeAutomationVersion -> TerminalImmutable
    let dep_rcpt = client
        .send_command(&cmd_env(
            auth,
            232,
            232,
            Some(pid),
            draft_uuid,
            Revision::new(1),
            "DeprecateAutomationVersion",
            json!({
                "automation_version_id": av_id,
                "reason": "remplacée par v2"
            }),
        ))
        .await
        .expect("DeprecateAutomationVersion réussi");
    assert_eq!(dep_rcpt.new_revision, Revision::new(2));

    let rev_rcpt = client
        .send_command(&cmd_env(
            auth,
            233,
            233,
            Some(pid),
            draft_uuid,
            Revision::new(2),
            "RevokeAutomationVersion",
            json!({
                "automation_version_id": av_id,
                "reason": "contrat expiré"
            }),
        ))
        .await
        .expect("RevokeAutomationVersion réussi");
    assert_eq!(rev_rcpt.new_revision, Revision::new(3));

    let dep_after_rev = client
        .send_command(&cmd_env(
            auth,
            234,
            234,
            Some(pid),
            draft_uuid,
            Revision::new(3),
            "DeprecateAutomationVersion",
            json!({
                "automation_version_id": av_id,
                "reason": "retour en arrière interdit"
            }),
        ))
        .await;
    let dar_err = remote_err(dep_after_rev);
    assert_eq!(dar_err.code, ErrorCode::ContractViolation);
    assert_eq!(dar_err.reason_code, Some(ReasonCode::TerminalImmutable));

    handle
        .shutdown_graceful("automations 3bc ok")
        .await
        .expect("arrêt propre");
}

#[tokio::test]
async fn t_3bc_scope_denied_and_closed_dtos_across_all_26_ops() {
    let data = local_test_dir("3bc-scope-data").expect("dir data");
    let rdv = local_test_dir("3bc-scope-rdv").expect("dir rdv");
    let proj_root = local_test_dir("3bc-scope-proj").expect("dir proj");
    std::fs::set_permissions(rdv.path(), PermissionsExt::from_mode(0o700)).expect("chmod");
    std::fs::create_dir_all(proj_root.path().join("data")).expect("mkdir");
    std::fs::write(
        proj_root.path().join("data/left.csv"),
        b"id,label,amount\n1,A,10\n",
    )
    .expect("csv");
    std::fs::write(
        proj_root.path().join("data/right.csv"),
        b"id,label,amount\n1,A,10\n",
    )
    .expect("csv");

    let run_seed = seed_run_control_fixture(data.path()).await;
    let allowed_pid = ProjectId::from_u128(0xD101);
    let forbidden_pid = run_seed.pid;

    let (handle, mut admin) = start_daemon_with_verifier(
        data.path(),
        rdv.path(),
        Some(Arc::new(ScopedTestAuthVerifier {
            allowed_project: allowed_pid,
        })),
    )
    .await;
    let auth = admin.hello().authority_generation;

    create_project(&mut admin, auth, allowed_pid, 300, "Allowed Project", None).await;
    admin
        .send_command(&cmd_env(
            auth,
            301,
            301,
            Some(forbidden_pid),
            forbidden_pid.as_uuid(),
            Revision::new(1),
            "ReviseProject",
            json!({
                "name": "Forbidden Project",
                "description": "scoped out",
                "weight": 2,
                "primary_root_path": proj_root.path().display().to_string(),
                "sources": [],
                "repositories": [],
                "settings_json": {}
            }),
        ))
        .await
        .expect("ReviseProject forbidden root");

    // Admin seeds resources inside forbidden_pid across workflow/simulation/data/automation
    let wf_draft = DraftId::from_u128(0xD201);
    let wf_report = Uuid::from_u128(0xD202);
    admin
        .send_command(&cmd_env(
            auth,
            302,
            302,
            Some(forbidden_pid),
            wf_draft.as_uuid(),
            Revision::INITIAL,
            "DraftWorkflowFromIntent",
            json!({ "intent_text": "Workflow confidentiel", "target_workflow_id": "wf.secret" }),
        ))
        .await
        .expect("draft workflow");
    admin
        .send_command(&cmd_env(
            auth,
            303,
            303,
            Some(forbidden_pid),
            wf_report,
            Revision::INITIAL,
            "ValidateWorkflowDraft",
            json!({ "draft_id": wf_draft, "draft_revision": 1, "catalogue_snapshot_ref": null }),
        ))
        .await
        .expect("validate wf");
    let sim_rcpt = admin
        .send_command(&cmd_env(
            auth,
            304,
            304,
            Some(forbidden_pid),
            wf_draft.as_uuid(),
            Revision::INITIAL,
            "SimulateWorkflow",
            json!({ "draft_id": wf_draft, "validation_report_id": wf_report.to_string(), "max_paths": 4 }),
        ))
        .await
        .expect("simulate wf");
    let sim_id = sim_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("workflow-simulation:"))
        .expect("sim id")
        .to_owned();

    let dr_rcpt = admin
        .send_command(&cmd_env(
            auth,
            305,
            305,
            Some(forbidden_pid),
            Uuid::from_u128(0xD203),
            Revision::INITIAL,
            "ImportAutomationData",
            json!({ "source": { "kind": "project_file", "path": "data/left.csv" } }),
        ))
        .await
        .expect("import forbidden");
    let dr_id = dr_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-data:"))
        .expect("dr id")
        .to_owned();

    let auto_draft_uuid = Uuid::from_u128(0xD204);
    let auto_draft_id = auto_draft_uuid.to_string();
    admin
        .send_command(&cmd_env(
            auth,
            306,
            306,
            Some(forbidden_pid),
            auto_draft_uuid,
            Revision::INITIAL,
            "CreateAutomationDraft",
            json!({
                "entry_id": "auto.secret",
                "supported_modes": ["replay"],
                "content": sample_reconcile_template_draft("data/left.csv", "data/right.csv")
            }),
        ))
        .await
        .expect("create auto draft");
    admin
        .send_command(&cmd_env(
            auth,
            307,
            307,
            Some(forbidden_pid),
            auto_draft_uuid,
            Revision::new(1),
            "ValidateAutomationDraft",
            json!({ "draft_id": auto_draft_id, "draft_revision": 1 }),
        ))
        .await
        .expect("validate auto");
    let eval_rcpt = admin
        .send_command(&cmd_env(
            auth,
            308,
            308,
            Some(forbidden_pid),
            auto_draft_uuid,
            Revision::new(2),
            "EvaluateAutomationDraft",
            json!({
                "draft_id": auto_draft_id,
                "template_id": "template.reconcile-csv",
                "draft_revision": 2,
                "automation_mode": "replay",
                "model_policy": "forbidden",
                "target": "fixture",
                "dry_run": true
            }),
        ))
        .await
        .expect("eval auto");
    let eval_id = eval_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-evaluation:"))
        .expect("eval id")
        .to_owned();
    let pub_rcpt = admin
        .send_command(&cmd_env(
            auth,
            309,
            309,
            Some(forbidden_pid),
            auto_draft_uuid,
            Revision::new(2),
            "PublishAutomationVersion",
            json!({ "draft_id": auto_draft_id, "draft_revision": 2, "evaluation_id": eval_id }),
        ))
        .await
        .expect("pub auto");
    let av_id = pub_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-version:"))
        .expect("av id")
        .to_owned();

    // Connect restricted client allowed ONLY on allowed_pid
    let scoped_cfg =
        ClientConfig::new(handle.socket_path().to_path_buf(), ClientKind::Cli, "0.1.0")
            .with_capabilities(vec!["scope:restricted".to_owned()]);
    let mut scoped = UnleashClient::connect(scoped_cfg)
        .await
        .expect("client restreint connecté");

    // ScopeDenied on queries by ID even when project_id = None or claimed allowed_pid
    for (qname, qpayload) in [
        ("GetWorkflowSimulation", json!({ "simulation_id": sim_id })),
        ("GetAutomationDraft", json!({ "draft_id": auto_draft_id })),
        (
            "GetAutomationVersion",
            json!({ "automation_version_id": av_id }),
        ),
        (
            "GetAutomationEvaluation",
            json!({ "evaluation_id": eval_id }),
        ),
        (
            "GetAutomationDataRevision",
            json!({ "data_revision_id": dr_id }),
        ),
        (
            "GetWorkflowVersion",
            json!({ "workflow_version_id": "wv-run-seed" }),
        ),
    ] {
        for qpid in [None, Some(allowed_pid), Some(forbidden_pid)] {
            let err = remote_err(
                scoped
                    .query(&qry_env(400, qpid, qname, qpayload.clone()))
                    .await,
            );
            assert_eq!(
                err.code,
                ErrorCode::ScopeDenied,
                "{qname} avec project_id={qpid:?} doit renvoyer ScopeDenied"
            );
            assert_eq!(err.reason_code, Some(ReasonCode::AccessDenied));
        }
    }

    // ListWorkflows(None) & SearchAutomations(None) ne doivent jamais fuiter les ressources de forbidden_pid
    let listed: ListWorkflowsResponse = decode_query(
        scoped
            .query(&qry_env(401, None, "ListWorkflows", json!({})))
            .await
            .expect("ListWorkflows scoped"),
    );
    assert!(
        !listed
            .items
            .iter()
            .any(|i| i.workflow_version_id == "wv-run-seed" || i.workflow_id == "wf.secret"),
        "aucune fuite inter-projet dans ListWorkflows"
    );
    let searched: SearchAutomationsResponse = decode_query(
        scoped
            .query(&qry_env(402, None, "SearchAutomations", json!({})))
            .await
            .expect("SearchAutomations scoped"),
    );
    assert!(
        !searched
            .items
            .iter()
            .any(|i| i.automation_id == "auto.secret"),
        "aucune fuite inter-projet dans SearchAutomations"
    );

    // ScopeDenied sur les commandes pointant des ressources de forbidden_pid tout en déclarant allowed_pid!
    for (seq, cname, agg, rev, cpayload) in [
        (
            410,
            "PauseRun",
            run_seed.clean_run.as_uuid(),
            Revision::new(1),
            json!({ "run_id": run_seed.clean_run, "reason": "hack" }),
        ),
        (
            411,
            "ResumeRun",
            run_seed.clean_run.as_uuid(),
            Revision::new(1),
            json!({ "run_id": run_seed.clean_run, "reason": "hack" }),
        ),
        (
            412,
            "CancelRun",
            run_seed.clean_run.as_uuid(),
            Revision::new(1),
            json!({ "run_id": run_seed.clean_run, "reason": "hack" }),
        ),
        (
            413,
            "AcceptStep",
            run_seed.clean_step.as_uuid(),
            Revision::new(1),
            json!({ "step_id": run_seed.clean_step, "reason": "hack" }),
        ),
        (
            414,
            "NormalizeWorkflowDraft",
            wf_draft.as_uuid(),
            Revision::new(1),
            json!({ "draft_id": wf_draft }),
        ),
        (
            415,
            "SimulateWorkflow",
            wf_draft.as_uuid(),
            Revision::INITIAL,
            json!({ "draft_id": wf_draft, "validation_report_id": wf_report.to_string(), "max_paths": 2 }),
        ),
        (
            416,
            "SaveAutomationDraft",
            auto_draft_uuid,
            Revision::new(2),
            json!({ "content": "{}" }),
        ),
        (
            417,
            "ValidateAutomationDraft",
            auto_draft_uuid,
            Revision::new(2),
            json!({ "draft_id": auto_draft_id }),
        ),
        (
            418,
            "EvaluateAutomationDraft",
            auto_draft_uuid,
            Revision::new(2),
            json!({ "draft_id": auto_draft_id, "target": "fixture" }),
        ),
        (
            419,
            "PublishAutomationVersion",
            auto_draft_uuid,
            Revision::new(2),
            json!({ "draft_id": auto_draft_id }),
        ),
        (
            420,
            "DeprecateAutomationVersion",
            auto_draft_uuid,
            Revision::new(1),
            json!({ "automation_version_id": av_id, "reason": "hack" }),
        ),
        (
            421,
            "RevokeAutomationVersion",
            auto_draft_uuid,
            Revision::new(1),
            json!({ "automation_version_id": av_id, "reason": "hack" }),
        ),
        (
            422,
            "RepairAutomation",
            Uuid::from_u128(0xD901),
            Revision::INITIAL,
            json!({ "source_automation_version_id": av_id, "reason": "hack" }),
        ),
        (
            423,
            "ValidateAutomationData",
            Uuid::from_u128(0xD902),
            Revision::INITIAL,
            json!({ "data_revision_id": dr_id, "automation_version_id": av_id, "automation_mode": "replay" }),
        ),
        (
            424,
            "LearnAutomation",
            Uuid::from_u128(0xD903),
            Revision::INITIAL,
            json!({ "draft_id": auto_draft_id, "target_ref": "https://x.local", "model_policy": "allowed_bounded" }),
        ),
    ] {
        let err = remote_err(
            scoped
                .send_command(&cmd_env(
                    auth,
                    seq,
                    seq,
                    Some(allowed_pid),
                    agg,
                    rev,
                    cname,
                    cpayload,
                ))
                .await,
        );
        assert_eq!(
            err.code,
            ErrorCode::ScopeDenied,
            "{cname} usurpant allowed_pid pour ressource de forbidden_pid doit être refusé ScopeDenied"
        );
    }

    // Also direct forbidden_pid on DraftWorkflowFromIntent / CreateAutomationDraft / LearnAutomation / ImportAutomationData
    for (seq, cname, agg, cpayload) in [
        (
            430,
            "DraftWorkflowFromIntent",
            Uuid::from_u128(0xD910),
            json!({ "intent_text": "x" }),
        ),
        (
            431,
            "CreateAutomationDraft",
            Uuid::from_u128(0xD911),
            json!({ "entry_id": "x" }),
        ),
        (
            432,
            "LearnAutomation",
            Uuid::from_u128(0xD912),
            json!({ "target_ref": "https://x.local", "model_policy": "allowed_bounded" }),
        ),
        (
            433,
            "ImportAutomationData",
            Uuid::from_u128(0xD913),
            json!({ "source": { "kind": "project_file", "path": "data/left.csv" } }),
        ),
    ] {
        let err = remote_err(
            scoped
                .send_command(&cmd_env(
                    auth,
                    seq,
                    seq,
                    Some(forbidden_pid),
                    agg,
                    Revision::INITIAL,
                    cname,
                    cpayload,
                ))
                .await,
        );
        assert_eq!(
            err.code,
            ErrorCode::ScopeDenied,
            "{cname} sur forbidden_pid -> ScopeDenied"
        );
    }

    // Closed DTO checks: unknown field rejected across query & command samples
    for (qname, qpayload) in [
        ("ListWorkflows", json!({ "unknown": true })),
        (
            "GetWorkflowVersion",
            json!({ "workflow_version_id": "x", "unknown": true }),
        ),
        (
            "GetWorkflowSimulation",
            json!({ "simulation_id": "x", "unknown": true }),
        ),
        ("SearchAutomations", json!({ "unknown": true })),
        (
            "GetAutomationDraft",
            json!({ "draft_id": "x", "unknown": true }),
        ),
        (
            "GetAutomationVersion",
            json!({ "automation_version_id": "x", "unknown": true }),
        ),
        (
            "GetAutomationEvaluation",
            json!({ "evaluation_id": "x", "unknown": true }),
        ),
        (
            "GetAutomationDataRevision",
            json!({ "data_revision_id": "x", "unknown": true }),
        ),
    ] {
        let err = remote_err(
            admin
                .query(&qry_env(500, Some(allowed_pid), qname, qpayload))
                .await,
        );
        assert_eq!(
            err.code,
            ErrorCode::InvalidArgument,
            "{qname} doit refuser champ inconnu"
        );
    }
    for (seq, cname) in [
        (510, "DraftWorkflowFromIntent"),
        (511, "NormalizeWorkflowDraft"),
        (512, "SimulateWorkflow"),
        (513, "PauseRun"),
        (514, "ResumeRun"),
        (515, "CancelRun"),
        (516, "AcceptStep"),
        (517, "CreateAutomationDraft"),
        (518, "SaveAutomationDraft"),
        (519, "ValidateAutomationDraft"),
        (520, "EvaluateAutomationDraft"),
        (521, "PublishAutomationVersion"),
        (522, "DeprecateAutomationVersion"),
        (523, "RevokeAutomationVersion"),
        (524, "LearnAutomation"),
        (525, "RepairAutomation"),
        (526, "ImportAutomationData"),
        (527, "ValidateAutomationData"),
    ] {
        let err = remote_err(
            admin
                .send_command(&cmd_env(
                    auth,
                    seq,
                    seq,
                    Some(allowed_pid),
                    Uuid::from_u128(0xD990 + seq),
                    Revision::INITIAL,
                    cname,
                    json!({ "unexpected_field": "DO_NOT_ECHO" }),
                ))
                .await,
        );
        assert_eq!(
            err.code,
            ErrorCode::InvalidArgument,
            "{cname} doit refuser champ inconnu"
        );
    }

    handle
        .shutdown_graceful("scope 3bc ok")
        .await
        .expect("arrêt propre");
}
