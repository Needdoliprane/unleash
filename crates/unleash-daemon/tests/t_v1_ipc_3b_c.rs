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

// T-F006-003 / REQ-COMP-003: Removing the daemon catalogue or confusing publication
// support with a runtime implementation must fail through the real IPC query.
#[tokio::test]
async fn t_f006_003_empty_workflow_list_exposes_read_only_qualified_action_catalogue() {
    let root = local_test_dir("action-catalogue").expect("local catalogue test directory");
    let (handle, mut client) = start_daemon_with_verifier(
        &root.path().join("data"),
        &root.path().join("rendezvous"),
        None,
    )
    .await;
    let query = qry_env(
        980,
        None,
        "ListWorkflows",
        json!({"visibility": "draft", "page_size": 1}),
    );
    let before = client.query(&query).await.expect("empty draft list");
    let result = serde_json::to_value(&before).expect("serializable catalogue response");
    assert_eq!(result.pointer("/result/items"), Some(&json!([])));
    let catalogue = result
        .pointer("/result/action_catalogue")
        .and_then(Value::as_array)
        .expect("catalogue available before any draft exists");
    let observation = catalogue
        .iter()
        .find(|item| item["operation_id"] == "demo.data.observe")
        .expect("real local observation action");
    assert_eq!(observation["operation_version"], json!(1));
    assert_eq!(
        observation["execution_support"],
        json!("qualified_local_replay")
    );
    let publication_only = catalogue
        .iter()
        .find(|item| item["operation_id"] == "workflow.input.acquire")
        .expect("publication catalogue action");
    assert_eq!(
        publication_only["execution_support"],
        json!("publication_only")
    );
    let render = catalogue
        .iter()
        .find(|item| item["operation_id"] == "demo.data.render")
        .expect("render availability is explicit");
    assert_eq!(render["execution_support"], json!("unavailable"));
    assert!(
        !render["unavailable_reason"]
            .as_str()
            .expect("observed restriction")
            .is_empty()
    );
    assert!(
        !catalogue
            .iter()
            .any(|item| item["operation_id"] == "workflow.clarify.specify")
    );
    assert!(
        !catalogue
            .iter()
            .any(|item| item["operation_id"] == "shell.execute")
    );
    let after = client.query(&query).await.expect("repeated read-only list");
    assert_eq!(
        before.watermark, after.watermark,
        "catalogue read writes no event"
    );
    assert_eq!(
        before.result, after.result,
        "stable catalogue independent of pagination"
    );
    handle
        .shutdown_graceful("action catalogue test")
        .await
        .expect("shutdown");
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

async fn issue_f009_discovery_receipt(
    client: &mut UnleashClient,
    auth: AuthorityGeneration,
    pid: ProjectId,
    seq_base: u128,
    agg_seed: u128,
) -> String {
    let intent_rcpt = client
        .send_command(&cmd_env(
            auth,
            seq_base,
            seq_base,
            Some(pid),
            Uuid::from_u128(agg_seed),
            Revision::INITIAL,
            "DeclareWorkIntent",
            json!({
                "category": "technical_resource",
                "objective": "Qualification automatisation F009",
                "mission_id": null,
                "constraints": [],
                "deadline_at": null
            }),
        ))
        .await
        .expect("DeclareWorkIntent réussi");

    let discover_rcpt = client
        .send_command(&cmd_env(
            auth,
            seq_base + 1,
            seq_base + 1,
            Some(pid),
            Uuid::from_u128(agg_seed + 1),
            Revision::INITIAL,
            "DiscoverResources",
            json!({
                "intent_id": intent_rcpt.aggregate_id,
                "intent_revision": intent_rcpt.new_revision,
                "resource_kinds": ["technical_resource"],
                "query": "automation f009",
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
        .expect("DiscoverResources réussi");

    let page_resp = client
        .query(&qry_env(
            seq_base + 2,
            Some(pid),
            "GetCommandReceipt",
            json!({
                "command_id": discover_rcpt.command_id,
                "result_ref": discover_rcpt.result_ref.clone().expect("result_ref discovery")
            }),
        ))
        .await
        .expect("GetCommandReceipt discovery");
    let query_id: Uuid = serde_json::from_value(
        page_resp
            .result
            .get("query_id")
            .cloned()
            .expect("query_id présent"),
    )
    .expect("query_id UUID");
    let catalog_revision = page_resp
        .result
        .get("catalog_revision")
        .and_then(Value::as_u64)
        .expect("catalog_revision présente");

    let decision_rcpt = client
        .send_command(&cmd_env(
            auth,
            seq_base + 3,
            seq_base + 3,
            Some(pid),
            Uuid::from_u128(agg_seed + 2),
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
                "justification": "Aucun doublon dans le registre projet",
                "target_resource_id": null,
                "target_version_ref": null,
                "supersedes_receipt_id": null,
                "creation_use_id": null,
                "expected_catalog_revision": catalog_revision
            }),
        ))
        .await
        .expect("RecordDiscoveryDecision réussi");

    decision_rcpt
        .result_ref
        .expect("result_ref discovery_receipt_id")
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
            tx.execute(
                "INSERT INTO evidence
                 (evidence_id, kind, run_id, object_hash, producer_id, observed_at_ms, schema_version, availability)
                 VALUES (?1, 'observation', ?2, ?3, ?4, ?5, 1, 'available')",
                params![
                    EvidenceId::from_u128(0xB201).to_string(),
                    clean_run.to_string(),
                    obj_hash.as_prefixed_str(),
                    actor,
                    t,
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

fn assert_csv_validation_report(
    revision: &Value,
    receipt_ref: &str,
    data_revision_id: &str,
    automation_version_id: &str,
    automation_mode: &str,
) {
    let report_id = receipt_ref
        .strip_prefix("evaluation-report:")
        .expect("validation receipt identifies an evaluation report");
    assert!(
        report_id.starts_with("aer-data-"),
        "retain the actual CSV validation producer namespace"
    );
    assert_eq!(
        revision.get("validation_report_id"),
        Some(&json!(report_id))
    );
    let report = revision
        .get("validation_report")
        .expect("validated CSV revision includes its sealed report");
    let hash = report
        .get("content_hash")
        .and_then(Value::as_str)
        .expect("report content hash");
    let _: Sha256Digest = hash.parse().expect("valid SHA-256 report digest");
    let created_at_ms = report
        .get("created_at_ms")
        .and_then(Value::as_i64)
        .expect("report timestamp");
    assert!(created_at_ms > 0);
    assert_eq!(
        report,
        &json!({
            "schema_version": 1,
            "evaluation_report_id": report_id,
            "subject_kind": "automation_data_revision",
            "subject_id": data_revision_id,
            "judge_policy": "deterministic.csv.v1",
            "result": "valid",
            "content_hash": hash,
            "created_at_ms": created_at_ms,
            "validated_binding": {
                "schema_version": 1,
                "automation_version_id": automation_version_id,
                "automation_mode": automation_mode,
                "model_policy": "forbidden"
            }
        }),
        "the public summary is closed and retains the exact validated binding"
    );
    let summary = report.to_string();
    for raw_data in [
        "Facture A",
        "Facture B",
        "id,label,amount",
        "id;label;amount",
    ] {
        assert!(
            !summary.contains(raw_data),
            "summary must not expose CSV rows"
        );
    }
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

    let revision_response = client
        .query(&qry_env(
            205,
            Some(pid),
            "GetAutomationDataRevision",
            json!({ "data_revision_id": dr_1 }),
        ))
        .await
        .expect("GetAutomationDataRevision par data_revision_id");
    assert_eq!(
        revision_response.result.get("validation_report"),
        Some(&Value::Null),
        "unvalidated revision explicitly has no sealed report"
    );
    let rev_proj: AutomationDataRevisionProjection = decode_query(revision_response);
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

    let pid = ProjectId::from_u128(0xC101);
    let (handle, mut client) = start_daemon_with_verifier(
        data.path(),
        rdv.path(),
        Some(Arc::new(ScopedTestAuthVerifier {
            allowed_project: pid,
        })),
    )
    .await;
    let auth = client.hello().authority_generation;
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

    // 2. CreateAutomationDraft (avec reçu F009 réel) + GetAutomationDraft + SaveAutomationDraft
    let disc_receipt_id =
        issue_f009_discovery_receipt(&mut client, auth, pid, 200_100, 0xF101).await;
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
            "discovery_receipt_id": disc_receipt_id,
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

    let validated_revision = client
        .query(&qry_env(
            226_010,
            Some(pid),
            "GetAutomationDataRevision",
            json!({ "data_revision_id": dr_1 }),
        ))
        .await
        .expect("read publicly validated CSV revision")
        .result;
    assert_csv_validation_report(
        &validated_revision,
        val_data_rcpt
            .result_ref
            .as_deref()
            .expect("CSV report receipt"),
        &dr_1,
        &av_id,
        "replay",
    );
    let mut scoped = UnleashClient::connect(
        ClientConfig::new(handle.socket_path().to_path_buf(), ClientKind::Cli, "0.1.0")
            .with_capabilities(vec!["scope:restricted".to_owned()]),
    )
    .await
    .expect("project-scoped CSV reader");
    assert_eq!(
        scoped
            .query(&qry_env(
                226_011,
                Some(pid),
                "GetAutomationDataRevision",
                json!({ "data_revision_id": dr_1 }),
            ))
            .await
            .expect("normal project read includes the same report")
            .result,
        validated_revision
    );
    let foreign_pid = ProjectId::from_u128(0xC102);
    for (reader, expected) in [
        (&mut client, ErrorCode::NotFoundOrHidden),
        (&mut scoped, ErrorCode::ScopeDenied),
    ] {
        assert_eq!(
            remote_err(
                reader
                    .query(&qry_env(
                        226_012,
                        Some(foreign_pid),
                        "GetAutomationDataRevision",
                        json!({ "data_revision_id": dr_1 }),
                    ))
                    .await
            )
            .code,
            expected,
            "report remains subject to project scope"
        );
    }
    for (payload, expected) in [
        (
            json!({ "data_revision_id": "dr-unknown-csv-report" }),
            ErrorCode::NotFoundOrHidden,
        ),
        (
            json!({ "data_revision_id": dr_1, "unexpected": true }),
            ErrorCode::InvalidArgument,
        ),
    ] {
        assert_eq!(
            remote_err(
                client
                    .query(&qry_env(
                        226_013,
                        Some(pid),
                        "GetAutomationDataRevision",
                        payload,
                    ))
                    .await
            )
            .code,
            expected,
            "ordinary lookup and closed payload errors remain errors"
        );
    }
    drop(scoped);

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
                "source_report_id": vr_id,
                "incident_evidence_ids": [],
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

    let forbidden_disc =
        issue_f009_discovery_receipt(&mut admin, auth, forbidden_pid, 306_100, 0xF201).await;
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
                "discovery_receipt_id": forbidden_disc,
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

    // ScopeDenied on explicit forbidden_pid; NotFoundOrHidden (identical to absent ID) for None / Some(allowed_pid)
    let missing_uuid = Uuid::from_u128(0xFFFF_FFFF_9999);
    for (qname, qpayload, missing_payload) in [
        (
            "GetWorkflowSimulation",
            json!({ "simulation_id": sim_id }),
            json!({ "simulation_id": "sim-missing-DO_NOT_ECHO" }),
        ),
        (
            "GetAutomationDraft",
            json!({ "draft_id": auto_draft_id }),
            json!({ "draft_id": missing_uuid.to_string() }),
        ),
        (
            "GetAutomationVersion",
            json!({ "automation_version_id": av_id }),
            json!({ "automation_version_id": "av-missing-DO_NOT_ECHO" }),
        ),
        (
            "GetAutomationEvaluation",
            json!({ "evaluation_id": eval_id }),
            json!({ "evaluation_id": "eval-missing-DO_NOT_ECHO" }),
        ),
        (
            "GetAutomationDataRevision",
            json!({ "data_revision_id": dr_id }),
            json!({ "data_revision_id": "dr-missing-DO_NOT_ECHO" }),
        ),
        (
            "GetWorkflowVersion",
            json!({ "workflow_version_id": "wv-run-seed" }),
            json!({ "workflow_version_id": "wv-missing-DO_NOT_ECHO" }),
        ),
    ] {
        let err_forbidden = remote_err(
            scoped
                .query(&qry_env(400, Some(forbidden_pid), qname, qpayload.clone()))
                .await,
        );
        assert_eq!(
            err_forbidden.code,
            ErrorCode::ScopeDenied,
            "{qname} avec project_id=forbidden_pid doit renvoyer ScopeDenied"
        );
        assert_eq!(err_forbidden.reason_code, Some(ReasonCode::AccessDenied));

        for qpid in [None, Some(allowed_pid)] {
            let err_hidden = remote_err(
                scoped
                    .query(&qry_env(400, qpid, qname, qpayload.clone()))
                    .await,
            );
            let err_missing = remote_err(
                scoped
                    .query(&qry_env(400, qpid, qname, missing_payload.clone()))
                    .await,
            );
            assert_eq!(
                err_hidden.code,
                ErrorCode::NotFoundOrHidden,
                "{qname} avec project_id={qpid:?} doit masquer l'existence (NotFoundOrHidden)"
            );
            assert_eq!(err_missing.code, ErrorCode::NotFoundOrHidden);
            assert_eq!(err_hidden.message, err_missing.message);
            assert!(!err_missing.message.contains("DO_NOT_ECHO"));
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

    // NotFoundOrHidden sur les commandes pointant des ressources de forbidden_pid tout en déclarant allowed_pid!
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
            ErrorCode::NotFoundOrHidden,
            "{cname} usurpant allowed_pid pour ressource de forbidden_pid doit renvoyer NotFoundOrHidden"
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
        assert!(!err.message.contains("DO_NOT_ECHO"));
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
        assert!(
            !err.message.contains("DO_NOT_ECHO"),
            "{cname} ne doit jamais réémettre les chaînes client dans IpcError"
        );
    }

    handle
        .shutdown_graceful("scope 3bc ok")
        .await
        .expect("arrêt propre");
}

fn sample_v1_2_workflow_draft(model_policy: &str, max_cost_microusd: u64) -> String {
    serde_json::to_string_pretty(&json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.v12.eval",
        "version": 1,
        "name": "Workflow v1.2 déterministe",
        "description": "Test évaluation réelle v1.2",
        "model_policy": model_policy,
        "bindings": {},
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": 10,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": max_cost_microusd,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "step_observe",
            "kind": "action",
            "operation": { "id": "demo.data.observe", "version": 1 },
            "contract_profile": { "id": "demo.contract.observe", "version": 1 },
            "scope_key": "implementation",
            "inputs": {},
            "timeout_seconds": 30,
            "max_attempts": 1,
            "retry_policy": "never"
        },
        "completion": {
            "success_when": {
                "op": "eq",
                "path": "/results/step_observe/status",
                "value": "succeeded"
            }
        }
    }))
    .expect("JSON v1.2 valide")
}

#[tokio::test]
async fn t_3bc_f009_publication_eval_cleanup_and_save_cas_guards() {
    let data = local_test_dir("3bc-guards-data").expect("dir data");
    let rdv = local_test_dir("3bc-guards-rdv").expect("dir rdv");
    let proj_root = local_test_dir("3bc-guards-proj").expect("dir proj");
    std::fs::set_permissions(rdv.path(), PermissionsExt::from_mode(0o700)).expect("chmod");
    std::fs::create_dir_all(proj_root.path().join("data")).expect("mkdir");
    std::fs::write(
        proj_root.path().join("data/left.csv"),
        b"id,label,amount\n1,A,100\n",
    )
    .expect("write left");
    std::fs::write(
        proj_root.path().join("data/right_diff.csv"),
        b"id,label,amount\n1,B,100\n",
    )
    .expect("write right_diff");
    std::fs::write(proj_root.path().join("bad.csv"), b"id\n\"unterminated").expect("write bad");

    let (handle, mut client) = start_daemon_with_verifier(data.path(), rdv.path(), None).await;
    let auth = client.hello().authority_generation;
    let pid_a = ProjectId::from_u128(0xE101);
    let pid_b = ProjectId::from_u128(0xE102);
    let root_str = proj_root.path().display().to_string();
    create_project(&mut client, auth, pid_a, 600, "Proj A", Some(&root_str)).await;
    create_project(&mut client, auth, pid_b, 601, "Proj B", Some(&root_str)).await;

    // 1. ImportAutomationData échoue sur bad.csv -> 0 source_bindings orpheline
    let bad_imp = client
        .send_command(&cmd_env(
            auth,
            602,
            602,
            Some(pid_a),
            Uuid::from_u128(0xE201),
            Revision::INITIAL,
            "ImportAutomationData",
            json!({ "source": { "kind": "project_file", "path": "bad.csv" } }),
        ))
        .await;
    assert_eq!(remote_err(bad_imp).code, ErrorCode::InvalidArgument);

    let imp_left = client
        .send_command(&cmd_env(
            auth,
            603,
            603,
            Some(pid_a),
            Uuid::from_u128(0xE202),
            Revision::INITIAL,
            "ImportAutomationData",
            json!({ "source": { "kind": "project_file", "path": "data/left.csv" } }),
        ))
        .await
        .expect("import left");
    let dr_left = imp_left
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-data:"))
        .expect("dr_left")
        .to_owned();

    // 2. Brouillon sans discovery_receipt_id -> Evaluate fail + Publish blocked (DiscoveryRequired)
    let no_disc_uuid = Uuid::from_u128(0xE301);
    let no_disc_id = no_disc_uuid.to_string();
    let draft_content = sample_reconcile_template_draft("data/left.csv", "data/right_diff.csv");
    client
        .send_command(&cmd_env(
            auth,
            604,
            604,
            Some(pid_a),
            no_disc_uuid,
            Revision::INITIAL,
            "CreateAutomationDraft",
            json!({
                "entry_id": "auto.no.disc",
                "supported_modes": ["replay"],
                "content": draft_content.clone()
            }),
        ))
        .await
        .expect("create no_disc draft");

    // SaveAutomationDraft en RevisionConflict ne doit PAS retirer la ref CAS vivante du brouillon
    let save_conflict = client
        .send_command(&cmd_env(
            auth,
            605,
            605,
            Some(pid_a),
            no_disc_uuid,
            Revision::new(99),
            "SaveAutomationDraft",
            json!({ "content": draft_content, "supported_modes": ["replay"] }),
        ))
        .await;
    assert_eq!(remote_err(save_conflict).code, ErrorCode::RevisionConflict);

    client
        .send_command(&cmd_env(
            auth,
            606,
            606,
            Some(pid_a),
            no_disc_uuid,
            Revision::new(1),
            "ValidateAutomationDraft",
            json!({ "draft_id": no_disc_id, "draft_revision": 1 }),
        ))
        .await
        .expect("validate no_disc");

    // Échec EvaluateAutomationDraft en RevisionConflict ne doit laisser aucun run/mission/version
    let bad_eval = client
        .send_command(&cmd_env(
            auth,
            607,
            607,
            Some(pid_a),
            no_disc_uuid,
            Revision::new(99),
            "EvaluateAutomationDraft",
            json!({
                "draft_id": no_disc_id,
                "draft_revision": 99,
                "template_id": "template.reconcile-csv",
                "automation_mode": "replay",
                "model_policy": "forbidden",
                "target": "fixture"
            }),
        ))
        .await;
    assert_eq!(remote_err(bad_eval).code, ErrorCode::RevisionConflict);

    // EvaluateAutomationDraft avec oracle `all_matched` sur CSV divergents -> Failed!
    let failed_eval_rcpt = client
        .send_command(&cmd_env(
            auth,
            608,
            608,
            Some(pid_a),
            no_disc_uuid,
            Revision::new(2),
            "EvaluateAutomationDraft",
            json!({
                "draft_id": no_disc_id,
                "draft_revision": 2,
                "template_id": "template.reconcile-csv",
                "data_revision_id": dr_left,
                "automation_mode": "replay",
                "model_policy": "forbidden",
                "target": "fixture",
                "oracles": ["all_matched"],
                "dry_run": true
            }),
        ))
        .await
        .expect("eval mismatch s'enregistre en Failed");
    let failed_eval_id = failed_eval_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-evaluation:"))
        .expect("eval_id")
        .to_owned();
    let failed_eval_proj: AutomationEvaluationProjection = decode_query(
        client
            .query(&qry_env(
                608,
                Some(pid_a),
                "GetAutomationEvaluation",
                json!({ "evaluation_id": failed_eval_id }),
            ))
            .await
            .expect("GetAutomationEvaluation failed"),
    );
    assert_eq!(failed_eval_proj.state, AutomationEvaluationState::Failed);

    // Publier un brouillon sans reçu F009 (même avant évaluation verte) doit être refusé DiscoveryRequired
    let pub_failed_no_disc = client
        .send_command(&cmd_env(
            auth,
            609,
            609,
            Some(pid_a),
            no_disc_uuid,
            Revision::new(2),
            "PublishAutomationVersion",
            json!({ "draft_id": no_disc_id, "draft_revision": 2, "evaluation_id": failed_eval_id }),
        ))
        .await;
    assert_eq!(
        remote_err(pub_failed_no_disc).reason_code,
        Some(ReasonCode::DiscoveryRequired)
    );

    // Évaluation réussie sans oracle all_matched sur un brouillon sans discovery_receipt -> Publish refusé DiscoveryRequired!
    let ok_eval = client
        .send_command(&cmd_env(
            auth,
            610,
            610,
            Some(pid_a),
            no_disc_uuid,
            Revision::new(2),
            "EvaluateAutomationDraft",
            json!({
                "draft_id": no_disc_id,
                "draft_revision": 2,
                "template_id": "template.reconcile-csv",
                "automation_mode": "replay",
                "model_policy": "forbidden",
                "target": "fixture",
                "dry_run": true
            }),
        ))
        .await
        .expect("eval passed");
    let ok_eval_id = ok_eval
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-evaluation:"))
        .expect("ok eval")
        .to_owned();

    let pub_no_disc = client
        .send_command(&cmd_env(
            auth,
            611,
            611,
            Some(pid_a),
            no_disc_uuid,
            Revision::new(2),
            "PublishAutomationVersion",
            json!({ "draft_id": no_disc_id, "draft_revision": 2, "evaluation_id": ok_eval_id }),
        ))
        .await;
    let pnd_err = remote_err(pub_no_disc);
    assert_eq!(pnd_err.code, ErrorCode::ContractViolation);
    assert_eq!(pnd_err.reason_code, Some(ReasonCode::DiscoveryRequired));

    // Reçu F009 de pid_b refusé sur pid_a (DiscoveryOriginMismatch)
    let disc_b = issue_f009_discovery_receipt(&mut client, auth, pid_b, 612_000, 0xF301).await;
    let cross_disc = client
        .send_command(&cmd_env(
            auth,
            613,
            613,
            Some(pid_a),
            Uuid::from_u128(0xE302),
            Revision::INITIAL,
            "CreateAutomationDraft",
            json!({
                "entry_id": "auto.cross.disc",
                "discovery_receipt_id": disc_b,
                "supported_modes": ["replay"],
                "content": sample_v1_2_workflow_draft("forbidden", 0)
            }),
        ))
        .await;
    assert_eq!(
        remote_err(cross_disc).reason_code,
        Some(ReasonCode::DiscoveryOriginMismatch)
    );

    // 3. Workflow v1.2 réel: dépasse budget_micros -> Failed; dans budget -> Passed
    let v12_uuid = Uuid::from_u128(0xE303);
    let v12_id = v12_uuid.to_string();
    client
        .send_command(&cmd_env(
            auth,
            614,
            614,
            Some(pid_a),
            v12_uuid,
            Revision::INITIAL,
            "CreateAutomationDraft",
            json!({
                "entry_id": "auto.v12.budget",
                "supported_modes": ["replay"],
                "content": sample_v1_2_workflow_draft("forbidden", 0)
            }),
        ))
        .await
        .expect("v1.2 créé");

    // Cas v1.2 budget dépassé avec vrai reçu F009: validé, eval Failed -> Publish refusé EvidenceUnavailable
    let disc_a = issue_f009_discovery_receipt(&mut client, auth, pid_a, 620_000, 0xF302).await;
    let v12_cost_uuid = Uuid::from_u128(0xE304);
    let v12_cost_id = v12_cost_uuid.to_string();
    client
        .send_command(&cmd_env(
            auth,
            615,
            615,
            Some(pid_a),
            v12_cost_uuid,
            Revision::INITIAL,
            "CreateAutomationDraft",
            json!({
                "entry_id": "auto.v12.over",
                "discovery_receipt_id": disc_a,
                "supported_modes": ["replay"],
                "content": sample_v1_2_workflow_draft("allowed_bounded", 500)
            }),
        ))
        .await
        .expect("v1.2 cost créé");
    client
        .send_command(&cmd_env(
            auth,
            620,
            620,
            Some(pid_a),
            v12_cost_uuid,
            Revision::new(1),
            "ValidateAutomationDraft",
            json!({ "draft_id": v12_cost_id, "draft_revision": 1 }),
        ))
        .await
        .expect("v1.2 cost validé");
    let v12_eval_fail_rcpt = client
        .send_command(&cmd_env(
            auth,
            616,
            616,
            Some(pid_a),
            v12_cost_uuid,
            Revision::new(2),
            "EvaluateAutomationDraft",
            json!({
                "draft_id": v12_cost_id,
                "draft_revision": 2,
                "automation_mode": "replay",
                "model_policy": "forbidden",
                "target": "fixture",
                "budget_micros": 100,
                "dry_run": true
            }),
        ))
        .await
        .expect("v1.2 budget/replay fail enregistré");
    let v12_fail_id = v12_eval_fail_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-evaluation:"))
        .expect("eval v12 fail")
        .to_owned();
    let v12_fail_proj: AutomationEvaluationProjection = decode_query(
        client
            .query(&qry_env(
                617,
                Some(pid_a),
                "GetAutomationEvaluation",
                json!({ "evaluation_id": v12_fail_id }),
            ))
            .await
            .expect("GetAutomationEvaluation v12 fail"),
    );
    assert_eq!(v12_fail_proj.state, AutomationEvaluationState::Failed);

    let pub_failed_eval = client
        .send_command(&cmd_env(
            auth,
            621,
            621,
            Some(pid_a),
            v12_cost_uuid,
            Revision::new(2),
            "PublishAutomationVersion",
            json!({
                "draft_id": v12_cost_id,
                "draft_revision": 2,
                "evaluation_id": v12_fail_id
            }),
        ))
        .await;
    assert_eq!(
        remote_err(pub_failed_eval).reason_code,
        Some(ReasonCode::EvidenceUnavailable)
    );

    let v12_pass_rcpt = client
        .send_command(&cmd_env(
            auth,
            618,
            618,
            Some(pid_a),
            v12_uuid,
            Revision::new(1),
            "EvaluateAutomationDraft",
            json!({
                "draft_id": v12_id,
                "draft_revision": 1,
                "automation_mode": "replay",
                "model_policy": "forbidden",
                "target": "fixture",
                "oracles": ["bounds", "dry_run"],
                "budget_micros": 0,
                "dry_run": true
            }),
        ))
        .await
        .expect("v1.2 replay 0 budget passe");
    let v12_pass_id = v12_pass_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-evaluation:"))
        .expect("v12 pass id")
        .to_owned();
    let v12_pass_proj: AutomationEvaluationProjection = decode_query(
        client
            .query(&qry_env(
                619,
                Some(pid_a),
                "GetAutomationEvaluation",
                json!({ "evaluation_id": v12_pass_id }),
            ))
            .await
            .expect("GetAutomationEvaluation v12 pass"),
    );
    assert_eq!(v12_pass_proj.state, AutomationEvaluationState::Passed);

    handle
        .shutdown_graceful("guards 3bc ok")
        .await
        .expect("arrêt propre");

    // Vérification directe en SQLite après arrêt: 0 reçu forgé, 0 source_binding orpheline,
    // 0 version publiée non autorisée, runs failed pour eval Failed, ref CAS vivante préservée.
    let db_path = local_store_config(data.path()).db_path;
    let failed_run_id = failed_eval_proj.evaluation_run_id.to_string();
    let failed_eval_report_id = failed_eval_proj
        .evaluation_report_id
        .expect("report_id présent");
    let db_asserts = tokio::task::spawn_blocking(move || {
        let conn = rusqlite::Connection::open_with_flags(
            db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("open readonly db");
        let forged_disc: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM discovery_receipts WHERE discovery_receipt_id LIKE 'disc-auto-%'",
                [],
                |r| r.get(0),
            )
            .expect("count disc");
        let orphan_sb: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM source_bindings s
                 WHERE NOT EXISTS(SELECT 1 FROM automation_data_revisions a WHERE a.source_binding_id = s.source_binding_id)",
                [],
                |r| r.get(0),
            )
            .expect("count orphan sb");
        let orphan_wv: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM workflow_versions WHERE workflow_version_id LIKE 'wv-auto-%'",
                [],
                |r| r.get(0),
            )
            .expect("count wv-auto");
        let (run_state, mission_state, rep_result): (String, String, String) = conn
            .query_row(
                "SELECT wr.state, m.state, er.result
                 FROM workflow_runs wr
                 JOIN missions m ON m.mission_id = wr.mission_id
                 JOIN evaluation_reports er ON er.evaluation_report_id = ?2
                 WHERE wr.run_id = ?1",
                params![failed_run_id, failed_eval_report_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .expect("read failed eval run state");
        let live_ref_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM object_references
                 WHERE owner_kind = 'automation_draft' AND owner_id = ?1 AND state = 'live'",
                [no_disc_id],
                |r| r.get(0),
            )
            .expect("count live draft ref");
        (
            forged_disc,
            orphan_sb,
            orphan_wv,
            run_state,
            mission_state,
            rep_result,
            live_ref_count,
        )
    })
    .await
    .expect("spawn_blocking db check");

    assert_eq!(db_asserts.0, 0, "aucun reçu F009 synthétique permis");
    assert_eq!(db_asserts.1, 0, "aucune source_binding orpheline");
    assert_eq!(db_asserts.2, 0, "aucune workflow_version orpheline");
    assert_eq!(db_asserts.3, "failed");
    assert_eq!(db_asserts.4, "failed");
    assert_eq!(db_asserts.5, "failed");
    assert!(
        db_asserts.6 >= 1,
        "ref CAS du brouillon préservée après Save conflictuel"
    );
}

#[tokio::test]
async fn t_3bc_search_pagination_multimode_client_upload_and_path_confinement() {
    let data = local_test_dir("3bc-path-data").expect("dir data");
    let rdv = local_test_dir("3bc-path-rdv").expect("dir rdv");
    let host_base = local_test_dir("3bc-host-base").expect("dir host base");
    let worktree_style_proj = host_base.path().join(".claude/worktrees/proj-demo");
    std::fs::set_permissions(rdv.path(), PermissionsExt::from_mode(0o700)).expect("chmod");
    std::fs::create_dir_all(worktree_style_proj.join("data")).expect("mkdir proj data");
    std::fs::create_dir_all(worktree_style_proj.join(".claude")).expect("mkdir .claude");
    std::fs::write(
        worktree_style_proj.join("data/semi.csv"),
        b"id;label;amount\n1;Alpha;100\n2;Beta;200\n",
    )
    .expect("write semi.csv");
    std::fs::write(
        worktree_style_proj.join("data/semi_bad.csv"),
        b"id;label;amount\n1;Alpha;not_an_int\n",
    )
    .expect("write semi_bad.csv");
    std::fs::write(
        worktree_style_proj.join(".claude/secret.csv"),
        b"id,x\n1,secret\n",
    )
    .expect("write .claude/secret.csv");
    let outside_file = host_base.path().join("outside_secret.csv");
    std::fs::write(&outside_file, b"id,x\n1,outside\n").expect("write outside");
    std::os::unix::fs::symlink(
        &outside_file,
        worktree_style_proj.join("data/symlink_out.csv"),
    )
    .expect("create symlink");

    // Pré-seeding CAS d'un objet détenu UNIQUEMENT par forbidden_pid + 210 versions dans forbidden_pid
    // + 1 version multi-mode dans allowed_pid (test SearchAutomations pagination + ClientUpload E1)
    let allowed_pid = ProjectId::from_u128(0xF501);
    let forbidden_pid = ProjectId::from_u128(0xF502);
    let foreign_bytes = b"id,val\n1,secret_other_proj\n".to_vec();
    let foreign_sha = Sha256Digest::from_bytes(&foreign_bytes);
    let foreign_len = u64::try_from(foreign_bytes.len()).expect("len");
    let allowed_upload_bytes = b"id;label;amount\n10;Up;55\n".to_vec();
    let allowed_upload_sha = Sha256Digest::from_bytes(&allowed_upload_bytes);
    let allowed_upload_len = u64::try_from(allowed_upload_bytes.len()).expect("len");

    let data_path = data.path().to_path_buf();
    let seed_pair = (foreign_bytes, allowed_upload_bytes);
    let worktree_root_for_seed = worktree_style_proj.display().to_string();
    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(local_store_config(&data_path)).expect("open seed store");
        store.initialize_daemon_principals().expect("principals");
        let actor = format!("uid:{}", effective_uid());
        store.register_principal(&actor, "user", &actor).expect("reg principal");
        let (f_bytes, a_bytes) = seed_pair;
        let wf_bytes = br#"{"schema_version":"unleash.workflow.v1.2","workflow_id":"wf.mm","version":1,"model_policy":"forbidden","bindings":{},"budget":{"max_duration_seconds":10,"max_step_activations":1,"max_llm_calls":0,"max_output_tokens":0,"max_cost_microusd":0,"max_agent_executions":0,"max_concurrent_action_executions":0},"body":{"id":"n1","kind":"fail","code":"OK","message":"ok"},"completion":{"success_when":{"op":"exists","path":"/results"}}}"#;
        let wf_hash = Sha256Digest::from_bytes(wf_bytes);

        let f_handle = store
            .prepare_object(unleash_store::PrepareObjectRequest {
                object_hash: foreign_sha,
                byte_length: foreign_len,
                media_type: "text/csv".to_owned(),
                owner_kind: "client_upload".to_owned(),
                owner_id: forbidden_pid.to_string(),
            })
            .expect("prepare foreign");
        if f_handle.is_physical_writer {
            store.write_prepared_object_bytes(&f_handle, &f_bytes).expect("write foreign");
        }
        store
            .publish_owned_object_reference(unleash_store::PublishObjectReferenceRequest {
                pin_id: f_handle.pin_id,
                object_hash: foreign_sha,
                object_generation: f_handle.object_generation,
                owner_kind: "client_upload".to_owned(),
                owner_id: forbidden_pid.to_string(),
                source_field: "upload".to_owned(),
            })
            .expect("pub foreign");

        let a_handle = store
            .prepare_object(unleash_store::PrepareObjectRequest {
                object_hash: allowed_upload_sha,
                byte_length: allowed_upload_len,
                media_type: "text/csv".to_owned(),
                owner_kind: "client_upload".to_owned(),
                owner_id: allowed_pid.to_string(),
            })
            .expect("prepare allowed");
        if a_handle.is_physical_writer {
            store.write_prepared_object_bytes(&a_handle, &a_bytes).expect("write allowed");
        }
        store
            .publish_owned_object_reference(unleash_store::PublishObjectReferenceRequest {
                pin_id: a_handle.pin_id,
                object_hash: allowed_upload_sha,
                object_generation: a_handle.object_generation,
                owner_kind: "client_upload".to_owned(),
                owner_id: allowed_pid.to_string(),
                source_field: "upload".to_owned(),
            })
            .expect("pub allowed");

        let wf_len = i64::try_from(wf_bytes.len()).expect("wf_bytes len fits i64");
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let t = now.as_i64();
                tx.execute(
                    "INSERT OR IGNORE INTO object_records
                     (object_hash, object_generation, relative_path, byte_length, media_type, state, created_at_ms)
                     VALUES (?1, 1, 'objects/seed/mm', ?2, 'application/json', 'live', ?3)",
                    params![wf_hash.as_prefixed_str(), wf_len, t],
                )?;
                tx.execute(
                    "INSERT INTO projects (project_id, name, weight, state, primary_root_path, revision, created_at_ms, updated_at_ms)
                     VALUES (?1, 'Allowed Multi', 2, 'active', ?4, 1, ?3, ?3),
                            (?2, 'Forbidden Bulk', 2, 'active', NULL, 1, ?3, ?3)",
                    params![
                        allowed_pid.to_string(),
                        forbidden_pid.to_string(),
                        t,
                        worktree_root_for_seed
                    ],
                )?;
                tx.execute(
                    "INSERT INTO workflow_versions
                     (workflow_version_id, schema_version, visibility, content_hash, created_at_ms, publication_project_id)
                     VALUES ('wv-mm-r', 1, 'published', ?1, ?2, ?3),
                            ('wv-mm-s', 1, 'published', ?1, ?2, ?3)",
                    params![wf_hash.as_prefixed_str(), t, allowed_pid.to_string()],
                )?;
                // 210 versions récentes dans forbidden_pid qui auraient évincé allowed_pid si LIMIT était appliqué avant filtre portée
                tx.execute(
                    "INSERT INTO registry_entries
                     (entry_kind, scope_kind, scope_owner_key, entry_id, state, revision)
                     VALUES ('automation', 'project', ?1, 'auto.allowed.dual', 'active', 1),
                            ('automation', 'project', ?2, 'auto.bulk.forbidden', 'active', 1)",
                    params![allowed_pid.to_string(), forbidden_pid.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO discovery_receipts
                     (discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms)
                     VALUES ('disc-seed-bulk', 'auth-1', 'create', ?1, ?2)",
                    params![wf_hash.as_prefixed_str(), t],
                )?;
                tx.execute(
                    "INSERT INTO evaluation_reports
                     (evaluation_report_id, subject_kind, subject_id, required_checks, judge_policy, result, content_hash, created_at_ms)
                     VALUES ('rep-seed-bulk', 'automation_draft', 'd-seed', '[]', 'det', 'passed', ?1, ?2)",
                    params![wf_hash.as_prefixed_str(), t],
                )?;
                tx.execute(
                    "INSERT INTO registry_versions
                     (registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id, version,
                      schema_version, content_hash, publication_state, author_principal_id,
                      discovery_receipt_id, evaluation_report_id, published_at_ms)
                     VALUES ('rv-allowed-dual', 'automation', 'project', ?1, 'auto.allowed.dual', 1,
                             1, ?2, 'published', ?3, 'disc-seed-bulk', 'rep-seed-bulk', ?4)",
                    params![allowed_pid.to_string(), wf_hash.as_prefixed_str(), actor, t],
                )?;
                tx.execute(
                    "INSERT INTO automation_versions
                     (automation_version_id, registry_version_id, parameter_schema_hash, content_hash)
                     VALUES ('av-allowed-dual', 'rv-allowed-dual', ?1, ?1)",
                    params![wf_hash.as_prefixed_str()],
                )?;
                tx.execute(
                    "INSERT INTO automation_version_modes
                     (automation_version_id, automation_mode, workflow_version_id, model_policy, driver_manifest_hash, contract_manifest_hash)
                     VALUES ('av-allowed-dual', 'replay', 'wv-mm-r', 'forbidden', ?1, ?1),
                            ('av-allowed-dual', 'supervised', 'wv-mm-s', 'allowed_bounded', ?1, ?1)",
                    params![wf_hash.as_prefixed_str()],
                )?;
                for i in 1..=210_u32 {
                    let rvid = format!("rv-bulk-{i}");
                    let avid = format!("av-bulk-{i}");
                    tx.execute(
                        "INSERT INTO registry_versions
                         (registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id, version,
                          schema_version, content_hash, publication_state, author_principal_id,
                          discovery_receipt_id, evaluation_report_id, published_at_ms)
                         VALUES (?1, 'automation', 'project', ?2, 'auto.bulk.forbidden', ?3,
                                 1, ?4, 'published', ?5, 'disc-seed-bulk', 'rep-seed-bulk', ?6)",
                        params![
                            rvid,
                            forbidden_pid.to_string(),
                            i64::from(i),
                            wf_hash.as_prefixed_str(),
                            actor,
                            t + 1000 + i64::from(i),
                        ],
                    )?;
                    tx.execute(
                        "INSERT INTO automation_versions
                         (automation_version_id, registry_version_id, parameter_schema_hash, content_hash)
                         VALUES (?1, ?2, ?3, ?3)",
                        params![avid, rvid, wf_hash.as_prefixed_str()],
                    )?;
                    tx.execute(
                        "INSERT INTO automation_version_modes
                         (automation_version_id, automation_mode, workflow_version_id, model_policy, driver_manifest_hash, contract_manifest_hash)
                         VALUES (?1, 'replay', 'wv-mm-r', 'forbidden', ?2, ?2)",
                        params![avid, wf_hash.as_prefixed_str()],
                    )?;
                }
                Ok(())
            })
            .expect("seed bulk search ok");
        store.shutdown().expect("shutdown seed store");
    })
    .await
    .expect("seed bulk spawn");

    let (handle, mut admin) = start_daemon_with_verifier(
        data.path(),
        rdv.path(),
        Some(Arc::new(ScopedTestAuthVerifier {
            allowed_project: allowed_pid,
        })),
    )
    .await;
    let auth = admin.hello().authority_generation;

    // S3: ProjectFile fonctionne avec `primary_root_path` sous `.claude/worktrees/proj-demo`,
    // échoue sur `.claude/` interne et symlink sortant.
    let inline_schema = serde_json::to_string(&json!({
        "columns": [
            { "name": "id", "column_type": "identifier_string", "required": true, "unique": true },
            { "name": "label", "column_type": "text", "required": true, "unique": false },
            { "name": "amount", "column_type": "integer_minor_units", "required": true, "unique": false }
        ],
        "row_id_column": "id"
    }))
    .expect("schema json");

    let ok_s3 = admin
        .send_command(&cmd_env(
            auth,
            701,
            701,
            Some(allowed_pid),
            Uuid::from_u128(0xF701),
            Revision::INITIAL,
            "ImportAutomationData",
            json!({
                "source": { "kind": "project_file", "path": "data/semi.csv" },
                "parser_profile": "csv_semicolon",
                "schema_ref": inline_schema
            }),
        ))
        .await
        .expect("ProjectFile autorisé sous .claude/worktrees/...");
    let dr_semi_id = ok_s3
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-data:"))
        .expect("dr_semi")
        .to_owned();

    // ValidateAutomationData récupère `csv_semicolon` depuis `parser_profile_hash`:
    // échec avec `separator: "comma"`, succès avec `amount_columns: ["amount"]`
    let bad_sep = admin
        .send_command(&cmd_env(
            auth,
            702,
            702,
            Some(allowed_pid),
            Uuid::from_u128(0xF702),
            Revision::INITIAL,
            "ValidateAutomationData",
            json!({
                "data_revision_id": dr_semi_id,
                "automation_version_id": "av-allowed-dual",
                "automation_mode": "replay",
                "parameters": { "separator": "comma" }
            }),
        ))
        .await;
    assert_eq!(
        remote_err(bad_sep).reason_code,
        Some(ReasonCode::AutomationInputInvalid)
    );

    admin
        .send_command(&cmd_env(
            auth,
            703,
            703,
            Some(allowed_pid),
            Uuid::from_u128(0xF703),
            Revision::INITIAL,
            "ValidateAutomationData",
            json!({
                "data_revision_id": dr_semi_id,
                "automation_version_id": "av-allowed-dual",
                "automation_mode": "replay",
                "parameters": {
                    "join_key": "id",
                    "amount_columns": ["amount"],
                    "separator": "semicolon",
                    "duplicate_policy": "block"
                }
            }),
        ))
        .await
        .expect("ValidateAutomationData semicolon + schema réussi");

    // The existing published dual-mode fixture also supports deterministic
    // data validation in supervised mode, without permitting a model dispatch.
    let supervised_import = admin
        .send_command(&cmd_env(
            auth,
            704,
            704,
            Some(allowed_pid),
            Uuid::from_u128(0xF704),
            Revision::INITIAL,
            "ImportAutomationData",
            json!({
                "source": { "kind": "project_file", "path": "data/semi.csv" },
                "parser_profile": "csv_semicolon"
            }),
        ))
        .await
        .expect("public import for supervised validation");
    let supervised_revision_id = supervised_import
        .result_ref
        .as_deref()
        .and_then(|value| value.strip_prefix("automation-data:"))
        .expect("supervised imported revision");
    let supervised_validation = admin
        .send_command(&cmd_env(
            auth, 705_010, 705_010, Some(allowed_pid), Uuid::from_u128(0xF705),
            Revision::INITIAL, "ValidateAutomationData",
            json!({
                "data_revision_id": supervised_revision_id,
                "automation_version_id": "av-allowed-dual",
                "automation_mode": "supervised",
                "parameters": { "join_key": "id", "amount_columns": ["amount"], "separator": "semicolon", "duplicate_policy": "block" }
            }),
        ))
        .await
        .expect("public supervised data validation remains deterministic");
    let supervised_projection = admin
        .query(&qry_env(
            706,
            Some(allowed_pid),
            "GetAutomationDataRevision",
            json!({ "data_revision_id": supervised_revision_id }),
        ))
        .await
        .expect("read supervised validation report")
        .result;
    assert_csv_validation_report(
        &supervised_projection,
        supervised_validation
            .result_ref
            .as_deref()
            .expect("supervised report receipt"),
        supervised_revision_id,
        "av-allowed-dual",
        "supervised",
    );

    // Rejet .claude/ interne et symlink sortant
    for (idx, forbidden_rel) in [".claude/secret.csv", "data/symlink_out.csv"]
        .into_iter()
        .enumerate()
    {
        let seq = 710_u128 + u128::try_from(idx).expect("idx fits u128");
        let rej = admin
            .send_command(&cmd_env(
                auth,
                seq,
                seq,
                Some(allowed_pid),
                Uuid::from_u128(0xF710 + seq),
                Revision::INITIAL,
                "ImportAutomationData",
                json!({ "source": { "kind": "project_file", "path": forbidden_rel } }),
            ))
            .await;
        assert_eq!(
            remote_err(rej).code,
            ErrorCode::InvalidArgument,
            "rejet attendu pour {forbidden_rel}"
        );
    }

    // E1/E3: ClientUpload sur objet CAS d'un autre projet -> InvalidArgument / CLIENT_UPLOAD_MISMATCH
    // (identique au cas absent : zéro exfiltration CAS ni oracle d'existence inter-projets!)
    let cas_foreign = admin
        .send_command(&cmd_env(
            auth,
            705,
            705,
            Some(allowed_pid),
            Uuid::from_u128(0xF705),
            Revision::INITIAL,
            "ImportAutomationData",
            json!({
                "source": {
                    "kind": "client_upload",
                    "byte_length": foreign_len,
                    "sha256": foreign_sha
                }
            }),
        ))
        .await;
    let cas_foreign_err = remote_err(cas_foreign);
    assert_eq!(cas_foreign_err.code, ErrorCode::InvalidArgument);
    assert_eq!(
        cas_foreign_err.reason_code,
        Some(ReasonCode::ClientUploadMismatch)
    );

    admin
        .send_command(&cmd_env(
            auth,
            706,
            706,
            Some(allowed_pid),
            Uuid::from_u128(0xF706),
            Revision::INITIAL,
            "ImportAutomationData",
            json!({
                "source": {
                    "kind": "client_upload",
                    "byte_length": allowed_upload_len,
                    "sha256": allowed_upload_sha
                },
                "parser_profile": "csv_semicolon"
            }),
        ))
        .await
        .expect("ClientUpload propre au projet autorisé réussi");

    // B3 + M2: Client restreint SearchAutomations avec mode=None doit trouver
    // les 2 modes (replay + supervised) d'allowed_pid malgré les 210 entrées récentes de forbidden_pid!
    let mut scoped = UnleashClient::connect(
        ClientConfig::new(handle.socket_path().to_path_buf(), ClientKind::Cli, "0.1.0")
            .with_capabilities(vec!["scope:restricted".to_owned()]),
    )
    .await
    .expect("scoped connected");
    let found: SearchAutomationsResponse = decode_query(
        scoped
            .query(&qry_env(
                707,
                None,
                "SearchAutomations",
                json!({ "page_size": 10 }),
            ))
            .await
            .expect("SearchAutomations multi-mode + bulk"),
    );
    assert_eq!(
        found.items.len(),
        2,
        "SearchAutomations doit filtrer par scope avant pagination et exposer replay+supervised"
    );
    let modes: HashSet<AutomationMode> = found.items.iter().map(|i| i.mode).collect();
    assert!(modes.contains(&AutomationMode::Replay));
    assert!(modes.contains(&AutomationMode::Supervised));

    // B3: FK inter-projets (DeprecateAutomationVersion replacement_version_id + CreateAutomationDraft source_automation_version_id)
    let cross_rep = admin
        .send_command(&cmd_env(
            auth,
            708,
            708,
            Some(allowed_pid),
            allowed_pid.as_uuid(),
            Revision::new(1),
            "DeprecateAutomationVersion",
            json!({
                "automation_version_id": "av-allowed-dual",
                "reason": "test",
                "replacement_version_id": "av-bulk-1"
            }),
        ))
        .await;
    assert_eq!(remote_err(cross_rep).code, ErrorCode::ScopeDenied);

    let scoped_cross_fk = scoped
        .send_command(&cmd_env(
            auth,
            709,
            709,
            Some(allowed_pid),
            Uuid::from_u128(0xF709),
            Revision::INITIAL,
            "CreateAutomationDraft",
            json!({
                "entry_id": "auto.fk.probe",
                "source_automation_version_id": "av-bulk-1",
                "supported_modes": ["replay"],
                "content": "{}"
            }),
        ))
        .await;
    assert_eq!(
        remote_err(scoped_cross_fk).code,
        ErrorCode::NotFoundOrHidden
    );

    handle
        .shutdown_graceful("path & search 3bc ok")
        .await
        .expect("arrêt propre");
}

#[tokio::test]
async fn t_3bc_idempotency_accept_step_waiting_evidence_and_simulate_guards() {
    let data = local_test_dir("3bc-e4e5-data").expect("dir data");
    let rdv = local_test_dir("3bc-e4e5-rdv").expect("dir rdv");
    std::fs::set_permissions(rdv.path(), PermissionsExt::from_mode(0o700)).expect("chmod");

    let run_seed = seed_run_control_fixture(data.path()).await;
    let wait_step = StepId::from_u128(0xF801);
    let wait_run = RunId::from_u128(0xF802);
    let worker_id = "rw-active-1".to_owned();
    let claim_ev = EvidenceId::from_u128(0xF803);
    let obs_ev = EvidenceId::from_u128(0xF804);
    let foreign_ev = EvidenceId::from_u128(0xF805);
    let data_path = data.path().to_path_buf();
    let seed_pid = run_seed.pid;

    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(local_store_config(&data_path)).expect("reopen seed");
        let actor = format!("uid:{}", effective_uid());
        let obj_hash = Sha256Digest::from_bytes(b"{\"wf\":\"seed\"}");
        let bundle_hash = Sha256Digest::from_bytes(b"{\"bundle\":\"seed\"}");
        let daemon = store.daemon_state().expect("daemon");
        let auth_s = daemon.authority_generation.to_string();
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let t = now.as_i64();
                let mission_id: String = tx.query_row(
                    "SELECT mission_id FROM missions WHERE project_id = ?1 LIMIT 1",
                    [seed_pid.to_string()],
                    |r| r.get(0),
                )?;
                tx.execute(
                    "INSERT INTO workflow_versions
                     (workflow_version_id, schema_version, visibility, content_hash, created_at_ms, publication_project_id)
                     VALUES ('wv-qual-sim-block', 1, 'qualification_only', ?1, ?2, ?3)",
                    params![obj_hash.as_prefixed_str(), t, seed_pid.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO workflow_validation_catalogues (project_id, catalogue_digest, manifest_jcs)
                     VALUES (?1, 'sha256:cat', X'7b7d')",
                    [seed_pid.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO workflow_validation_reports
                     (validation_report_id, project_id, catalogue_digest, report_json)
                     VALUES ('vr-missing-wvid', ?1, 'sha256:cat', '{\"status\":\"valid\"}')",
                    [seed_pid.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO workflow_runs
                     (run_id, mission_id, workflow_version_id, purpose, selection_reason, effective_bundle_hash,
                      state, revision, started_at_ms)
                     VALUES (?1, ?2, 'wv-run-seed', 'operational', 'wait ev run', ?3, 'running', 1, ?4)",
                    params![wait_run.to_string(), mission_id, bundle_hash.as_prefixed_str(), t],
                )?;
                tx.execute(
                    "INSERT INTO step_instances
                     (step_id, run_id, definition_node_id, iteration_vector, step_attempt, state, revision)
                     VALUES (?1, ?2, 'node-wait-ev', '[]', 1, 'waiting_evidence', 1)",
                    params![wait_step.to_string(), wait_run.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO replay_workers
                     (replay_worker_id, run_id, step_id, attempt_ordinal, authority_generation, daemon_epoch,
                      fence, state, admission_class, revision)
                     VALUES (?1, ?2, ?3, 1, ?4, 1, 1, 'running', 'work', 1)",
                    params![worker_id, wait_run.to_string(), wait_step.to_string(), auth_s],
                )?;
                tx.execute(
                    "INSERT INTO evidence
                     (evidence_id, kind, run_id, object_hash, producer_id, observed_at_ms, schema_version, availability)
                     VALUES (?1, 'claim', ?4, ?5, ?6, ?7, 1, 'available'),
                            (?2, 'observation', ?4, ?5, ?6, ?7, 1, 'available'),
                            (?3, 'observation', ?8, ?5, ?6, ?7, 1, 'available')",
                    params![
                        claim_ev.to_string(),
                        obs_ev.to_string(),
                        foreign_ev.to_string(),
                        wait_run.to_string(),
                        obj_hash.as_prefixed_str(),
                        actor,
                        t,
                        run_seed.clean_run.to_string(),
                    ],
                )?;
                Ok(())
            })
            .expect("seed e4e5");
        store.shutdown().expect("shutdown");
    })
    .await
    .expect("spawn_blocking");

    let (handle, mut client) = start_daemon_with_verifier(data.path(), rdv.path(), None).await;
    let auth = client.hello().authority_generation;

    // M3: SimulateWorkflow refuse qualification_only et rapport sans workflow_version_id correspondant
    let sim_qual = client
        .send_command(&cmd_env(
            auth,
            801,
            801,
            Some(seed_pid),
            Uuid::from_u128(0xF890),
            Revision::INITIAL,
            "SimulateWorkflow",
            json!({ "workflow_version_id": "wv-qual-sim-block", "max_paths": 2 }),
        ))
        .await;
    assert_eq!(remote_err(sim_qual).code, ErrorCode::ContractViolation);

    let sim_bad_rep = client
        .send_command(&cmd_env(
            auth,
            802,
            802,
            Some(seed_pid),
            Uuid::from_u128(0xF891),
            Revision::INITIAL,
            "SimulateWorkflow",
            json!({
                "workflow_version_id": "wv-run-seed",
                "validation_report_id": "vr-missing-wvid",
                "max_paths": 2
            }),
        ))
        .await;
    assert_eq!(
        remote_err(sim_bad_rep).reason_code,
        Some(ReasonCode::EvidenceSnapshotMismatch)
    );

    // E5: worker actif sur le run bloque AcceptStep -> PredecessorNotTerminal
    let active_worker_err = client
        .send_command(&cmd_env(
            auth,
            803,
            803,
            Some(seed_pid),
            wait_step.as_uuid(),
            Revision::new(1),
            "AcceptStep",
            json!({ "step_id": wait_step, "evidence_ids": [obs_ev], "reason": "trop tôt" }),
        ))
        .await;
    assert_eq!(
        remote_err(active_worker_err).reason_code,
        Some(ReasonCode::PredecessorNotTerminal)
    );

    // Stopper le daemon brièvement pour passer le worker à `ended`, puis redémarrer et tester waiting_evidence!
    handle
        .shutdown_graceful("pause pour worker ended")
        .await
        .expect("arrêt");
    let data_path2 = data.path().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(local_store_config(&data_path2)).expect("reopen");
        store
            .execute_in_writer_tx(WriteCriticality::Normal, |tx, _| {
                tx.execute(
                    "UPDATE replay_workers SET state = 'ended' WHERE replay_worker_id = 'rw-active-1'",
                    [],
                )?;
                Ok(())
            })
            .expect("update worker");
        store.shutdown().expect("shutdown");
    })
    .await
    .expect("spawn");

    let (handle, mut client) = start_daemon_with_verifier(data.path(), rdv.path(), None).await;
    let auth = client.hello().authority_generation;

    // E5: claim seule sur WaitingEvidence -> AutomationHumanStepRequired; preuve autre run -> ContractRejected; observation valide -> OK!
    let claim_only = client
        .send_command(&cmd_env(
            auth,
            804,
            804,
            Some(seed_pid),
            wait_step.as_uuid(),
            Revision::new(1),
            "AcceptStep",
            json!({ "step_id": wait_step, "evidence_ids": [claim_ev], "reason": "claim seule" }),
        ))
        .await;
    assert_eq!(
        remote_err(claim_only).reason_code,
        Some(ReasonCode::AutomationHumanStepRequired)
    );

    let cross_run_ev = client
        .send_command(&cmd_env(
            auth,
            805,
            805,
            Some(seed_pid),
            wait_step.as_uuid(),
            Revision::new(1),
            "AcceptStep",
            json!({ "step_id": wait_step, "evidence_ids": [foreign_ev], "reason": "autre run" }),
        ))
        .await;
    assert_eq!(remote_err(cross_run_ev).code, ErrorCode::ContractViolation);

    client
        .send_command(&cmd_env(
            auth,
            806,
            806,
            Some(seed_pid),
            wait_step.as_uuid(),
            Revision::new(1),
            "AcceptStep",
            json!({ "step_id": wait_step, "evidence_ids": [obs_ev], "reason": "observation vérifiée" }),
        ))
        .await
        .expect("AcceptStep WaitingEvidence avec observation valide");

    // B4 + E4: Wire idempotency complète (SaveAutomationDraft + LearnAutomation après avancement source + PauseRun reason conflict)
    let src_uuid = Uuid::from_u128(0xF820);
    client
        .send_command(&cmd_env(
            auth,
            810,
            810,
            Some(seed_pid),
            src_uuid,
            Revision::INITIAL,
            "CreateAutomationDraft",
            json!({
                "entry_id": "auto.wire.idem",
                "supported_modes": ["replay"],
                "content": sample_v1_2_workflow_draft("forbidden", 0)
            }),
        ))
        .await
        .expect("create wire draft");

    let save_cmd = cmd_env(
        auth,
        811,
        811,
        Some(seed_pid),
        src_uuid,
        Revision::new(1),
        "SaveAutomationDraft",
        json!({ "reason": "sauvegarde 1" }),
    );
    let save_rcpt = client
        .send_command(&save_cmd)
        .await
        .expect("save without supported_modes");

    // Sauvegarder une révision 3 AVANT de rejouer save_cmd (rev 1) et LearnAutomation!
    let learn_cmd = cmd_env(
        auth,
        812,
        812,
        Some(seed_pid),
        Uuid::from_u128(0xF821),
        Revision::INITIAL,
        "LearnAutomation",
        json!({
            "draft_id": src_uuid.to_string(),
            "draft_revision": 2,
            "target_ref": "https://fixture.local",
            "model_policy": "forbidden"
        }),
    );
    let learn_rcpt = client
        .send_command(&learn_cmd)
        .await
        .expect("LearnAutomation committed");

    // Avancer src_uuid à la révision 3
    client
        .send_command(&cmd_env(
            auth,
            813,
            813,
            Some(seed_pid),
            src_uuid,
            Revision::new(2),
            "SaveAutomationDraft",
            json!({ "supported_modes": ["replay", "supervised"], "reason": "avance rev 3" }),
        ))
        .await
        .expect("save rev 3");

    // Rejeu exact de save_cmd (omitting supported_modes) & learn_cmd (pointant draft_rev 2) doit réussir!
    let mut save_replay = save_cmd.clone();
    save_replay.request_id = req_id(811_001);
    assert_eq!(
        client
            .send_command(&save_replay)
            .await
            .expect("SaveAutomationDraft replay malgré avance")
            .receipt_id,
        save_rcpt.receipt_id
    );
    let mut learn_replay = learn_cmd.clone();
    learn_replay.request_id = req_id(812_001);
    assert_eq!(
        client
            .send_command(&learn_replay)
            .await
            .expect("LearnAutomation replay malgré avance source")
            .receipt_id,
        learn_rcpt.receipt_id
    );

    // Mutation de reason / expected_revision / supported_modes sur même command_id -> IdempotencyConflict
    let mut save_mut_reason = save_cmd.clone();
    save_mut_reason.request_id = req_id(811_002);
    save_mut_reason
        .payload
        .insert("reason".to_owned(), json!("reason modifié"));
    assert_eq!(
        remote_err(client.send_command(&save_mut_reason).await).code,
        ErrorCode::IdempotencyConflict
    );

    let mut save_mut_modes = save_cmd;
    save_mut_modes.request_id = req_id(811_003);
    save_mut_modes
        .payload
        .insert("supported_modes".to_owned(), json!(["supervised"]));
    assert_eq!(
        remote_err(client.send_command(&save_mut_modes).await).code,
        ErrorCode::IdempotencyConflict
    );

    // PauseRun reason conflict
    let pause_cmd = cmd_env(
        auth,
        814,
        814,
        Some(seed_pid),
        run_seed.clean_run.as_uuid(),
        Revision::new(1),
        "PauseRun",
        json!({ "run_id": run_seed.clean_run, "reason": "motif initial" }),
    );
    client.send_command(&pause_cmd).await.expect("PauseRun");
    let mut pause_mut = pause_cmd;
    pause_mut.request_id = req_id(814_001);
    pause_mut
        .payload
        .insert("reason".to_owned(), json!("motif altéré"));
    assert_eq!(
        remote_err(client.send_command(&pause_mut).await).code,
        ErrorCode::IdempotencyConflict
    );

    handle
        .shutdown_graceful("e4e5 3bc ok")
        .await
        .expect("arrêt propre");
}

#[tokio::test]
async fn t_auto_dryrun_false_green_01_fail_step_and_budget_enforced() {
    let data = local_test_dir("dryrun-false-green-data").expect("dir data");
    let rdv = local_test_dir("dryrun-false-green-rdv").expect("dir rdv");
    let proj_root = local_test_dir("dryrun-false-green-proj").expect("dir proj");
    std::fs::set_permissions(rdv.path(), PermissionsExt::from_mode(0o700)).expect("chmod");
    let (handle, mut client) = start_daemon_with_verifier(data.path(), rdv.path(), None).await;
    let auth = client.hello().authority_generation;
    let pid = ProjectId::from_u128(0xD2A0_0001);
    let root_str = proj_root.path().display().to_string();
    create_project(&mut client, auth, pid, 1, "DryRun Proj", Some(&root_str)).await;

    let fail_wf = serde_json::to_string_pretty(&json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.dryrun.fail.step",
        "version": 1,
        "name": "Sequence with Fail step",
        "description": "Regression AUTO-DRYRUN-FALSE-GREEN-01",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": 10,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "seq_root",
            "kind": "sequence",
            "steps": [
                {
                    "id": "step_one",
                    "kind": "action",
                    "operation": { "id": "demo.data.observe", "version": 1 },
                    "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                    "scope_key": "implementation",
                    "inputs": {},
                    "timeout_seconds": 30,
                    "max_attempts": 1,
                    "retry_policy": "never"
                },
                {
                    "id": "step_fail",
                    "kind": "fail",
                    "code": "EXPECTED_FAILURE",
                    "message": "Fail must stop dry-run"
                },
                {
                    "id": "step_three",
                    "kind": "action",
                    "operation": { "id": "demo.data.observe", "version": 1 },
                    "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                    "scope_key": "implementation",
                    "inputs": {},
                    "timeout_seconds": 30,
                    "max_attempts": 1,
                    "retry_policy": "never"
                }
            ]
        },
        "completion": {
            "success_when": {
                "op": "eq",
                "path": "/results/seq_root/status",
                "value": "succeeded"
            }
        }
    }))
    .unwrap();

    let disc_id = issue_f009_discovery_receipt(&mut client, auth, pid, 5_000, 0xD2A0_F009).await;
    let d_fail = Uuid::from_u128(0xD2A0_1001);
    let d_fail_id = d_fail.to_string();
    client
        .send_command(&cmd_env(
            auth,
            10,
            10,
            Some(pid),
            d_fail,
            Revision::INITIAL,
            "CreateAutomationDraft",
            json!({
                "entry_id": "auto.dryrun.fail",
                "discovery_receipt_id": disc_id,
                "supported_modes": ["replay"],
                "content": fail_wf
            }),
        ))
        .await
        .unwrap();
    client
        .send_command(&cmd_env(
            auth,
            11,
            11,
            Some(pid),
            d_fail,
            Revision::new(1),
            "ValidateAutomationDraft",
            json!({ "draft_id": d_fail_id, "draft_revision": 1 }),
        ))
        .await
        .unwrap();
    let eval_fail_rcpt = client
        .send_command(&cmd_env(
            auth,
            12,
            12,
            Some(pid),
            d_fail,
            Revision::new(2),
            "EvaluateAutomationDraft",
            json!({
                "draft_id": d_fail_id,
                "draft_revision": 2,
                "automation_mode": "replay",
                "model_policy": "forbidden",
                "target": "fixture",
                "oracles": ["bounds", "dry_run"],
                "budget_micros": 0,
                "dry_run": true
            }),
        ))
        .await
        .unwrap();
    let eval_fail_id = eval_fail_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-evaluation:"))
        .unwrap()
        .to_owned();
    let eval_fail_proj: AutomationEvaluationProjection = decode_query(
        client
            .query(&qry_env(
                13,
                Some(pid),
                "GetAutomationEvaluation",
                json!({ "evaluation_id": eval_fail_id }),
            ))
            .await
            .unwrap(),
    );
    assert_eq!(
        eval_fail_proj.state,
        AutomationEvaluationState::Failed,
        "sequence containing Fail node MUST evaluate as Failed in dry-run"
    );
    let pub_fail = client
        .send_command(&cmd_env(
            auth,
            14,
            14,
            Some(pid),
            d_fail,
            Revision::new(2),
            "PublishAutomationVersion",
            json!({
                "draft_id": d_fail_id,
                "draft_revision": 2,
                "evaluation_id": eval_fail_id
            }),
        ))
        .await;
    assert_eq!(
        remote_err(pub_fail).reason_code,
        Some(ReasonCode::EvidenceUnavailable)
    );

    // Budget boundary cases: 1 and 3 must FAIL for 4-activation sequence; 4 must PASS.
    let mut pass_eval_id = None;
    for (idx, max_acts) in [1_u64, 3_u64, 4_u64].into_iter().enumerate() {
        let base = 100 + u128::try_from(idx).unwrap() * 10;
        let wf = serde_json::to_string_pretty(&json!({
            "schema_version": "unleash.workflow.v1.2",
            "workflow_id": format!("wf.dryrun.budget.{max_acts}"),
            "version": 1,
            "name": "Sequence budget test",
            "description": "Budget 1/3 vs 4",
            "model_policy": "forbidden",
            "bindings": {},
            "budget": {
                "max_duration_seconds": 60,
                "max_step_activations": max_acts,
                "max_llm_calls": 0,
                "max_output_tokens": 0,
                "max_cost_microusd": 0,
                "max_agent_executions": 0,
                "max_concurrent_action_executions": 1
            },
            "body": {
                "id": "seq_root",
                "kind": "sequence",
                "steps": [
                    {
                        "id": "s1",
                        "kind": "action",
                        "operation": { "id": "demo.data.observe", "version": 1 },
                        "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                        "scope_key": "implementation",
                        "inputs": {},
                        "timeout_seconds": 30,
                        "max_attempts": 1,
                        "retry_policy": "never"
                    },
                    {
                        "id": "s2",
                        "kind": "action",
                        "operation": { "id": "demo.data.observe", "version": 1 },
                        "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                        "scope_key": "implementation",
                        "inputs": {},
                        "timeout_seconds": 30,
                        "max_attempts": 1,
                        "retry_policy": "never"
                    },
                    {
                        "id": "s3",
                        "kind": "action",
                        "operation": { "id": "demo.data.observe", "version": 1 },
                        "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                        "scope_key": "implementation",
                        "inputs": {},
                        "timeout_seconds": 30,
                        "max_attempts": 1,
                        "retry_policy": "never"
                    }
                ]
            },
            "completion": {
                "success_when": {
                    "op": "eq",
                    "path": "/results/seq_root/status",
                    "value": "succeeded"
                }
            }
        }))
        .unwrap();
        let did = Uuid::from_u128(0xD2A0_2000 + u128::from(max_acts));
        let did_s = did.to_string();
        client
            .send_command(&cmd_env(
                auth,
                base,
                base,
                Some(pid),
                did,
                Revision::INITIAL,
                "CreateAutomationDraft",
                json!({
                    "entry_id": format!("auto.dryrun.b{max_acts}"),
                    "discovery_receipt_id": disc_id,
                    "supported_modes": ["replay"],
                    "content": wf
                }),
            ))
            .await
            .unwrap();
        client
            .send_command(&cmd_env(
                auth,
                base + 1,
                base + 1,
                Some(pid),
                did,
                Revision::new(1),
                "ValidateAutomationDraft",
                json!({ "draft_id": did_s, "draft_revision": 1 }),
            ))
            .await
            .unwrap();
        let rcpt = client
            .send_command(&cmd_env(
                auth,
                base + 2,
                base + 2,
                Some(pid),
                did,
                Revision::new(2),
                "EvaluateAutomationDraft",
                json!({
                    "draft_id": did_s,
                    "draft_revision": 2,
                    "automation_mode": "replay",
                    "model_policy": "forbidden",
                    "target": "fixture",
                    "oracles": ["bounds", "dry_run"],
                    "budget_micros": 0,
                    "dry_run": true
                }),
            ))
            .await
            .unwrap();
        let eid = rcpt
            .result_ref
            .as_deref()
            .and_then(|s| s.strip_prefix("automation-evaluation:"))
            .unwrap()
            .to_owned();
        let proj: AutomationEvaluationProjection = decode_query(
            client
                .query(&qry_env(
                    base + 3,
                    Some(pid),
                    "GetAutomationEvaluation",
                    json!({ "evaluation_id": eid }),
                ))
                .await
                .unwrap(),
        );
        if max_acts < 4 {
            assert_eq!(
                proj.state,
                AutomationEvaluationState::Failed,
                "budget {max_acts} < 4 must fail dry-run"
            );
        } else {
            assert_eq!(proj.state, AutomationEvaluationState::Passed);
            pass_eval_id = Some((did, did_s, eid));
        }
    }
    let (pass_uuid, pass_draft_id, pass_eval_ref) = pass_eval_id.unwrap();
    client
        .send_command(&cmd_env(
            auth,
            200,
            200,
            Some(pid),
            pass_uuid,
            Revision::new(2),
            "PublishAutomationVersion",
            json!({
                "draft_id": pass_draft_id,
                "draft_revision": 2,
                "evaluation_id": pass_eval_ref
            }),
        ))
        .await
        .expect("publish with budget 4 passes");

    handle
        .shutdown_graceful("dryrun test done")
        .await
        .expect("shutdown");

    let db_path = local_store_config(data.path()).db_path;
    let fail_eval_run_id = eval_fail_proj.evaluation_run_id.to_string();
    tokio::task::spawn_blocking(move || {
        let conn = rusqlite::Connection::open_with_flags(
            db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let mut stmt = conn
            .prepare("SELECT definition_node_id, state FROM step_instances WHERE run_id = ?1 ORDER BY rowid ASC")
            .unwrap();
        let steps: Vec<(String, String)> = stmt
            .query_map([&fail_eval_run_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(
            steps.iter().any(|(id, st)| id == "step_one" && st == "succeeded"),
            "step_one must be persisted in step_instances as succeeded: {steps:?}"
        );
        assert!(
            steps.iter().any(|(id, st)| id == "step_fail" && st == "failed"),
            "step_fail must be persisted in step_instances as failed: {steps:?}"
        );
        assert!(
            !steps.iter().any(|(id, _)| id == "step_three"),
            "step_three after Fail must NOT execute: {steps:?}"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn t_auto_dryrun_false_green_01_adversarial_bypasses_blocked() {
    let data = local_test_dir("dryrun-adv-data").expect("dir data");
    let rdv = local_test_dir("dryrun-adv-rdv").expect("dir rdv");
    let proj_root = local_test_dir("dryrun-adv-proj").expect("dir proj");
    std::fs::set_permissions(rdv.path(), PermissionsExt::from_mode(0o700)).expect("chmod");
    let (handle, mut client) = start_daemon_with_verifier(data.path(), rdv.path(), None).await;
    let auth = client.hello().authority_generation;
    let pid = ProjectId::from_u128(0xD2A1_0001);
    let root_str = proj_root.path().display().to_string();
    create_project(
        &mut client,
        auth,
        pid,
        1,
        "DryRun Adv Proj",
        Some(&root_str),
    )
    .await;
    let disc_id = issue_f009_discovery_receipt(&mut client, auth, pid, 5_000, 0xD2A1_F009).await;

    let action_step = |id: &str| {
        json!({
            "id": id,
            "kind": "action",
            "operation": { "id": "demo.data.observe", "version": 1 },
            "contract_profile": { "id": "demo.contract.observe", "version": 1 },
            "scope_key": "implementation",
            "inputs": {},
            "timeout_seconds": 30,
            "max_attempts": 1,
            "retry_policy": "never"
        })
    };

    // Case (i): for_each whose static bound (1 + 5*1 = 6) exceeds max_step_activations (4)
    // evaluated WITHOUT data_revision_id (items = []) in both replay and supervised modes.
    for (idx, (mode, pol, max_llm, max_cost)) in [
        ("replay", "forbidden", 0_u64, 0_u64),
        ("supervised", "allowed_bounded", 1_u64, 100_u64),
    ]
    .into_iter()
    .enumerate()
    {
        let wf = serde_json::to_string_pretty(&json!({
            "schema_version": "unleash.workflow.v1.2",
            "workflow_id": format!("wf.adv.fe.bound.{mode}"),
            "version": 1,
            "name": "ForEach exceeding max_step_activations",
            "description": "Case (i)",
            "model_policy": pol,
            "bindings": {},
            "budget": {
                "max_duration_seconds": 60,
                "max_step_activations": 4,
                "max_llm_calls": max_llm,
                "max_output_tokens": 0,
                "max_cost_microusd": max_cost,
                "max_agent_executions": 0,
                "max_concurrent_action_executions": 1
            },
            "body": {
                "id": "seq_root",
                "kind": "sequence",
                "steps": [{
                    "id": "fe_over",
                    "kind": "for_each",
                    "items": { "source": "path", "path": "/input/rows" },
                    "max_items": 5,
                    "batch_size": 5,
                    "body": action_step("row_act")
                }]
            },
            "completion": {
                "success_when": { "op": "exists", "path": "/results/seq_root/outputs" }
            }
        }))
        .unwrap();
        let base = 100 + u128::try_from(idx).unwrap() * 20;
        let did = Uuid::from_u128(0xD2A1_1000 + u128::try_from(idx).unwrap());
        let did_s = did.to_string();
        client
            .send_command(&cmd_env(
                auth,
                base,
                base,
                Some(pid),
                did,
                Revision::INITIAL,
                "CreateAutomationDraft",
                json!({
                    "entry_id": format!("auto.adv.bound.{mode}"),
                    "discovery_receipt_id": disc_id,
                    "supported_modes": [mode],
                    "content": wf
                }),
            ))
            .await
            .unwrap();
        client
            .send_command(&cmd_env(
                auth,
                base + 1,
                base + 1,
                Some(pid),
                did,
                Revision::new(1),
                "ValidateAutomationDraft",
                json!({ "draft_id": did_s, "draft_revision": 1 }),
            ))
            .await
            .unwrap();
        let eval_r = client
            .send_command(&cmd_env(
                auth,
                base + 2,
                base + 2,
                Some(pid),
                did,
                Revision::new(2),
                "EvaluateAutomationDraft",
                json!({
                    "draft_id": did_s,
                    "draft_revision": 2,
                    "automation_mode": mode,
                    "model_policy": pol,
                    "target": "fixture",
                    "dry_run": true
                }),
            ))
            .await
            .unwrap();
        let eid = eval_r
            .result_ref
            .as_deref()
            .and_then(|s| s.strip_prefix("automation-evaluation:"))
            .unwrap()
            .to_owned();
        let proj: AutomationEvaluationProjection = decode_query(
            client
                .query(&qry_env(
                    base + 3,
                    Some(pid),
                    "GetAutomationEvaluation",
                    json!({ "evaluation_id": eid }),
                ))
                .await
                .unwrap(),
        );
        assert_eq!(
            proj.state,
            AutomationEvaluationState::Failed,
            "for_each exceeding max_step_activations MUST evaluate as Failed in {mode}"
        );
        let pub_err = remote_err(
            client
                .send_command(&cmd_env(
                    auth,
                    base + 4,
                    base + 4,
                    Some(pid),
                    did,
                    Revision::new(2),
                    "PublishAutomationVersion",
                    json!({
                        "draft_id": did_s,
                        "draft_revision": 2,
                        "evaluation_id": eid
                    }),
                ))
                .await,
        );
        assert_eq!(pub_err.reason_code, Some(ReasonCode::EvidenceUnavailable));
    }

    // Case (ii): sequence containing Fail evaluated with `"dry_run": false` (no data_revision_id, no oracles).
    let fail_seq_wf = serde_json::to_string_pretty(&json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.adv.dryrun.false",
        "version": 1,
        "name": "Sequence Fail bypass dry_run=false",
        "description": "Case (ii)",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": 10,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "seq_root",
            "kind": "sequence",
            "steps": [
                action_step("s1"),
                {
                    "id": "s_fail",
                    "kind": "fail",
                    "code": "EXPECTED_FAIL",
                    "message": "Fail must reject dry_run=false too"
                }
            ]
        },
        "completion": {
            "success_when": { "op": "eq", "path": "/results/seq_root/status", "value": "succeeded" }
        }
    }))
    .unwrap();
    let d_false = Uuid::from_u128(0xD2A1_2001);
    let d_false_s = d_false.to_string();
    client
        .send_command(&cmd_env(
            auth,
            200,
            200,
            Some(pid),
            d_false,
            Revision::INITIAL,
            "CreateAutomationDraft",
            json!({
                "entry_id": "auto.adv.dryrun.false",
                "discovery_receipt_id": disc_id,
                "supported_modes": ["replay"],
                "content": fail_seq_wf
            }),
        ))
        .await
        .unwrap();
    client
        .send_command(&cmd_env(
            auth,
            201,
            201,
            Some(pid),
            d_false,
            Revision::new(1),
            "ValidateAutomationDraft",
            json!({ "draft_id": d_false_s, "draft_revision": 1 }),
        ))
        .await
        .unwrap();
    let eval_false_res = client
        .send_command(&cmd_env(
            auth,
            202,
            202,
            Some(pid),
            d_false,
            Revision::new(2),
            "EvaluateAutomationDraft",
            json!({
                "draft_id": d_false_s,
                "draft_revision": 2,
                "automation_mode": "replay",
                "model_policy": "forbidden",
                "target": "fixture",
                "dry_run": false
            }),
        ))
        .await
        .unwrap();
    let eval_false_id = eval_false_res
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-evaluation:"))
        .unwrap()
        .to_owned();
    let eval_false_proj: AutomationEvaluationProjection = decode_query(
        client
            .query(&qry_env(
                203,
                Some(pid),
                "GetAutomationEvaluation",
                json!({ "evaluation_id": eval_false_id }),
            ))
            .await
            .unwrap(),
    );
    assert_eq!(
        eval_false_proj.state,
        AutomationEvaluationState::Failed,
        "dry_run=false must NEVER produce a Passed evaluation on a workflow containing Fail"
    );
    let pub_false = remote_err(
        client
            .send_command(&cmd_env(
                auth,
                204,
                204,
                Some(pid),
                d_false,
                Revision::new(2),
                "PublishAutomationVersion",
                json!({
                    "draft_id": d_false_s,
                    "draft_revision": 2,
                    "evaluation_id": eval_false_id
                }),
            ))
            .await,
    );
    assert_eq!(pub_false.reason_code, Some(ReasonCode::EvidenceUnavailable));

    // Case (iii): for_each whose body unconditionally fails, evaluated with dry_run=true and WITHOUT data_revision_id.
    let fail_fe_wf = serde_json::to_string_pretty(&json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.adv.fe.fail",
        "version": 1,
        "name": "ForEach with Fail body without data_revision_id",
        "description": "Case (iii)",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": 10,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "fe_fail_root",
            "kind": "for_each",
            "items": { "source": "path", "path": "/input/rows" },
            "max_items": 3,
            "batch_size": 1,
            "body": {
                "id": "item_seq",
                "kind": "sequence",
                "steps": [
                    action_step("item_act"),
                    {
                        "id": "item_fail",
                        "kind": "fail",
                        "code": "ITEM_FAIL",
                        "message": "Fail in for_each body"
                    }
                ]
            }
        },
        "completion": {
            "success_when": { "op": "exists", "path": "/results/fe_fail_root/outputs" }
        }
    }))
    .unwrap();
    let d_fe_fail = Uuid::from_u128(0xD2A1_3001);
    let d_fe_fail_s = d_fe_fail.to_string();
    client
        .send_command(&cmd_env(
            auth,
            300,
            300,
            Some(pid),
            d_fe_fail,
            Revision::INITIAL,
            "CreateAutomationDraft",
            json!({
                "entry_id": "auto.adv.fe.fail",
                "discovery_receipt_id": disc_id,
                "supported_modes": ["replay"],
                "content": fail_fe_wf
            }),
        ))
        .await
        .unwrap();
    client
        .send_command(&cmd_env(
            auth,
            301,
            301,
            Some(pid),
            d_fe_fail,
            Revision::new(1),
            "ValidateAutomationDraft",
            json!({ "draft_id": d_fe_fail_s, "draft_revision": 1 }),
        ))
        .await
        .unwrap();
    let eval_fe_fail_r = client
        .send_command(&cmd_env(
            auth,
            302,
            302,
            Some(pid),
            d_fe_fail,
            Revision::new(2),
            "EvaluateAutomationDraft",
            json!({
                "draft_id": d_fe_fail_s,
                "draft_revision": 2,
                "automation_mode": "replay",
                "model_policy": "forbidden",
                "target": "fixture",
                "dry_run": true
            }),
        ))
        .await
        .unwrap();
    let eval_fe_fail_id = eval_fe_fail_r
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-evaluation:"))
        .unwrap()
        .to_owned();
    let eval_fe_fail_proj: AutomationEvaluationProjection = decode_query(
        client
            .query(&qry_env(
                303,
                Some(pid),
                "GetAutomationEvaluation",
                json!({ "evaluation_id": eval_fe_fail_id }),
            ))
            .await
            .unwrap(),
    );
    assert_eq!(
        eval_fe_fail_proj.state,
        AutomationEvaluationState::Failed,
        "for_each with Fail body evaluated without data_revision_id MUST fail"
    );
    let pub_fe_fail = remote_err(
        client
            .send_command(&cmd_env(
                auth,
                304,
                304,
                Some(pid),
                d_fe_fail,
                Revision::new(2),
                "PublishAutomationVersion",
                json!({
                    "draft_id": d_fe_fail_s,
                    "draft_revision": 2,
                    "evaluation_id": eval_fe_fail_id
                }),
            ))
            .await,
    );
    assert_eq!(
        pub_fe_fail.reason_code,
        Some(ReasonCode::EvidenceUnavailable)
    );

    handle
        .shutdown_graceful("adv dryrun test done")
        .await
        .expect("shutdown");
}
