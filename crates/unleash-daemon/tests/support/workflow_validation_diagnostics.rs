// SPDX-License-Identifier: Apache-2.0
//! T-F006-002 / REQ-COMP-002 — structural failures retain a localized diagnostic.
//! T-F006-007 / REQ-COMP-007 — an invalid draft remains readable and replayable.

#![expect(
    clippy::unwrap_used,
    reason = "Assertions on an isolated IPC validation fixture"
)]

use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use unleash_daemon::DaemonConfig;
use unleash_domain::{DraftId, ProjectId, RequestId};
use unleash_protocol::workflow_validation::WorkflowValidationStatus;
use unleash_protocol::{CommandEnvelope, WorkflowValidationProjection};
use unleash_testkit::local_test_dir;

use super::{
    create_project, create_validation_text_draft, start, validate_and_read_report,
    validation_report_query,
};

fn oversized_sequence() -> String {
    let steps: Vec<Value> = (0..257)
        .map(|i| {
            json!({
                "id":format!("stop_{i}"),"kind":"fail","code":"STOP","message":"Arrêt local de test"
            })
        })
        .collect();
    json!({
        "schema_version":"unleash.workflow.v1.1",
        "workflow_id":"workflow.structural-diagnostic","version":1,
        "name":"Borne des étapes","description":"Le diagnostic doit nommer la liste en défaut",
        "model_policy":"forbidden","bindings":{},
        "budget":{"max_duration_seconds":60,"max_step_activations":1000,
            "max_llm_calls":0,"max_output_tokens":0,"max_cost_microusd":0,
            "max_agent_executions":0,"max_concurrent_action_executions":1},
        "body":{"id":"root","kind":"sequence","steps":steps},
        "completion":{"success_when":{"op":"exists","path":"/facts/done"}}
    })
    .to_string()
}

async fn assert_diagnostic(text: String, code: &str, pointer: &str) {
    let rdv = local_test_dir("f006-structural-rdv").unwrap();
    let data = local_test_dir("f006-structural-data").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let (daemon, mut client) = start(config.clone()).await;
    let project = ProjectId::from_u128(0x6da0);
    create_project(&mut client, project, 0x6da1).await;
    let created = create_validation_text_draft(&mut client, project, &text).await;
    let mut validate: CommandEnvelope = serde_json::from_str(include_str!(
        "../../../../.claude/examples/ipc-validate-workflow-draft.json"
    ))
    .unwrap();
    validate.authority_generation = client.hello().authority_generation;
    validate.project_id = Some(project);
    validate.payload = serde_json::from_value(json!({
        "draft_id":DraftId::from_uuid(created.aggregate_id),"draft_revision":created.new_revision,
        "catalogue_snapshot_ref":null
    }))
    .unwrap();
    let query = validation_report_query(project, validate.aggregate_id, 0x6da2);
    let response = validate_and_read_report(&mut client, &validate, &query).await;
    let report: WorkflowValidationProjection =
        serde_json::from_value(response.result.clone()).unwrap();
    assert_eq!(report.status, WorkflowValidationStatus::Invalid);
    assert_eq!(report.draft_revision, created.new_revision);
    assert!(report.normalized_digest.is_none());
    assert_eq!(report.diagnostics.len(), 1);
    let diagnostic = report.diagnostics.first().unwrap();
    assert_eq!(diagnostic.code, code);
    assert_eq!(diagnostic.pointer, pointer);
    assert!(!diagnostic.message.is_empty());
    let receipt = client.send_command(&validate).await.unwrap();
    drop(client);
    daemon
        .shutdown_graceful("localized structural report retained")
        .await
        .unwrap();
    drop(daemon);
    let (daemon, mut client) = start(config).await;
    let restored = client.query(&query).await.unwrap();
    assert_eq!(restored.result, response.result);
    validate.request_id = RequestId::from_u128(0x6da3);
    assert_eq!(client.send_command(&validate).await.unwrap(), receipt);
    drop(client);
    daemon
        .shutdown_graceful("structural report replay verified")
        .await
        .unwrap();
}

#[tokio::test]
async fn t_f006_002_oversized_sequence_returns_durable_localized_report() {
    assert_diagnostic(oversized_sequence(), "InvalidStructure", "/body/steps").await;
}

#[tokio::test]
async fn t_f006_002_duplicate_key_returns_durable_localized_report() {
    assert_diagnostic(
        r#"{"schema_version":"unleash.workflow.v1.1","schema_version":"unleash.workflow.v1.1"}"#
            .to_owned(),
        "DuplicateKey",
        "/schema_version",
    )
    .await;
}
