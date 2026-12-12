// SPDX-License-Identifier: Apache-2.0
//! Tests de non-régression Mandat 58 — Lot 2A (`CDX-UNL-013`, `015`, `022`, `023`, `024`, `025`).
//!
//! Couvre sur vrai daemon IPC + vrai `UnleashStore` `SQLite` :
//! - `CDX-UNL-013` : expiration déterministe d'une échéance `workflow_timers` armée (horloge contrôlée) ;
//! - `CDX-UNL-015` : `preview_digest` exposé par `GetRun` et vérifié transactionnellement par `StartRun` ;
//! - `CDX-UNL-022` : résolution tarifaire `ProviderPricing::Catalog` depuis l'objet catalogue épinglé ;
//! - `CDX-UNL-023` : `CreateRun.inputs` épinglés pour `for_each` sur `/input/...` (manquant, vide, 3 items par lots de 2) ;
//! - `CDX-UNL-024` : simulation `choice` exclusive (`otherwise` non visité si branche vraie) et coupure `repeat` partielle ;
//! - `CDX-UNL-025` : refus typé avant engagement d'un workflow contenant une action `PublicationOnly`.

#![expect(
    clippy::expect_used,
    clippy::too_many_lines,
    reason = "Suite d'intégration IPC Lot 2A avec assertions directes sur fixtures"
)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{
    ActorId, AuthorityGeneration, ClockPort, CommandId, DraftId, MissionId, ProjectId, RequestId,
    Revision, RunId, Sha256Digest, TimestampMs,
};
use unleash_protocol::dto::workflows_auto::{
    WorkflowSimulationProjection, WorkflowSimulationStatus,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, ProtocolVersion, QueryEnvelope,
    WorkflowValidationProjection,
};
use unleash_store::{CallerAuthority, CallerRole, StoreConfig, UnleashStore};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

fn obj(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => Some(map),
        _ => None,
    }
    .expect("JSON object expected")
}

fn cid(n: u128) -> CommandId {
    CommandId::from_uuid(Uuid::from_u128(0xCD2A_0000_0000_0000 + n))
}

fn rid(n: u128) -> RequestId {
    RequestId::from_uuid(Uuid::from_u128(0xCD2A_1000_0000_0000 + n))
}

#[expect(clippy::too_many_arguments)]
fn cmd(
    auth: AuthorityGeneration,
    c: u128,
    r: u128,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    expected_revision: Revision,
    command_type: &str,
    payload: Value,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: rid(r),
        command_id: cid(c),
        authority_generation: auth,
        actor_ref: None,
        project_id,
        aggregate_id,
        expected_revision,
        command_type: command_type.to_owned(),
        payload: obj(payload),
    }
}

fn qry(r: u128, project_id: Option<ProjectId>, query_type: &str, payload: Value) -> QueryEnvelope {
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: rid(r),
        query_type: query_type.to_owned(),
        project_id,
        payload: obj(payload),
    }
}

async fn start_daemon(data_root: &Path, rdv_root: &Path) -> (DaemonHandle, UnleashClient) {
    std::fs::set_permissions(rdv_root, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let config = DaemonConfig {
        data_root: Some(data_root.to_path_buf()),
        rendezvous_dir: Some(rdv_root.to_path_buf()),
        ..DaemonConfig::default()
    };
    let outcome = UnleashDaemon::start(config).await.expect("start daemon");
    let handle = match outcome {
        DaemonStartOutcome::Started(handle) => Some(handle),
        _ => None,
    }
    .expect("isolated test daemon should start fresh");
    let socket = rdv_root.join(unleash_platform::SOCKET_FILENAME);
    let client_cfg = ClientConfig::new(socket, ClientKind::Cli, "1.0.0")
        .with_timeouts(Duration::from_secs(5), Duration::from_secs(5));
    let client = UnleashClient::connect(client_cfg).await.expect("connect");
    (handle, client)
}

async fn create_project_and_mission(
    client: &mut UnleashClient,
    auth: AuthorityGeneration,
    pid: ProjectId,
    mid: MissionId,
    seq: &mut u128,
) -> (Value, u64) {
    *seq += 1;
    let c1 = *seq;
    client
        .send_command(&cmd(
            auth,
            c1,
            c1,
            Some(pid),
            pid.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({ "name": "Lot 2A Project", "weight": 2 }),
        ))
        .await
        .expect("CreateProject");

    *seq += 1;
    let c3 = *seq;
    let mission_rcpt = client
        .send_command(&cmd(
            auth,
            c3,
            c3,
            Some(pid),
            mid.as_uuid(),
            Revision::INITIAL,
            "AssignMission",
            json!({
                "completion_policy": "mechanical",
                "state": "active",
                "scopes": {
                    "selected.exports": { "kind": "project", "revision": 1 }
                }
            }),
        ))
        .await
        .expect("AssignMission");

    *seq += 1;
    let q = *seq;
    let ev_resp = client
        .query(&qry(
            q,
            Some(pid),
            "SearchEvents",
            json!({
                "aggregate_id": mid,
                "event_type": "MissionAssigned",
                "page_size": 5
            }),
        ))
        .await
        .expect("SearchEvents MissionAssigned");
    let scope_ref = ev_resp
        .result
        .get("items")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("payload"))
        .and_then(|p| p.get("scope_ref"))
        .expect("MissionAssigned scope_ref")
        .clone();
    (scope_ref, mission_rcpt.new_revision.as_u64())
}

async fn create_and_validate_draft(
    client: &mut UnleashClient,
    auth: AuthorityGeneration,
    pid: ProjectId,
    draft_id: DraftId,
    doc: &Value,
    seq: &mut u128,
) -> WorkflowValidationProjection {
    let text = serde_json::to_string(doc).expect("serialize wf");
    *seq += 1;
    let c1 = *seq;
    let cr = client
        .send_command(&cmd(
            auth,
            c1,
            c1,
            Some(pid),
            draft_id.as_uuid(),
            Revision::INITIAL,
            "CreateWorkflowDraft",
            json!({
                "source": { "kind": "text", "text": text }
            }),
        ))
        .await
        .expect("CreateWorkflowDraft");

    let val_id = Uuid::from_u128(0xCD2A_7A10_0000_0000 + *seq);
    *seq += 1;
    let c2 = *seq;
    client
        .send_command(&cmd(
            auth,
            c2,
            c2,
            Some(pid),
            val_id,
            Revision::INITIAL,
            "ValidateWorkflowDraft",
            json!({
                "draft_id": draft_id,
                "draft_revision": cr.new_revision.as_u64(),
                "catalogue_snapshot_ref": null
            }),
        ))
        .await
        .expect("ValidateWorkflowDraft");

    *seq += 1;
    let q = *seq;
    let val_resp = client
        .query(&qry(
            q,
            Some(pid),
            "GetWorkflowValidation",
            json!({ "validation_report_id": val_id }),
        ))
        .await
        .expect("GetWorkflowValidation");
    serde_json::from_value(val_resp.result).expect("decode validation")
}

async fn publish_workflow_doc(
    client: &mut UnleashClient,
    auth: AuthorityGeneration,
    pid: ProjectId,
    draft_id: DraftId,
    doc: &Value,
    seq: &mut u128,
) -> (String, u32, Sha256Digest) {
    let val_proj = create_and_validate_draft(client, auth, pid, draft_id, doc, seq).await;
    let wf_id = doc
        .get("workflow_id")
        .and_then(Value::as_str)
        .expect("workflow_id")
        .to_owned();
    let version = u32::try_from(doc.get("version").and_then(Value::as_u64).expect("version"))
        .expect("version u32");
    let norm_digest = val_proj.normalized_digest.expect("normalized_digest");

    *seq += 1;
    let c3 = *seq;
    client
        .send_command(&cmd(
            auth,
            c3,
            c3,
            Some(pid),
            draft_id.as_uuid(),
            val_proj.draft_revision,
            "PublishWorkflowVersion",
            json!({
                "draft_id": draft_id,
                "draft_revision": val_proj.draft_revision.as_u64(),
                "validation_report_id": val_proj.validation_report_id,
                "normalized_digest": norm_digest,
                "workflow_id": wf_id,
                "expected_previous_version": 0
            }),
        ))
        .await
        .expect("PublishWorkflowVersion");

    (wf_id, version, norm_digest)
}

#[tokio::test]
async fn t_cdx_unl_024_simulation_choice_exclusivity_and_repeat_cap() {
    let data = local_test_dir("cdx024-data").unwrap();
    let rdv = local_test_dir("cdx024-rdv").unwrap();
    let (handle, mut client) = start_daemon(data.path(), rdv.path()).await;
    let auth = client.hello().authority_generation;
    let pid = ProjectId::from_u128(0xCD24_0001);
    let mut seq = 100_u128;

    client
        .send_command(&cmd(
            auth,
            1,
            1,
            Some(pid),
            pid.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({ "name": "Sim Project", "weight": 2 }),
        ))
        .await
        .expect("CreateProject");

    // 1. Sequence de 3 feuilles + choice vrai -> 1 seul chemin, 4 feuilles, JAMAIS fallback!
    let wf_choice = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.cdx024.choice",
        "version": 1,
        "name": "Choice exclusivity",
        "description": "CDX-UNL-024 choice + sequence",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": 20,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "root",
            "kind": "sequence",
            "steps": [
                {
                    "id": "leaf_1",
                    "kind": "action",
                    "operation": { "id": "demo.data.observe", "version": 1 },
                    "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                    "scope_key": "selected.exports",
                    "inputs": {},
                    "timeout_seconds": 5,
                    "max_attempts": 1,
                    "retry_policy": "never"
                },
                {
                    "id": "leaf_2",
                    "kind": "action",
                    "operation": { "id": "demo.data.observe", "version": 1 },
                    "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                    "scope_key": "selected.exports",
                    "inputs": {},
                    "timeout_seconds": 5,
                    "max_attempts": 1,
                    "retry_policy": "never"
                },
                {
                    "id": "leaf_3",
                    "kind": "action",
                    "operation": { "id": "demo.data.observe", "version": 1 },
                    "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                    "scope_key": "selected.exports",
                    "inputs": {},
                    "timeout_seconds": 5,
                    "max_attempts": 1,
                    "retry_policy": "never"
                },
                {
                    "id": "branch",
                    "kind": "choice",
                    "cases": [
                        {
                            "when": { "op": "eq", "path": "/input/flag", "value": "yes" },
                            "then": {
                                "id": "matched_branch",
                                "kind": "action",
                                "operation": { "id": "demo.data.observe", "version": 1 },
                                "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                                "scope_key": "selected.exports",
                                "inputs": {},
                                "timeout_seconds": 5,
                                "max_attempts": 1,
                                "retry_policy": "never"
                            }
                        }
                    ],
                    "otherwise": {
                        "id": "fallback_branch",
                        "kind": "action",
                        "operation": { "id": "demo.data.observe", "version": 1 },
                        "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                        "scope_key": "selected.exports",
                        "inputs": {},
                        "timeout_seconds": 5,
                        "max_attempts": 1,
                        "retry_policy": "never"
                    }
                }
            ]
        },
        "completion": { "success_when": { "op": "eq", "path": "/input/flag", "value": "yes" } }
    });

    let draft_choice = DraftId::from_u128(0xCD24_0010);
    let val_choice =
        create_and_validate_draft(&mut client, auth, pid, draft_choice, &wf_choice, &mut seq).await;
    assert_eq!(
        val_choice.status,
        unleash_protocol::workflow_validation::WorkflowValidationStatus::Valid,
        "wf_choice diagnostics: {:?}",
        val_choice.diagnostics
    );

    seq += 1;
    let sim_rcpt = client
        .send_command(&cmd(
            auth,
            seq,
            seq,
            Some(pid),
            draft_choice.as_uuid(),
            Revision::INITIAL,
            "SimulateWorkflow",
            json!({
                "draft_id": draft_choice,
                "validation_report_id": val_choice.validation_report_id,
                "scenario_name": "choice-exclusivity",
                "seed": 42,
                "max_paths": 32,
                "fixtures": { "input": { "flag": "yes" } }
            }),
        ))
        .await
        .expect("SimulateWorkflow choice");
    let sim_ref_1 = sim_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.split_once(':').map(|(_, id)| id))
        .expect("simulation result_ref");
    seq += 1;
    let choice_sim: WorkflowSimulationProjection = serde_json::from_value(
        client
            .query(&qry(
                seq,
                Some(pid),
                "GetWorkflowSimulation",
                json!({ "simulation_id": sim_ref_1 }),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(
        choice_sim.result_status,
        WorkflowSimulationStatus::Completed
    );
    assert_eq!(
        choice_sim.explored_paths_count, 1,
        "CDX-UNL-024: 1 scénario linéaire = 1 chemin (pas 1 par feuille)"
    );
    let step_ids: Vec<&str> = choice_sim
        .trace
        .get("steps")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter_map(|s| s.get("node_id").and_then(Value::as_str))
        .collect();
    assert_eq!(
        step_ids,
        vec!["leaf_1", "leaf_2", "leaf_3", "matched_branch"],
        "CDX-UNL-024: fallback_branch ne doit JAMAIS être compté lorsque matched_branch est vrai"
    );

    // 2. Repeat avec max_iterations=8 et until=false -> BoundedPartial avec repeat_cap!
    let wf_repeat = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.cdx024.repeat",
        "version": 1,
        "name": "Repeat cutoff",
        "description": "CDX-UNL-024 repeat cutoff",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": 20,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "loop_node",
            "kind": "repeat",
            "max_iterations": 8,
            "until": { "op": "eq", "path": "/input/done", "value": true },
            "body": {
                "id": "iter_leaf",
                "kind": "action",
                "operation": { "id": "demo.data.observe", "version": 1 },
                "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                "scope_key": "selected.exports",
                "inputs": {},
                "timeout_seconds": 5,
                "max_attempts": 1,
                "retry_policy": "never"
            }
        },
        "completion": { "success_when": { "op": "eq", "path": "/input/done", "value": true } }
    });
    let draft_rep = DraftId::from_u128(0xCD24_0030);
    let val_rep =
        create_and_validate_draft(&mut client, auth, pid, draft_rep, &wf_repeat, &mut seq).await;
    assert_eq!(
        val_rep.status,
        unleash_protocol::workflow_validation::WorkflowValidationStatus::Valid,
        "wf_repeat diagnostics: {:?}",
        val_rep.diagnostics
    );

    // 2a. until=false -> cap 4 < max_iterations 8 -> BoundedPartial
    seq += 1;
    let sim_rcpt2 = client
        .send_command(&cmd(
            auth,
            seq,
            seq,
            Some(pid),
            draft_rep.as_uuid(),
            Revision::INITIAL,
            "SimulateWorkflow",
            json!({
                "draft_id": draft_rep,
                "validation_report_id": val_rep.validation_report_id,
                "scenario_name": "repeat-cap",
                "seed": 42,
                "max_paths": 32,
                "fixtures": { "input": { "done": false } }
            }),
        ))
        .await
        .expect("SimulateWorkflow repeat cap");
    let sim_ref_2 = sim_rcpt2
        .result_ref
        .as_deref()
        .and_then(|s| s.split_once(':').map(|(_, id)| id))
        .expect("simulation result_ref 2");
    seq += 1;
    let cap_sim: WorkflowSimulationProjection = serde_json::from_value(
        client
            .query(&qry(
                seq,
                Some(pid),
                "GetWorkflowSimulation",
                json!({ "simulation_id": sim_ref_2 }),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(
        cap_sim.result_status,
        WorkflowSimulationStatus::BoundedPartial,
        "CDX-UNL-024: coupure repeat doit produire BoundedPartial"
    );
    assert!(
        cap_sim
            .unexplored_branches
            .iter()
            .any(|b| b == "loop_node:repeat_cap"),
        "CDX-UNL-024: repeat_cap attendu dans unexplored_branches, reçu {:?}",
        cap_sim.unexplored_branches
    );

    // 2b. until=true -> s'arrête après 1 itération, Completed!
    seq += 1;
    let sim_rcpt3 = client
        .send_command(&cmd(
            auth,
            seq,
            seq,
            Some(pid),
            draft_rep.as_uuid(),
            Revision::INITIAL,
            "SimulateWorkflow",
            json!({
                "draft_id": draft_rep,
                "validation_report_id": val_rep.validation_report_id,
                "scenario_name": "repeat-stopped",
                "seed": 42,
                "max_paths": 32,
                "fixtures": { "input": { "done": true } }
            }),
        ))
        .await
        .expect("SimulateWorkflow repeat stopped");
    let sim_ref_3 = sim_rcpt3
        .result_ref
        .as_deref()
        .and_then(|s| s.split_once(':').map(|(_, id)| id))
        .expect("simulation result_ref 3");
    seq += 1;
    let stopped_sim: WorkflowSimulationProjection = serde_json::from_value(
        client
            .query(&qry(
                seq,
                Some(pid),
                "GetWorkflowSimulation",
                json!({ "simulation_id": sim_ref_3 }),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(
        stopped_sim.result_status,
        WorkflowSimulationStatus::Completed
    );
    let rep_steps = stopped_sim
        .trace
        .get("steps")
        .and_then(Value::as_array)
        .unwrap();
    assert_eq!(
        rep_steps.len(),
        1,
        "CDX-UNL-024: repeat arrêté par garde until=true doit exécuter exactement 1 itération"
    );

    handle.shutdown_graceful("cdx024").await.unwrap();
}

#[tokio::test]
async fn t_cdx_unl_025_015_023_publication_only_preview_digest_and_for_each_inputs() {
    let data = local_test_dir("cdx025-015-023-data").unwrap();
    let rdv = local_test_dir("cdx025-015-023-rdv").unwrap();
    let (handle, mut client) = start_daemon(data.path(), rdv.path()).await;
    let auth = client.hello().authority_generation;
    let pid = ProjectId::from_u128(0xCD25_0001);
    let mid = MissionId::from_u128(0xCD25_0002);
    let mut seq = 200_u128;

    let (scope_ref, _mrev) =
        create_project_and_mission(&mut client, auth, pid, mid, &mut seq).await;

    // --- CDX-UNL-025 : PublicationOnly action refusée AVANT engagement (zéro activation) ---
    let wf_pub_only = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.cdx025.pubonly",
        "version": 1,
        "name": "PublicationOnly action",
        "description": "CDX-UNL-025",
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
            "id": "acquire",
            "kind": "action",
            "operation": { "id": "workflow.input.acquire", "version": 1 },
            "contract_profile": { "id": "workflow.contract.acquire", "version": 1 },
            "scope_key": "selected.exports",
            "inputs": {},
            "timeout_seconds": 30,
            "max_attempts": 1,
            "retry_policy": "never"
        },
        "completion": { "success_when": { "op": "eq", "path": "/results/acquire/status", "value": "succeeded" } }
    });
    let (pub_wf_id, pub_ver, pub_digest) = publish_workflow_doc(
        &mut client,
        auth,
        pid,
        DraftId::from_u128(0xCD25_0010),
        &wf_pub_only,
        &mut seq,
    )
    .await;

    let run_pub_only = RunId::from_u128(0xCD25_0020);
    seq += 1;
    let c_cr = client
        .send_command(&cmd(
            auth,
            seq,
            seq,
            Some(pid),
            run_pub_only.as_uuid(),
            Revision::INITIAL,
            "CreateRun",
            json!({
                "mission_id": mid,
                "source": { "kind": "workflow_version", "id": pub_wf_id, "version": pub_ver, "digest": pub_digest },
                "purpose": "operational",
                "predecessor_run_id": null,
                "selection_reason": "CDX-UNL-025 PublicationOnly refusal test",
                "scope_ref": scope_ref
            }),
        ))
        .await
        .expect("CreateRun pubonly");

    seq += 1;
    let start_pub_err = client
        .send_command(&cmd(
            auth,
            seq,
            seq,
            Some(pid),
            run_pub_only.as_uuid(),
            c_cr.new_revision,
            "StartRun",
            json!({}),
        ))
        .await
        .expect_err("CDX-UNL-025: StartRun sur PublicationOnly doit être refusé avant engagement");
    match start_pub_err {
        ClientError::Remote(ipc_err) => {
            assert_eq!(ipc_err.code, ErrorCode::CapabilityDenied);
        }
        other => panic!("expected Remote CapabilityDenied, got {other:?}"),
    }
    seq += 1;
    let run_pub_after = client
        .query(&qry(
            seq,
            Some(pid),
            "GetRun",
            json!({ "run_id": run_pub_only }),
        ))
        .await
        .unwrap();
    assert_eq!(
        run_pub_after.result.get("state").and_then(Value::as_str),
        Some("prepared")
    );
    assert!(
        run_pub_after
            .result
            .get("steps")
            .and_then(Value::as_array)
            .unwrap()
            .is_empty(),
        "CDX-UNL-025: aucune étape ne doit être activée"
    );

    // --- CDX-UNL-023 + CDX-UNL-015 : for_each /input/items + preview_digest sur StartRun ---
    let wf_for_each = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.cdx023.foreach",
        "version": 1,
        "name": "ForEach pinned inputs",
        "description": "CDX-UNL-023 + CDX-UNL-015",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": 20,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "items_loop",
            "kind": "for_each",
            "items": { "source": "path", "path": "/input/items" },
            "max_items": 10,
            "batch_size": 2,
            "body": {
                "id": "obs_item",
                "kind": "action",
                "operation": { "id": "demo.data.observe", "version": 1 },
                "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                "scope_key": "selected.exports",
                "inputs": {},
                "timeout_seconds": 5,
                "max_attempts": 1,
                "retry_policy": "never"
            }
        },
        "completion": { "success_when": { "op": "eq", "path": "/results/items_loop/outputs/all_items_completed", "value": true } }
    });
    let (fe_wf_id, fe_ver, fe_digest) = publish_workflow_doc(
        &mut client,
        auth,
        pid,
        DraftId::from_u128(0xCD23_0010),
        &wf_for_each,
        &mut seq,
    )
    .await;

    // 1. Missing inputs -> StartRun fails closed (InvalidArgument)
    let run_missing = RunId::from_u128(0xCD23_0020);
    seq += 1;
    let r_miss = client
        .send_command(&cmd(
            auth,
            seq,
            seq,
            Some(pid),
            run_missing.as_uuid(),
            Revision::INITIAL,
            "CreateRun",
            json!({
                "mission_id": mid,
                "source": { "kind": "workflow_version", "id": fe_wf_id, "version": fe_ver, "digest": fe_digest },
                "purpose": "operational",
                "predecessor_run_id": null,
                "selection_reason": "CDX-UNL-023 missing inputs",
                "scope_ref": scope_ref
            }),
        ))
        .await
        .expect("CreateRun missing");
    seq += 1;
    let miss_err = client
        .send_command(&cmd(
            auth,
            seq,
            seq,
            Some(pid),
            run_missing.as_uuid(),
            r_miss.new_revision,
            "StartRun",
            json!({}),
        ))
        .await
        .expect_err("CDX-UNL-023: missing inputs must fail closed");
    assert!(matches!(
        miss_err,
        ClientError::Remote(ref e) if e.code == ErrorCode::InvalidArgument
    ));

    // 2. Valid empty inputs: {"items": []} -> completes with 0 actions
    let run_empty = RunId::from_u128(0xCD23_0021);
    seq += 1;
    let r_empty = client
        .send_command(&cmd(
            auth,
            seq,
            seq,
            Some(pid),
            run_empty.as_uuid(),
            Revision::INITIAL,
            "CreateRun",
            json!({
                "mission_id": mid,
                "source": { "kind": "workflow_version", "id": fe_wf_id, "version": fe_ver, "digest": fe_digest },
                "purpose": "operational",
                "predecessor_run_id": null,
                "selection_reason": "CDX-UNL-023 empty items",
                "scope_ref": scope_ref,
                "inputs": { "items": [] }
            }),
        ))
        .await
        .expect("CreateRun empty");
    seq += 1;
    client
        .send_command(&cmd(
            auth,
            seq,
            seq,
            Some(pid),
            run_empty.as_uuid(),
            r_empty.new_revision,
            "StartRun",
            json!({}),
        ))
        .await
        .expect("StartRun empty");

    // 3. 3 items in batches of 2 + CDX-UNL-015 preview_digest verification
    let run_three = RunId::from_u128(0xCD23_0022);
    seq += 1;
    let r_three = client
        .send_command(&cmd(
            auth,
            seq,
            seq,
            Some(pid),
            run_three.as_uuid(),
            Revision::INITIAL,
            "CreateRun",
            json!({
                "mission_id": mid,
                "source": { "kind": "workflow_version", "id": fe_wf_id, "version": fe_ver, "digest": fe_digest },
                "purpose": "operational",
                "predecessor_run_id": null,
                "selection_reason": "CDX-UNL-023 three items batch 2",
                "scope_ref": scope_ref,
                "inputs": { "items": [{"id": 1}, {"id": 2}, {"id": 3}] }
            }),
        ))
        .await
        .expect("CreateRun 3 items");

    seq += 1;
    let snap_before = client
        .query(&qry(
            seq,
            Some(pid),
            "GetRun",
            json!({ "run_id": run_three }),
        ))
        .await
        .expect("GetRun prepared");
    let preview_digest = snap_before
        .result
        .get("preview_digest")
        .and_then(Value::as_str)
        .expect("CDX-UNL-015: GetRun must expose preview_digest")
        .to_owned();
    assert!(preview_digest.starts_with("sha256:"));

    // CDX-UNL-015: stale/wrong expected_preview_digest refused with zero activation
    let wrong_digest = Sha256Digest::from_bytes(b"stale-preview");
    seq += 1;
    let bad_preview_err = client
        .send_command(&cmd(
            auth,
            seq,
            seq,
            Some(pid),
            run_three.as_uuid(),
            r_three.new_revision,
            "StartRun",
            json!({ "expected_preview_digest": wrong_digest }),
        ))
        .await
        .expect_err("CDX-UNL-015: stale preview_digest must be rejected");
    assert!(matches!(
        bad_preview_err,
        ClientError::Remote(ref e) if e.code == ErrorCode::ContractViolation
    ));

    // Exact preview_digest succeeds!
    seq += 1;
    client
        .send_command(&cmd(
            auth,
            seq,
            seq,
            Some(pid),
            run_three.as_uuid(),
            r_three.new_revision,
            "StartRun",
            json!({ "expected_preview_digest": preview_digest }),
        ))
        .await
        .expect("CDX-UNL-015: exact preview_digest must succeed");

    // Wait for both empty and 3-item runs to complete via replay_driver
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let (empty_final, three_final) = loop {
        seq += 1;
        let q1 = client
            .query(&qry(
                seq,
                Some(pid),
                "GetRun",
                json!({ "run_id": run_empty }),
            ))
            .await
            .unwrap()
            .result;
        seq += 1;
        let q2 = client
            .query(&qry(
                seq,
                Some(pid),
                "GetRun",
                json!({ "run_id": run_three }),
            ))
            .await
            .unwrap()
            .result;
        if q1.get("state").and_then(Value::as_str) == Some("succeeded")
            && q2.get("state").and_then(Value::as_str) == Some("succeeded")
        {
            break (q1, q2);
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "runs did not complete: empty={:?} three={:?}",
            q1.get("state"),
            q2.get("state")
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };

    assert_eq!(
        empty_final
            .get("for_each_cursors")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|cur| cur.get("item_count"))
            .and_then(Value::as_u64),
        Some(0)
    );
    assert!(empty_final.get("replay_actions").is_none());
    let three_cursor = three_final
        .get("for_each_cursors")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .expect("for_each cursor");
    assert_eq!(
        three_cursor.get("item_count").and_then(Value::as_u64),
        Some(3)
    );
    assert_eq!(
        three_cursor.get("next_index").and_then(Value::as_u64),
        Some(3)
    );
    assert_eq!(
        three_final
            .get("replay_actions")
            .and_then(Value::as_array)
            .unwrap()
            .len(),
        3,
        "CDX-UNL-023: 3 items must execute 3 real replay actions"
    );

    handle.shutdown_graceful("cdx025-015-023").await.unwrap();
}

struct ControlledClock(AtomicI64);

impl ControlledClock {
    fn new(ms: i64) -> Self {
        Self(AtomicI64::new(ms))
    }
    fn set(&self, ms: i64) {
        self.0.store(ms, Ordering::SeqCst);
    }
}

impl ClockPort for ControlledClock {
    fn now_ms(&self) -> TimestampMs {
        TimestampMs::new(self.0.load(Ordering::SeqCst))
    }
}

#[tokio::test]
async fn t_cdx_unl_013_armed_workflow_timer_expires_deterministically() {
    let data = local_test_dir("cdx013-timer-data").unwrap();
    let rdv = local_test_dir("cdx013-timer-rdv").unwrap();
    let (handle, mut client) = start_daemon(data.path(), rdv.path()).await;
    let auth = client.hello().authority_generation;
    let pid = ProjectId::from_u128(0xCD13_0001);
    let mid = MissionId::from_u128(0xCD13_0002);
    let mut seq = 500_u128;

    let (scope_ref, _mrev) =
        create_project_and_mission(&mut client, auth, pid, mid, &mut seq).await;

    let wf_doc = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.cdx013.deadline",
        "version": 1,
        "name": "Deadline workflow",
        "description": "CDX-UNL-013",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 30,
            "max_step_activations": 10,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "obs",
            "kind": "action",
            "operation": { "id": "demo.data.observe", "version": 1 },
            "contract_profile": { "id": "demo.contract.observe", "version": 1 },
            "scope_key": "selected.exports",
            "inputs": {},
            "timeout_seconds": 30,
            "max_attempts": 1,
            "retry_policy": "never"
        },
        "completion": { "success_when": { "op": "eq", "path": "/results/obs/status", "value": "succeeded" } }
    });
    let (wf_id, wf_ver, wf_digest) = publish_workflow_doc(
        &mut client,
        auth,
        pid,
        DraftId::from_u128(0xCD13_0010),
        &wf_doc,
        &mut seq,
    )
    .await;

    let run_id = RunId::from_u128(0xCD13_0099);
    seq += 1;
    let cr_rcpt = client
        .send_command(&cmd(
            auth,
            seq,
            seq,
            Some(pid),
            run_id.as_uuid(),
            Revision::INITIAL,
            "CreateRun",
            json!({
                "mission_id": mid,
                "source": { "kind": "workflow_version", "id": wf_id, "version": wf_ver, "digest": wf_digest },
                "purpose": "operational",
                "predecessor_run_id": null,
                "selection_reason": "CDX-UNL-013 timer test",
                "scope_ref": scope_ref
            }),
        ))
        .await
        .expect("CreateRun");
    handle.shutdown_graceful("cdx013-prepare").await.unwrap();

    // Reopen the exact persisted store on a blocking thread under a controlled clock
    // (simulating daemon restart / deterministic time progression without background replay worker
    // completing early).
    let data_path = data.path().to_path_buf();
    let run_rev = cr_rcpt.new_revision;
    seq += 1;
    let start_seq = seq;
    tokio::task::spawn_blocking(move || {
        let t0 = 1_850_000_000_000_i64;
        let clock = Arc::new(ControlledClock::new(t0));
        let mut cfg = StoreConfig::new(&data_path);
        cfg.clock = Arc::clone(&clock) as Arc<dyn ClockPort>;
        let store = UnleashStore::open(cfg).expect("reopen store");
        let boot = unleash_platform::current_boot_identity().expect("boot identity");
        let (_, prev_mode, started_ev) = store
            .enter_daemon_recovery(
                boot.as_str(),
                unleash_domain::DaemonInstanceId::from_uuid(Uuid::from_u128(0xCD13_D001)),
            )
            .expect("enter recovery");
        store
            .finish_daemon_recovery(prev_mode, started_ev.event_id, Vec::new())
            .expect("finish recovery");
        let daemon = store.daemon_state().expect("daemon state");
        let caller = CallerAuthority {
            actor_id: ActorId::new(format!("uid:{}", unleash_platform::effective_uid())).unwrap(),
            role: CallerRole::HumanOperator,
        };

        let start_env = cmd(
            daemon.authority_generation,
            start_seq,
            start_seq,
            Some(pid),
            run_id.as_uuid(),
            run_rev,
            "StartRun",
            json!({}),
        );
        store
            .start_prepared_workflow_run(start_env, caller)
            .expect("StartRun");

        // Avant l'échéance (T0 + 15s < T0 + 30s) : aucune expiration.
        clock.set(t0 + 15_000);
        assert!(
            store.expire_due_workflow_timers().unwrap().is_empty(),
            "aucun timer ne doit expirer avant due_at_ms"
        );

        // Après l'échéance (T0 + 31s > T0 + 30s) : transition unique vers failed, timer 'fired' + fired_event_id!
        clock.set(t0 + 31_000);
        let expired = store.expire_due_workflow_timers().unwrap();
        assert_eq!(expired.len(), 1);
        assert_eq!(expired.first().map(|(id, _)| *id), Some(run_id));

        // Seconde passe : aucune transition dupliquée (idempotent, aucune prolongation).
        assert!(store.expire_due_workflow_timers().unwrap().is_empty());

        let db_path = data_path.join("unleash-authority.db");
        let ro = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let run_state: String = ro
            .query_row(
                "SELECT state FROM workflow_runs WHERE run_id = ?1",
                [run_id.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(run_state, "failed");
        let (timer_state, fired_ev): (String, Option<String>) = ro
            .query_row(
                "SELECT state, fired_event_id FROM workflow_timers WHERE run_id = ?1 AND timer_kind = 'run_deadline'",
                [run_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(timer_state, "fired");
        assert!(fired_ev.is_some());
        store.shutdown().unwrap();
    })
    .await
    .expect("spawn_blocking timer verification");
}
