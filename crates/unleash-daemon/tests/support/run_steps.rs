// SPDX-License-Identifier: Apache-2.0
//! T-F005-008 / REQ-WF-008 — exact activations through the authenticated socket.

use serde_json::{Value, json};
use unleash_client::ClientError;
use unleash_domain::{AgentLevel, CommandId, ProjectId, RequestId, Revision};
use unleash_protocol::{CommandEnvelope, ErrorCode};

use super::{RUN, publish_mandate, scoped_run_query, start, start_run};

#[tokio::test]
async fn t_f005_008_socket_step_projection_tracks_control_and_project_scope() {
    let data = unleash_testkit::local_test_dir("f005-steps-wire-data").unwrap();
    let rendezvous = unleash_testkit::local_test_dir("f005-steps-wire-rdv").unwrap();
    let (_, config, mut create) =
        start_run::fixture(data.path(), rendezvous.path(), AgentLevel::N, |_| {}).await;
    let (daemon, mut client) = start(config.clone()).await;
    publish_mandate(&mut client, &mut create).await;
    client.send_command(&create).await.unwrap();
    let query = scoped_run_query(&create);
    let prepared = client.query(&query).await.unwrap();
    assert_eq!(prepared.result.get("steps"), Some(&json!([])));
    assert_eq!(
        prepared.result.get("steps_coverage"),
        Some(&json!({"status":"complete","limit":1000}))
    );
    client
        .send_command(&start_run::start_command(&create))
        .await
        .unwrap();
    let running = client.query(&query).await.unwrap();
    let steps = running
        .result
        .get("steps")
        .and_then(Value::as_array)
        .unwrap();
    let [step] = steps.as_slice() else {
        panic!("expected exactly one activated step, got {steps:?}");
    };
    assert_eq!(step.get("state"), Some(&json!("ready")));
    assert_eq!(step.get("step_attempt"), Some(&json!(1)));
    assert!(
        step.get("definition_node_id")
            .and_then(Value::as_str)
            .is_some()
    );
    assert_eq!(step.get("iteration_vector"), Some(&json!([])));
    let mut revision = 2;
    for (serial, operation, run_state, step_state) in [
        (0x5ca2, "PauseRun", "paused", "ready"),
        (0x5ca3, "ResumeRun", "running", "ready"),
        (0x5ca4, "CancelRun", "cancelled", "cancelled"),
    ] {
        let control = CommandEnvelope {
            request_id: RequestId::from_u128(serial),
            command_id: CommandId::from_u128(serial),
            command_type: operation.to_owned(),
            expected_revision: Revision::new(revision),
            payload: serde_json::from_value(json!({"reason":"Contrôle de projection du graphe"}))
                .unwrap(),
            ..create.clone()
        };
        let receipt = client.send_command(&control).await.unwrap();
        revision = receipt.new_revision.as_u64();
        let read = client.query(&query).await.unwrap();
        assert_eq!(
            read.result.get("state"),
            Some(&json!(run_state)),
            "{operation}"
        );
        assert_eq!(
            read.result.pointer("/steps/0/state"),
            Some(&json!(step_state)),
            "{operation}"
        );
        for key in [
            "step_id",
            "definition_node_id",
            "iteration_vector",
            "step_attempt",
        ] {
            assert_eq!(
                read.result.pointer(&format!("/steps/0/{key}")),
                step.get(key),
                "{operation} {key}"
            );
        }
        let watermark = read.watermark.unwrap();
        assert!(watermark.sequence >= receipt.event_cursor.sequence);
    }
    let final_read = client.query(&query).await.unwrap();
    let mut foreign_query = query.clone();
    foreign_query.project_id = Some(ProjectId::from_u128(0x5ca5));
    assert!(matches!(client.query(&foreign_query).await,
        Err(ClientError::Remote(error)) if matches!(error.code, ErrorCode::NotFoundOrHidden | ErrorCode::ScopeDenied)
    ));
    drop(client);
    daemon
        .shutdown_graceful("step projection verified")
        .await
        .unwrap();
    drop(daemon);
    let (daemon, mut client) = start(config).await;
    let reopened = client.query(&query).await.unwrap();
    assert_eq!(reopened.result.get("steps"), final_read.result.get("steps"));
    assert_eq!(reopened.result.get("run_id"), Some(&json!(RUN)));
    drop(client);
    daemon
        .shutdown_graceful("step projection reopening verified")
        .await
        .unwrap();
}
