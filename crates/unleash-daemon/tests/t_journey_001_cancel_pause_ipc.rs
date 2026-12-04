// SPDX-License-Identifier: Apache-2.0
//! Témoins IPC E2E sur démon réel (`REQ-WF-001`, `REQ-CORE-006`) pour `JOURNEY-001` :
//! boucle `StartRun -> PauseRun -> paused -> ResumeRun -> CancelRun -> cancelled` et
//! restitution effective de la place du pool global (taille 1) au run suivant.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing,
    reason = "Tests IPC E2E JOURNEY-001 sur démon Unleash réel"
)]

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use serde_json::{Map, Value, json};
use unleash_client::{ClientConfig, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{CommandId, MissionId, ProjectId, RequestId, Revision, RunId};
use unleash_protocol::dto::GetOverviewResponse;
use unleash_protocol::{
    ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope, ReceiptState, canonical_sha256,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

fn cmd_env(
    client: &UnleashClient,
    seq: &mut u128,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    expected_revision: Revision,
    command_type: &str,
    payload: Value,
) -> CommandEnvelope {
    *seq += 1;
    let id = *seq;
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id,
        aggregate_id,
        expected_revision,
        command_type: command_type.to_owned(),
        payload: match payload {
            Value::Object(m) => m,
            _ => Map::new(),
        },
    }
}

fn query_env(
    seq: &mut u128,
    project_id: Option<ProjectId>,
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

async fn publish_sequence_workflow(
    cli: &mut UnleashClient,
    seq: &mut u128,
    proj: ProjectId,
    workflow_id: &str,
    action_count: usize,
    tag: u128,
) -> (String, String) {
    let steps: Vec<Value> = (0..action_count)
        .map(|i| {
            json!({
                "id": format!("observe_{i}"),
                "kind": "action",
                "operation": { "id": "demo.data.observe", "version": 1 },
                "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                "scope_key": "implementation",
                "inputs": {},
                "timeout_seconds": 5,
                "max_attempts": 1,
                "retry_policy": "never"
            })
        })
        .collect();
    let doc = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": workflow_id,
        "version": 1,
        "name": format!("JOURNEY-001 IPC fixture {workflow_id}"),
        "description": "Synthetic local observation workflow; forbidden model policy.",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": action_count + 1,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "journey",
            "kind": "sequence",
            "steps": steps
        },
        "completion": {
            "success_when": {
                "op": "eq",
                "path": "/results/journey/status",
                "value": "succeeded"
            }
        }
    });
    let digest = canonical_sha256(&doc).unwrap().to_string();
    let draft_id = Uuid::from_u128(tag);
    let report_id = Uuid::from_u128(tag + 1);
    let doc_text = serde_json::to_string(&doc).unwrap();

    cli.send_command(&cmd_env(
        cli,
        seq,
        Some(proj),
        draft_id,
        Revision::INITIAL,
        "CreateWorkflowDraft",
        json!({ "source": { "kind": "text", "text": doc_text } }),
    ))
    .await
    .unwrap();
    cli.send_command(&cmd_env(
        cli,
        seq,
        Some(proj),
        report_id,
        Revision::INITIAL,
        "ValidateWorkflowDraft",
        json!({
            "draft_id": draft_id,
            "draft_revision": 1,
            "catalogue_snapshot_ref": null
        }),
    ))
    .await
    .unwrap();
    cli.send_command(&cmd_env(
        cli,
        seq,
        Some(proj),
        draft_id,
        Revision::new(1),
        "PublishWorkflowVersion",
        json!({
            "draft_id": draft_id,
            "draft_revision": 1,
            "validation_report_id": report_id,
            "normalized_digest": digest,
            "workflow_id": workflow_id,
            "expected_previous_version": 0
        }),
    ))
    .await
    .unwrap();
    (workflow_id.to_owned(), digest)
}

async fn poll_run_in(
    cli: &mut UnleashClient,
    seq: &mut u128,
    proj: ProjectId,
    run_id: RunId,
    targets: &[&str],
) -> Value {
    let mut last = Value::Null;
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let resp = cli
                .query(&query_env(
                    seq,
                    Some(proj),
                    "GetRun",
                    json!({ "run_id": run_id }),
                ))
                .await
                .unwrap()
                .result;
            let st = resp.get("state").and_then(Value::as_str).unwrap_or("");
            last = resp.clone();
            if targets.contains(&st) {
                return resp;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timeout waiting for run {run_id} in {targets:?}; last={last}"))
}

#[tokio::test]
async fn t_journey_001_ipc_cancel_and_pause_after_start_and_resume_free_single_slot() {
    let data = local_test_dir("j001-ipc-dat").unwrap();
    let rdv = local_test_dir("j001-ipc-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();

    let cfg = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg).await.unwrap() else {
        panic!("expected daemon started");
    };
    let mut cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "t_journey_001_ipc",
    ))
    .await
    .unwrap();

    let mut seq = 1u128;
    let proj = ProjectId::from_u128(0x7001_A001);
    let auth_gen = cli.hello().authority_generation;

    cli.send_command(&cmd_env(
        &cli,
        &mut seq,
        Some(proj),
        proj.as_uuid(),
        Revision::INITIAL,
        "CreateProject",
        json!({ "name": "JOURNEY-001 IPC", "weight": 1 }),
    ))
    .await
    .unwrap();

    // Limiter le pool global à 1 place afin de vérifier toute fuite de capacité.
    let pool_1 = unleash_store::ExecutionPoolSettings {
        max_active_executions: 1,
        ..unleash_store::ExecutionPoolSettings::default()
    };
    cli.send_command(&cmd_env(
        &cli,
        &mut seq,
        None,
        auth_gen.as_uuid(),
        Revision::INITIAL,
        "SetSettings",
        json!({
            "scope_kind": "user",
            "scope_id": "default",
            "patch": {
                "confirm_retention_shortening": false,
                "execution_pool": pool_1
            }
        }),
    ))
    .await
    .unwrap();

    let mission_id = MissionId::from_u128(0x7001_A002);
    let mandate = cli
        .send_command(&cmd_env(
            &cli,
            &mut seq,
            Some(proj),
            mission_id.as_uuid(),
            Revision::INITIAL,
            "AssignMission",
            json!({
                "completion_policy": "mechanical",
                "scopes": { "implementation": { "kind": "project", "revision": 1 } }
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

    let (wf_long, wf_long_digest) =
        publish_sequence_workflow(&mut cli, &mut seq, proj, "wf.j001.long", 120, 0x7001_B000).await;
    let (wf_short, wf_short_digest) =
        publish_sequence_workflow(&mut cli, &mut seq, proj, "wf.j001.short", 2, 0x7001_C000).await;

    // Exercer 5 cycles StartRun -> PauseRun -> paused -> ResumeRun -> CancelRun -> cancelled.
    for attempt in 0..5u128 {
        let run_id = RunId::from_u128(0x7001_D000 + attempt);
        let create_rcpt = cli
            .send_command(&cmd_env(
                &cli,
                &mut seq,
                Some(proj),
                run_id.as_uuid(),
                Revision::INITIAL,
                "CreateRun",
                json!({
                    "mission_id": mission_id,
                    "source": {
                        "kind": "workflow_version",
                        "id": wf_long,
                        "version": 1,
                        "digest": wf_long_digest
                    },
                    "purpose": "operational",
                    "predecessor_run_id": null,
                    "selection_reason": "journey-001 pause-resume-cancel race",
                    "scope_ref": scope_ref
                }),
            ))
            .await
            .unwrap();
        assert_eq!(create_rcpt.state, ReceiptState::Completed);

        cli.send_command(&cmd_env(
            &cli,
            &mut seq,
            Some(proj),
            run_id.as_uuid(),
            Revision::new(1),
            "StartRun",
            json!({}),
        ))
        .await
        .unwrap();
        cli.send_command(&cmd_env(
            &cli,
            &mut seq,
            Some(proj),
            run_id.as_uuid(),
            Revision::new(2),
            "PauseRun",
            json!({ "reason": "pause near admission" }),
        ))
        .await
        .unwrap();
        let paused = poll_run_in(&mut cli, &mut seq, proj, run_id, &["paused"]).await;
        let paused_rev = Revision::new(paused["revision"].as_u64().unwrap());

        cli.send_command(&cmd_env(
            &cli,
            &mut seq,
            Some(proj),
            run_id.as_uuid(),
            paused_rev,
            "ResumeRun",
            json!({ "reason": "resume then immediate cancel" }),
        ))
        .await
        .unwrap();
        let resumed = cli
            .query(&query_env(
                &mut seq,
                Some(proj),
                "GetRun",
                json!({ "run_id": run_id }),
            ))
            .await
            .unwrap()
            .result;
        let cancel_rev = Revision::new(resumed["revision"].as_u64().unwrap());
        cli.send_command(&cmd_env(
            &cli,
            &mut seq,
            Some(proj),
            run_id.as_uuid(),
            cancel_rev,
            "CancelRun",
            json!({ "reason": "cancel near replay admission" }),
        ))
        .await
        .unwrap();

        let final_run = poll_run_in(
            &mut cli,
            &mut seq,
            proj,
            run_id,
            &["cancelled", "succeeded", "failed"],
        )
        .await;
        assert_eq!(
            final_run["state"], "cancelled",
            "attempt {attempt} must finish cancelled: {final_run}"
        );
    }

    // La place unique du pool est libre et un nouveau run succède sans attente.
    let ov: GetOverviewResponse = serde_json::from_value(
        cli.query(&query_env(&mut seq, None, "GetOverview", json!({})))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(
        ov.active_slots, 0,
        "pool slot must be 0 after cancellations"
    );

    let run_follow = RunId::from_u128(0x7001_E001);
    cli.send_command(&cmd_env(
        &cli,
        &mut seq,
        Some(proj),
        run_follow.as_uuid(),
        Revision::INITIAL,
        "CreateRun",
        json!({
            "mission_id": mission_id,
            "source": {
                "kind": "workflow_version",
                "id": wf_short,
                "version": 1,
                "digest": wf_short_digest
            },
            "purpose": "operational",
            "predecessor_run_id": null,
            "selection_reason": "successor after slot freed",
            "scope_ref": scope_ref
        }),
    ))
    .await
    .unwrap();
    cli.send_command(&cmd_env(
        &cli,
        &mut seq,
        Some(proj),
        run_follow.as_uuid(),
        Revision::new(1),
        "StartRun",
        json!({}),
    ))
    .await
    .unwrap();
    let done = poll_run_in(
        &mut cli,
        &mut seq,
        proj,
        run_follow,
        &["succeeded", "failed"],
    )
    .await;
    assert_eq!(done["state"], "succeeded");

    drop(cli);
    handle
        .shutdown_graceful("journey-001 ipc done")
        .await
        .unwrap();
}
