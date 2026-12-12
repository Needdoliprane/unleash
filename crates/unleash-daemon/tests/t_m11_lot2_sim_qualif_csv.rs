// SPDX-License-Identifier: Apache-2.0
//! Tests de non-régression Mandat Actif 11 — Lot 2.1 (simulateur `fail` et `for_each`),
//! Lot 2.2 (qualification CSV 0 ligne sans fabrication `dry-run-0` et rejet `demo.data.render`),
//! et Lot 2.3 (préservation de la colonne d'identité métier `row_id_column`).

#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    reason = "Tests d'intégration déterministes Mandat Actif 11 Lot 2"
)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use serde_json::{Map, Value, json};
use unleash_client::{ClientConfig, CommandCorrelationQueue, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{
    AuthorityGeneration, CommandId, DraftId, MissionId, ProjectId, RequestId, Revision, RunId,
    Sha256Digest,
};
use unleash_protocol::dto::WorkflowSimulationStatus;
use unleash_protocol::{
    ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope, WorkflowValidationProjection,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

fn obj(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => Some(map),
        _ => None,
    }
    .expect("JSON object expected")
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
    .expect("daemon started");
    let socket = rdv_root.join(unleash_platform::SOCKET_FILENAME);
    let client_cfg = ClientConfig::new(socket, ClientKind::Cli, "1.0.0")
        .with_timeouts(Duration::from_secs(10), Duration::from_secs(10));
    let client = UnleashClient::connect(client_cfg).await.expect("connect");
    (handle, client)
}

fn cmd(
    auth: AuthorityGeneration,
    seq: u128,
    pid: Option<ProjectId>,
    agg: Uuid,
    rev: Revision,
    command_type: &str,
    payload: Value,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x2200_0000_0000 + seq),
        command_id: CommandId::from_u128(0x2201_0000_0000 + seq),
        authority_generation: auth,
        project_id: pid,
        aggregate_id: agg,
        expected_revision: rev,
        command_type: command_type.to_owned(),
        payload: obj(payload),
        actor_ref: None,
    }
}

fn qry(seq: u128, pid: Option<ProjectId>, query_type: &str, payload: Value) -> QueryEnvelope {
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x2202_0000_0000 + seq),
        project_id: pid,
        query_type: query_type.to_owned(),
        payload: obj(payload),
    }
}

fn action_node(id: &str, op_id: &str, contract_id: &str) -> Value {
    json!({
        "id": id,
        "kind": "action",
        "operation": { "id": op_id, "version": 1 },
        "contract_profile": { "id": contract_id, "version": 1 },
        "scope_key": "selected.exports",
        "inputs": {},
        "timeout_seconds": 30,
        "max_attempts": 1,
        "retry_policy": "never"
    })
}

async fn setup_project(
    client: &mut UnleashClient,
    auth: AuthorityGeneration,
    pid: ProjectId,
    _root: &Path,
    seq: &mut u128,
) {
    *seq += 1;
    client
        .send_command(&cmd(
            auth,
            *seq,
            Some(pid),
            pid.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({ "name": format!("M11-Lot2-{pid}"), "weight": 2 }),
        ))
        .await
        .expect("CreateProject");
}

async fn import_csv_upload(
    client: &mut UnleashClient,
    auth: AuthorityGeneration,
    pid: ProjectId,
    agg: Uuid,
    csv_bytes: &[u8],
    seq: &mut u128,
) -> String {
    let mut queue = CommandCorrelationQueue::in_memory();
    *seq += 1;
    let import_env = cmd(
        auth,
        *seq,
        Some(pid),
        agg,
        Revision::INITIAL,
        "ImportAutomationData",
        json!({
            "source": {
                "kind": "client_upload",
                "byte_length": csv_bytes.len(),
                "sha256": Sha256Digest::from_bytes(csv_bytes).as_prefixed_str()
            },
            "parser_profile": "rfc4180",
            "max_rows": 10_000
        }),
    );
    let cid = import_env.command_id;
    queue.enqueue(import_env, 1_000).expect("enqueue");
    *seq += 1;
    let (_, import_rcpt) = client
        .upload_and_submit(
            &mut queue,
            cid,
            RequestId::from_u128(0x2203_0000_0000 + *seq),
            csv_bytes,
            1_001,
        )
        .await
        .expect("upload_and_submit CSV");
    import_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-data:"))
        .expect("dr_id")
        .to_owned()
}

#[tokio::test]
async fn t_m11_2_1_simulator_fail_stops_and_for_each_evaluates_per_item_choice() {
    let data = local_test_dir("m11-sim-d").expect("dir");
    let rdv = local_test_dir("m11-sim-r").expect("dir");
    let proj_root = data.path().join("proj-sim");
    let (handle, mut client) = start_daemon(data.path(), rdv.path()).await;
    let auth = client.hello().authority_generation;
    let pid = ProjectId::from_u128(0x2101_0001);
    let mut seq = 10_u128;
    setup_project(&mut client, auth, pid, &proj_root, &mut seq).await;

    // 1. Sequence with Fail followed by a second Action: simulator MUST stop at Fail,
    //    report status=Failed and completion_satisfied=false, and omit the unreachable step.
    let fail_draft_id = DraftId::from_u128(0x2101_0010);
    let fail_wf = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.m11.sim.fail",
        "version": 1,
        "name": "Sim Fail",
        "description": "Fail node in sequence",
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
            "id": "seq_fail",
            "kind": "sequence",
            "steps": [
                action_node("step_before", "demo.data.observe", "demo.contract.observe"),
                { "id": "boom", "kind": "fail", "code": "ABORT_NOW", "message": "stop here" },
                action_node("step_after_unreachable", "demo.data.observe", "demo.contract.observe")
            ]
        },
        "completion": { "success_when": { "op": "eq", "path": "/facts/ok", "value": true } }
    });
    seq += 1;
    let cr1 = client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            fail_draft_id.as_uuid(),
            Revision::INITIAL,
            "CreateWorkflowDraft",
            json!({ "source": { "kind": "text", "text": serde_json::to_string(&fail_wf).expect("json") } }),
        ))
        .await
        .expect("CreateWorkflowDraft fail");

    let val1_id = Uuid::from_u128(0x2101_0011);
    seq += 1;
    client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            val1_id,
            Revision::INITIAL,
            "ValidateWorkflowDraft",
            json!({
                "draft_id": fail_draft_id,
                "draft_revision": cr1.new_revision.as_u64(),
                "catalogue_snapshot_ref": null
            }),
        ))
        .await
        .expect("ValidateWorkflowDraft fail");

    let sim1_id_uuid = Uuid::from_u128(0x2101_0012);
    seq += 1;
    let sim1_rcpt = client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            sim1_id_uuid,
            Revision::INITIAL,
            "SimulateWorkflow",
            json!({
                "draft_id": fail_draft_id,
                "validation_report_id": val1_id,
                "scenario_name": "sim-fail-stop",
                "seed": 1,
                "max_paths": 16,
                "fixtures": { "facts": { "ok": true } }
            }),
        ))
        .await
        .expect("SimulateWorkflow fail");
    let sim1_id = sim1_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("workflow-simulation:"))
        .expect("sim1 id")
        .to_owned();

    seq += 1;
    let sim1 = client
        .query(&qry(
            seq,
            Some(pid),
            "GetWorkflowSimulation",
            json!({ "simulation_id": sim1_id }),
        ))
        .await
        .expect("GetWorkflowSimulation fail")
        .result;
    assert_eq!(
        serde_json::from_value::<WorkflowSimulationStatus>(sim1["result_status"].clone())
            .expect("st"),
        WorkflowSimulationStatus::Failed,
        "fail node must yield Failed simulation status: {sim1}"
    );
    assert_eq!(
        sim1["trace"]["completion_satisfied"].as_bool(),
        Some(false),
        "fail node must force completion_satisfied=false even if fixture matches: {sim1}"
    );
    let step_ids: Vec<&str> = sim1["trace"]["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .filter_map(|s| s["node_id"].as_str())
        .collect();
    assert_eq!(
        step_ids,
        vec!["step_before", "boom"],
        "simulator must stop immediately at Fail and NOT execute step_after_unreachable"
    );

    // 2. ForEach + Choice evaluating /items/loop_rows/value/kind across heterogeneous items.
    let fe_draft_id = DraftId::from_u128(0x2101_0020);
    let fe_wf = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.m11.sim.foreach",
        "version": 1,
        "name": "Sim ForEach Item Choice",
        "description": "Evaluates per-item guards inside for_each",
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
            "id": "loop_rows",
            "kind": "for_each",
            "items": { "source": "path", "path": "/input/rows" },
            "max_items": 5,
            "batch_size": 2,
            "body": {
                "id": "pick_kind",
                "kind": "choice",
                "cases": [{
                    "when": { "op": "eq", "path": "/items/loop_rows/value/kind", "value": "urgent" },
                    "then": action_node("act_urgent", "demo.data.observe", "demo.contract.observe")
                }],
                "otherwise": action_node("act_normal", "demo.data.observe", "demo.contract.observe")
            }
        },
        "completion": { "success_when": { "op": "eq", "path": "/facts/ok", "value": true } }
    });
    seq += 1;
    let cr2 = client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            fe_draft_id.as_uuid(),
            Revision::INITIAL,
            "CreateWorkflowDraft",
            json!({ "source": { "kind": "text", "text": serde_json::to_string(&fe_wf).expect("json") } }),
        ))
        .await
        .expect("CreateWorkflowDraft fe");
    let val2_id = Uuid::from_u128(0x2101_0021);
    seq += 1;
    client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            val2_id,
            Revision::INITIAL,
            "ValidateWorkflowDraft",
            json!({
                "draft_id": fe_draft_id,
                "draft_revision": cr2.new_revision.as_u64(),
                "catalogue_snapshot_ref": null
            }),
        ))
        .await
        .expect("ValidateWorkflowDraft fe");

    let sim2_uuid = Uuid::from_u128(0x2101_0022);
    seq += 1;
    let sim2_rcpt = client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            sim2_uuid,
            Revision::INITIAL,
            "SimulateWorkflow",
            json!({
                "draft_id": fe_draft_id,
                "validation_report_id": val2_id,
                "scenario_name": "sim-fe-items",
                "seed": 2,
                "max_paths": 16,
                "fixtures": {
                    "input": {
                        "rows": [
                            { "id": "R1", "kind": "urgent" },
                            { "id": "R2", "kind": "standard" }
                        ]
                    },
                    "facts": { "ok": true }
                }
            }),
        ))
        .await
        .expect("SimulateWorkflow fe");
    let sim2_id = sim2_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("workflow-simulation:"))
        .expect("sim2 id")
        .to_owned();

    seq += 1;
    let sim2 = client
        .query(&qry(
            seq,
            Some(pid),
            "GetWorkflowSimulation",
            json!({ "simulation_id": sim2_id }),
        ))
        .await
        .expect("GetWorkflowSimulation fe")
        .result;
    assert_eq!(
        serde_json::from_value::<WorkflowSimulationStatus>(sim2["result_status"].clone())
            .expect("st"),
        WorkflowSimulationStatus::Completed,
        "for_each with per-item fixtures must complete cleanly without guard_unknown: {sim2}"
    );
    let fe_steps: Vec<&str> = sim2["trace"]["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .filter_map(|s| s["node_id"].as_str())
        .collect();
    assert_eq!(
        fe_steps,
        vec!["act_urgent", "act_normal"],
        "simulator must inject item values per iteration and pick act_urgent then act_normal"
    );

    handle.shutdown_graceful("m11-sim").await.expect("stop");
}

#[tokio::test]
async fn t_m11_2_2_qualification_zero_row_csv_and_non_executable_render_rejected() {
    let data = local_test_dir("m11-qual-d").expect("dir");
    let rdv = local_test_dir("m11-qual-r").expect("dir");
    let proj_root = data.path().join("proj-qual");
    let (handle, mut client) = start_daemon(data.path(), rdv.path()).await;
    let auth = client.hello().authority_generation;
    let pid = ProjectId::from_u128(0x2102_0001);
    let mut seq = 200_u128;
    setup_project(&mut client, auth, pid, &proj_root, &mut seq).await;

    // Import an explicit 0-row CSV (header only).
    let dr_id = import_csv_upload(
        &mut client,
        auth,
        pid,
        Uuid::from_u128(0x2102_0003),
        b"invoice_id,amount\n",
        &mut seq,
    )
    .await;

    // 1. Draft with for_each on /input/rows whose completion checks item_count == 0.
    //    If dry-run fabricated `dry-run-0`, item_count would be 1 and qualification would FAIL!
    let zero_draft_uuid = Uuid::from_u128(0x2102_0010);
    let zero_wf = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.m11.qual.zero",
        "version": 1,
        "name": "Zero Row CSV Qualif",
        "description": "Asserts 0-row CSV produces 0 items without synthetic dry-run-0",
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
            "id": "fe_zero",
            "kind": "for_each",
            "items": { "source": "path", "path": "/input/rows" },
            "max_items": 10,
            "batch_size": 2,
            "body": action_node("row_obs", "demo.data.observe", "demo.contract.observe")
        },
        "completion": {
            "success_when": { "op": "eq", "path": "/results/fe_zero/outputs/item_count", "value": 0 }
        }
    });
    seq += 1;
    let d1 = client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            zero_draft_uuid,
            Revision::INITIAL,
            "CreateAutomationDraft",
            json!({
                "entry_id": "auto.m11.zero",
                "origin_kind": "manual",
                "supported_modes": ["replay"],
                "content": serde_json::to_string(&zero_wf).expect("json")
            }),
        ))
        .await
        .expect("CreateAutomationDraft zero");
    let zero_draft_id = d1
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-draft:"))
        .expect("d1_id")
        .to_owned();

    seq += 1;
    let v1 = client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            zero_draft_uuid,
            d1.new_revision,
            "ValidateAutomationDraft",
            json!({ "draft_id": zero_draft_id, "draft_revision": d1.new_revision.as_u64() }),
        ))
        .await
        .expect("ValidateAutomationDraft zero");

    seq += 1;
    let ev1 = client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            zero_draft_uuid,
            v1.new_revision,
            "EvaluateAutomationDraft",
            json!({
                "draft_id": zero_draft_id,
                "draft_revision": v1.new_revision.as_u64(),
                "data_revision_id": dr_id,
                "automation_mode": "replay",
                "model_policy": "forbidden",
                "target": "fixture",
                "target_ref": "fixture://zero-row",
                "dry_run": true,
                "explicit_real_target_confirmed": false,
                "oracles": ["dry_run", "data_revision"],
                "budget_micros": 0,
                "seed": 1
            }),
        ))
        .await
        .expect("EvaluateAutomationDraft zero");
    let ev1_id = ev1
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-evaluation:"))
        .expect("ev1_id")
        .to_owned();
    seq += 1;
    let ev1_proj = client
        .query(&qry(
            seq,
            Some(pid),
            "GetAutomationEvaluation",
            json!({ "evaluation_id": ev1_id }),
        ))
        .await
        .expect("GetAutomationEvaluation zero")
        .result;
    assert_eq!(
        ev1_proj["state"].as_str(),
        Some("passed"),
        "0-row CSV MUST evaluate with item_count==0 (no synthetic dry-run-0): {ev1_proj}"
    );

    // 2. Draft using `demo.data.render` MUST fail qualification (replay_action_executable fail).
    let render_draft_uuid = Uuid::from_u128(0x2102_0020);
    let render_wf = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.m11.qual.render",
        "version": 1,
        "name": "Render Qualif Negative",
        "description": "Must fail qualification because demo.data.render has no local producer",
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
        "body": action_node("render_step", "demo.data.render", "demo.contract.render"),
        "completion": { "success_when": { "op": "eq", "path": "/results/render_step/status", "value": "succeeded" } }
    });
    seq += 1;
    let d2 = client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            render_draft_uuid,
            Revision::INITIAL,
            "CreateAutomationDraft",
            json!({
                "entry_id": "auto.m11.render",
                "origin_kind": "manual",
                "supported_modes": ["replay"],
                "content": serde_json::to_string(&render_wf).expect("json")
            }),
        ))
        .await
        .expect("CreateAutomationDraft render");
    let render_draft_id = d2
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-draft:"))
        .expect("d2_id")
        .to_owned();

    seq += 1;
    let v2 = client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            render_draft_uuid,
            d2.new_revision,
            "ValidateAutomationDraft",
            json!({ "draft_id": render_draft_id, "draft_revision": d2.new_revision.as_u64() }),
        ))
        .await
        .expect("ValidateAutomationDraft render");

    seq += 1;
    let ev2 = client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            render_draft_uuid,
            v2.new_revision,
            "EvaluateAutomationDraft",
            json!({
                "draft_id": render_draft_id,
                "draft_revision": v2.new_revision.as_u64(),
                "automation_mode": "replay",
                "model_policy": "forbidden",
                "target": "fixture",
                "target_ref": "fixture://render",
                "dry_run": true,
                "explicit_real_target_confirmed": false,
                "oracles": ["dry_run"],
                "budget_micros": 0,
                "seed": 2
            }),
        ))
        .await
        .expect("EvaluateAutomationDraft render");
    let ev2_id = ev2
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-evaluation:"))
        .expect("ev2_id")
        .to_owned();
    seq += 1;
    let ev2_proj = client
        .query(&qry(
            seq,
            Some(pid),
            "GetAutomationEvaluation",
            json!({ "evaluation_id": ev2_id }),
        ))
        .await
        .expect("GetAutomationEvaluation render")
        .result;
    assert_eq!(
        ev2_proj["state"].as_str(),
        Some("failed"),
        "demo.data.render without local render producer MUST fail qualification: {ev2_proj}"
    );

    handle.shutdown_graceful("m11-qual").await.expect("stop");
}

#[tokio::test]
async fn t_m11_2_3_csv_row_id_column_preserved_in_mechanical_replay_items() {
    let data = local_test_dir("m11-rowid-d").expect("dir");
    let rdv = local_test_dir("m11-rowid-r").expect("dir");
    let proj_root = data.path().join("proj-rowid");
    let (handle, mut client) = start_daemon(data.path(), rdv.path()).await;
    let auth = client.hello().authority_generation;
    let pid = ProjectId::from_u128(0x2103_0001);
    let mid = MissionId::from_u128(0x2103_0002);
    let mut seq = 400_u128;
    setup_project(&mut client, auth, pid, &proj_root, &mut seq).await;

    seq += 1;
    client
        .send_command(&cmd(
            auth,
            seq,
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

    let dr_id = import_csv_upload(
        &mut client,
        auth,
        pid,
        Uuid::from_u128(0x2103_0004),
        b"invoice_id,amount\nINV-42,1500\n",
        &mut seq,
    )
    .await;

    // F009 discovery receipt required before PublishAutomationVersion.
    seq += 1;
    let intent_id = Uuid::from_u128(0x2103_9000 + seq);
    let intent_rcpt = client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            intent_id,
            Revision::INITIAL,
            "DeclareWorkIntent",
            json!({
                "category": "technical_resource",
                "objective": "auto.m11.rowid",
                "mission_id": null,
                "constraints": [],
                "deadline_at": null
            }),
        ))
        .await
        .expect("DeclareWorkIntent");
    seq += 1;
    let query_agg = Uuid::from_u128(0x2103_9100 + seq);
    let disc_rcpt = client
        .send_command(&cmd(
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
                "query": "auto.m11.rowid",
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
        .expect("DiscoverResources");
    seq += 1;
    let page_resp = client
        .query(&qry(
            seq,
            Some(pid),
            "GetCommandReceipt",
            json!({
                "command_id": disc_rcpt.command_id,
                "result_ref": disc_rcpt.result_ref.as_deref().expect("disc result_ref")
            }),
        ))
        .await
        .expect("GetCommandReceipt");
    let query_id: Uuid =
        serde_json::from_value(page_resp.result["query_id"].clone()).expect("query_id");
    let catalog_revision = page_resp.result["catalog_revision"]
        .as_u64()
        .expect("catalog_revision");
    seq += 1;
    let dec_id = Uuid::from_u128(0x2103_9200 + seq);
    let dec_rcpt = client
        .send_command(&cmd(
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
                "justification": "M11 row_id regression test",
                "target_resource_id": null,
                "target_version_ref": null,
                "supersedes_receipt_id": null,
                "creation_use_id": null,
                "expected_catalog_revision": catalog_revision
            }),
        ))
        .await
        .expect("RecordDiscoveryDecision");
    let disc_receipt_id = dec_rcpt.result_ref.expect("discovery receipt ref");

    // Workflow with choice on /items/fe_inv/value/row_id == "INV-42":
    // if row_id had been overwritten with "row-000000", it would hit the `fail` otherwise branch!
    let auto_draft_uuid = Uuid::from_u128(0x2103_0010);
    let row_id_wf = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.m11.csv.rowid",
        "version": 1,
        "name": "CSV Row ID Preserved",
        "description": "Requires /items/fe_inv/value/row_id == INV-42",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": 30,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "fe_inv",
            "kind": "for_each",
            "items": { "source": "path", "path": "/input/rows" },
            "max_items": 10,
            "batch_size": 2,
            "body": {
                "id": "check_id",
                "kind": "choice",
                "cases": [
                    {
                        "when": { "op": "eq", "path": "/items/fe_inv/value/row_id", "value": "INV-42" },
                        "then": action_node("ok_inv", "demo.data.observe", "demo.contract.observe")
                    },
                    {
                        "when": { "op": "eq", "path": "/items/fe_inv/value/row_id", "value": "dry-run-0" },
                        "then": action_node("ok_dry", "demo.data.observe", "demo.contract.observe")
                    }
                ],
                "otherwise": { "id": "wrong_id", "kind": "fail", "code": "WRONG_ROW_ID", "message": "row_id was overwritten" }
            }
        },
        "completion": { "success_when": { "op": "eq", "path": "/results/fe_inv/status", "value": "succeeded" } }
    });
    seq += 1;
    let d = client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            auto_draft_uuid,
            Revision::INITIAL,
            "CreateAutomationDraft",
            json!({
                "entry_id": "auto.m11.rowid",
                "origin_kind": "manual",
                "discovery_receipt_id": disc_receipt_id,
                "supported_modes": ["replay"],
                "content": serde_json::to_string(&row_id_wf).expect("json")
            }),
        ))
        .await
        .expect("CreateAutomationDraft");
    let draft_id = d
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-draft:"))
        .expect("draft_id")
        .to_owned();

    seq += 1;
    let v = client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            auto_draft_uuid,
            d.new_revision,
            "ValidateAutomationDraft",
            json!({ "draft_id": draft_id, "draft_revision": d.new_revision.as_u64() }),
        ))
        .await
        .expect("ValidateAutomationDraft");
    let vr_id = v
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("evaluation-report:"))
        .expect("vr_id")
        .to_owned();

    seq += 1;
    let ev = client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            auto_draft_uuid,
            v.new_revision,
            "EvaluateAutomationDraft",
            json!({
                "draft_id": draft_id,
                "draft_revision": v.new_revision.as_u64(),
                "automation_mode": "replay",
                "model_policy": "forbidden",
                "target": "fixture",
                "target_ref": "fixture://rowid",
                "dry_run": true,
                "explicit_real_target_confirmed": false,
                "oracles": ["dry_run"],
                "budget_micros": 0,
                "seed": 3
            }),
        ))
        .await
        .expect("EvaluateAutomationDraft rowid");
    let eval_id = ev
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-evaluation:"))
        .expect("eval_id")
        .to_owned();

    seq += 1;
    let pub_rcpt = client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            auto_draft_uuid,
            v.new_revision,
            "PublishAutomationVersion",
            json!({
                "draft_id": draft_id,
                "draft_revision": v.new_revision.as_u64(),
                "validation_report_id": vr_id,
                "evaluation_id": eval_id,
                "expected_previous_version": 0,
                "release_notes": "M11 row_id preservation"
            }),
        ))
        .await
        .expect("PublishAutomationVersion");
    let av_id = pub_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("automation-version:"))
        .expect("av_id")
        .to_owned();

    // ValidateAutomationData declaring row_id_column = "invoice_id"
    let val_data_uuid = Uuid::from_u128(0x2103_0020);
    seq += 1;
    client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            val_data_uuid,
            Revision::INITIAL,
            "ValidateAutomationData",
            json!({
                "data_revision_id": dr_id,
                "automation_version_id": av_id,
                "automation_mode": "replay",
                "parameters": {
                    "row_id_column": "invoice_id",
                    "separator": "comma"
                }
            }),
        ))
        .await
        .expect("ValidateAutomationData");

    // SearchEvents MissionAssigned for scope_ref
    seq += 1;
    let ev_resp = client
        .query(&qry(
            seq,
            Some(pid),
            "SearchEvents",
            json!({
                "aggregate_id": mid,
                "event_type": "MissionAssigned",
                "page_size": 5
            }),
        ))
        .await
        .expect("SearchEvents");
    let scope_ref = ev_resp
        .result
        .get("items")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("payload"))
        .and_then(|p| p.get("scope_ref"))
        .expect("scope_ref")
        .clone();

    // GetAutomationVersion for exact content_hash digest
    seq += 1;
    let av_q = client
        .query(&qry(
            seq,
            Some(pid),
            "GetAutomationVersion",
            json!({ "automation_version_id": av_id }),
        ))
        .await
        .expect("GetAutomationVersion");
    let av_digest = av_q.result["content_hash"]
        .as_str()
        .expect("av content_hash")
        .to_owned();

    // CreateRun + StartRun on the published automation_version + validated data_revision
    let run_id = RunId::from_u128(0x2103_0030);
    seq += 1;
    let cr_run = client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            run_id.as_uuid(),
            Revision::INITIAL,
            "CreateRun",
            json!({
                "mission_id": mid,
                "source": {
                    "kind": "automation_version",
                    "id": "auto.m11.rowid",
                    "version": 1,
                    "digest": av_digest,
                    "automation_mode": "replay",
                    "data_revision_ref": dr_id
                },
                "purpose": "operational",
                "predecessor_run_id": null,
                "selection_reason": "Verify INV-42 row_id preserved",
                "scope_ref": scope_ref
            }),
        ))
        .await
        .expect("CreateRun automation");

    seq += 1;
    let run_q = client
        .query(&qry(seq, Some(pid), "GetRun", json!({ "run_id": run_id })))
        .await
        .expect("GetRun");
    let preview_digest = run_q.result["preview_digest"]
        .as_str()
        .expect("preview_digest")
        .to_owned();

    seq += 1;
    client
        .send_command(&cmd(
            auth,
            seq,
            Some(pid),
            run_id.as_uuid(),
            cr_run.new_revision,
            "StartRun",
            json!({ "expected_preview_digest": preview_digest }),
        ))
        .await
        .expect("StartRun automation");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let final_run = loop {
        seq += 1;
        let q = client
            .query(&qry(seq, Some(pid), "GetRun", json!({ "run_id": run_id })))
            .await
            .expect("GetRun poll")
            .result;
        let st = q["state"].as_str().unwrap_or("");
        if st == "succeeded" || st == "failed" {
            break q;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "run stuck in state={st}: {q}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(
        final_run["state"].as_str(),
        Some("succeeded"),
        "row_id_column=invoice_id must preserve row_id=INV-42 so choice selects ok_inv: {final_run}"
    );

    // Silence unused import warning cleanly while keeping WorkflowValidationProjection sanity.
    let _ = std::any::type_name::<WorkflowValidationProjection>();
    handle.shutdown_graceful("m11-rowid").await.expect("stop");
}
