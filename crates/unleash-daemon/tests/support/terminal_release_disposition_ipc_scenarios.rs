// SPDX-License-Identifier: Apache-2.0
//! End-to-end IPC witness for post-attestation `dispose_terminal_release` (`REQ-TERM-010`).
use super::*;
use unleash_protocol::TERMINAL_RELEASE_DISPOSITION_EVENT;

fn attest_envelope(lost: &LostRelease, id: u128) -> CommandEnvelope {
    let (_, target, _) = history_target(lost);
    command(
        lost.harness.fixture.authority,
        id,
        target.project_id,
        target.terminal_id.as_uuid(),
        lost.acquired.control_revision.as_u64(),
        "ReconcileProcess",
        json!({
            "kind": "attest_terminal_release",
            "terminal_id": target.terminal_id,
            "process_run_uuid": target.process_run_uuid,
            "source_action_id": target.action_id,
            "source_dispatch_id": target.dispatch_id,
        }),
    )
}

fn dispose_envelope(
    lost: &LostRelease,
    id: u128,
    history_receipt: &CommandReceipt,
    history_ref: &str,
    observation_hash: &str,
) -> CommandEnvelope {
    let (_, target, _) = history_target(lost);
    command(
        lost.harness.fixture.authority,
        id,
        target.project_id,
        target.terminal_id.as_uuid(),
        lost.acquired.control_revision.as_u64(),
        "ReconcileProcess",
        json!({
            "kind": "dispose_terminal_release",
            "terminal_id": target.terminal_id,
            "process_run_uuid": target.process_run_uuid,
            "source_action_id": target.action_id,
            "source_dispatch_id": target.dispatch_id,
            "source_receipt_id": lost.receipt.receipt_id,
            "history_command_id": history_receipt.command_id,
            "history_receipt_id": history_receipt.receipt_id,
            "history_result_ref": history_ref,
            "observation_object_hash": observation_hash,
        }),
    )
}

fn snapshot_terminal(snapshot: &Value, terminal_id: &str) -> Value {
    snapshot
        .get("terminals")
        .and_then(|page| page.get("items"))
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .find(|item| item.get("terminal_id").and_then(Value::as_str) == Some(terminal_id))
        })
        .cloned()
        .expect("target terminal must appear in GetStateSnapshot")
}

async fn query_snapshot_terminal(
    client: &mut UnleashClient,
    project: ProjectId,
    terminal_id: &str,
    request_id: u128,
) -> Value {
    let query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(request_id),
        query_type: "GetStateSnapshot".into(),
        project_id: Some(project),
        payload: object(json!({})),
    };
    let response = client.query(&query).await.unwrap();
    snapshot_terminal(&response.result, terminal_id)
}

async fn assert_pre_attestation_refused(lost: &mut LostRelease) {
    let (_, target, _) = history_target(lost);
    let missing_ref = format!(
        "terminal-release-history:{}:{}",
        target.action_id, target.dispatch_id
    );
    let unattested = command(
        lost.harness.fixture.authority,
        0xf011_8301,
        target.project_id,
        target.terminal_id.as_uuid(),
        lost.acquired.control_revision.as_u64(),
        "ReconcileProcess",
        json!({
            "kind": "dispose_terminal_release",
            "terminal_id": target.terminal_id,
            "process_run_uuid": target.process_run_uuid,
            "source_action_id": target.action_id,
            "source_dispatch_id": target.dispatch_id,
            "source_receipt_id": lost.receipt.receipt_id,
            "history_command_id": CommandId::from_u128(0xf011_8302),
            "history_receipt_id": unleash_domain::ReceiptId::from_u128(0xf011_8303),
            "history_result_ref": missing_ref,
            "observation_object_hash": unleash_domain::Sha256Digest::from_bytes(b"unattested"),
        }),
    );
    let client = &mut lost.harness.fixture.client;
    assert!(matches!(
        client.send_command(&unattested).await,
        Err(ClientError::Remote(error)) if error.code == ErrorCode::NotFoundOrHidden
    ));
    no_receipt(&lost.harness.fixture, &unattested);
    assert_quarantined(lost);
}

async fn assert_post_attestation_refusals(lost: &mut LostRelease, base: &CommandEnvelope) {
    let mut foreign = base.clone();
    foreign.command_id = CommandId::from_u128(0xf011_8311);
    foreign.project_id = Some(ProjectId::from_u128(0xf011_8399));
    let mut wrong_rev = base.clone();
    wrong_rev.command_id = CommandId::from_u128(0xf011_8312);
    wrong_rev.expected_revision = base.expected_revision.next();
    let mut wrong_hash = base.clone();
    wrong_hash.command_id = CommandId::from_u128(0xf011_8313);
    wrong_hash.payload.insert(
        "observation_object_hash".into(),
        json!(unleash_domain::Sha256Digest::from_bytes(b"wrong-proof")),
    );
    let mut extra = base.clone();
    extra.command_id = CommandId::from_u128(0xf011_8314);
    extra.payload.insert("principal_id".into(), json!("forged"));

    let fixture = &mut lost.harness.fixture;
    assert!(matches!(
        fixture.client.send_command(&foreign).await,
        Err(ClientError::Remote(error))
            if matches!(error.code, ErrorCode::NotFoundOrHidden | ErrorCode::ScopeDenied)
    ));
    assert!(matches!(
        fixture.client.send_command(&wrong_rev).await,
        Err(ClientError::Remote(error)) if error.code == ErrorCode::RevisionConflict
    ));
    assert!(matches!(
        fixture.client.send_command(&wrong_hash).await,
        Err(ClientError::Remote(error)) if error.code == ErrorCode::ContractViolation
    ));
    assert!(matches!(
        fixture.client.send_command(&extra).await,
        Err(ClientError::Remote(error)) if error.code == ErrorCode::InvalidArgument
    ));
    for rejected in [&foreign, &wrong_rev, &wrong_hash, &extra] {
        no_receipt(fixture, rejected);
    }
    assert_quarantined(lost);
}

fn event_count(fixture: &LiveFixture) -> i64 {
    rusqlite::Connection::open_with_flags(
        fixture.data.path().join("unleash-authority.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
    .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
    .unwrap()
}

fn assert_disposed_ledger_and_events(
    lost: &LostRelease,
    history_receipt: &CommandReceipt,
    dispose_receipt: &CommandReceipt,
    observation_hash: &str,
) {
    let fixture = &lost.harness.fixture;
    let (_, target, _) = history_target(lost);
    let snap = release_state(fixture, &lost.receipt);
    assert_eq!(snap.action, "observed_success");
    assert_eq!(snap.intent, "disposed");
    assert_eq!((snap.dispatches, snap.proof_references), (1, 0));
    assert_eq!(snap.proof.as_deref(), Some(observation_hash));
    assert!(snap.refusal.is_none());
    let disp_event_id = snap.disposition.as_deref().unwrap();

    let after = facts(fixture, &lost.acquired);
    assert_eq!(after.lease_state, "released");
    assert_eq!(after.revision, lost.before.revision + 1);
    assert_eq!(
        (
            &after.lease,
            after.expiry,
            after.fence,
            after.processes,
            after.active_holds,
            after.leases,
            after.dispatches
        ),
        (
            &lost.before.lease,
            lost.before.expiry,
            lost.before.fence,
            lost.before.processes,
            3,
            lost.before.leases,
            lost.before.dispatches + 1
        )
    );

    let conn = rusqlite::Connection::open_with_flags(
        fixture.data.path().join("unleash-authority.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let reconciled_id: String = conn
        .query_row(
            "SELECT event_id FROM events
             WHERE event_type = 'ActionReconciled' AND aggregate_type = 'action'
               AND aggregate_id = ?1 AND command_id = ?2
               AND causation_kind = 'command' AND causation_receipt_id = ?3",
            rusqlite::params![
                target.action_id.to_string(),
                dispose_receipt.command_id.to_string(),
                dispose_receipt.receipt_id.to_string(),
            ],
            |row| row.get(0),
        )
        .unwrap();
    let (ev_id, causation_kind, causation_id, payload_json): (String, String, String, String) =
        conn.query_row(
            "SELECT event_id, causation_kind, causation_id, payload_json FROM events
             WHERE stream_id = ?1 AND sequence = ?2 AND event_type = ?3
               AND aggregate_type = 'terminal_control' AND aggregate_id = ?4
               AND aggregate_revision = ?5 AND command_id = ?6",
            rusqlite::params![
                dispose_receipt.event_cursor.stream_id.to_string(),
                i64::try_from(dispose_receipt.event_cursor.sequence.as_u64()).unwrap(),
                TERMINAL_RELEASE_DISPOSITION_EVENT,
                target.terminal_id.to_string(),
                i64::try_from(dispose_receipt.new_revision.as_u64()).unwrap(),
                dispose_receipt.command_id.to_string(),
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(ev_id, disp_event_id);
    assert_eq!(causation_kind, "event");
    assert_eq!(causation_id, reconciled_id);
    assert_eq!(
        serde_json::from_str::<Value>(&payload_json).unwrap(),
        json!({
            "source_action_id": target.action_id,
            "source_dispatch_id": target.dispatch_id,
            "source_receipt_id": lost.receipt.receipt_id,
            "history_receipt_id": history_receipt.receipt_id,
            "observation_object_hash": observation_hash,
        })
    );
}

async fn assert_post_disposition_queries_and_replay(
    lost: &mut LostRelease,
    before_snap: &Value,
    dispose: &CommandEnvelope,
    disp_receipt: &CommandReceipt,
    history_query: &QueryEnvelope,
    history_result: &Value,
) {
    let (_, target, _) = history_target(lost);
    let terminal_str = target.terminal_id.to_string();
    let client = &mut lost.harness.fixture.client;
    let after_snap =
        query_snapshot_terminal(client, target.project_id, &terminal_str, 0xf011_8320).await;
    assert_eq!(after_snap.get("lease_state"), Some(&json!("released")));
    assert_eq!(
        after_snap.get("control_revision"),
        Some(&json!(disp_receipt.new_revision.as_u64()))
    );
    assert_eq!(
        after_snap.get("terminal_state"),
        before_snap.get("terminal_state")
    );
    assert_eq!(
        after_snap.get("process_state"),
        before_snap.get("process_state")
    );
    let stored = client
        .get_command_receipt(RequestId::from_u128(0xf011_8321), dispose.command_id)
        .await
        .unwrap()
        .receipt;
    assert_eq!(stored, *disp_receipt);
    let history_after = client.query(history_query).await.unwrap().result;
    assert_eq!(&history_after, history_result);

    let events_before_replay = event_count(&lost.harness.fixture);
    let client = &mut lost.harness.fixture.client;
    assert_eq!(client.send_command(dispose).await.unwrap(), *disp_receipt);
    assert_eq!(event_count(&lost.harness.fixture), events_before_replay);
    let mut second_key = dispose.clone();
    second_key.command_id = CommandId::from_u128(0xf011_8322);
    let client = &mut lost.harness.fixture.client;
    assert!(matches!(
        client.send_command(&second_key).await,
        Err(ClientError::Remote(error)) if error.code == ErrorCode::RevisionConflict
    ));
    let mut divergent = dispose.clone();
    divergent.payload.insert(
        "observation_object_hash".into(),
        json!(unleash_domain::Sha256Digest::from_bytes(b"divergent")),
    );
    assert!(matches!(
        client.send_command(&divergent).await,
        Err(ClientError::Remote(error)) if error.code == ErrorCode::IdempotencyConflict
    ));

    lost.harness.fixture.daemon.kill_for_restart();
    lost.harness.fixture.start_successor().await;
    let client = &mut lost.harness.fixture.client;
    assert_eq!(client.send_command(dispose).await.unwrap(), *disp_receipt);
    let history_restarted = client.query(history_query).await.unwrap().result;
    assert_eq!(&history_restarted, history_result);
    assert_eq!(release_count(&lost.harness.paths), 1);
}

async fn assert_reacquisition_after_disposition(lost: &mut LostRelease, new_revision: Revision) {
    let fixture = &mut lost.harness.fixture;
    let reacquire = command(
        fixture.authority,
        0xf011_8340,
        fixture.project,
        lost.acquired.terminal_id.as_uuid(),
        new_revision.as_u64(),
        "AcquireTerminal",
        json!({
            "terminal_id": lost.acquired.terminal_id,
            "process_run_uuid": lost.acquired.process_run_uuid,
            "scope_revision": 2,
            "control_mode": "exclusive",
        }),
    );
    let receipt = fixture
        .client
        .send_command(&reacquire)
        .await
        .expect("lifted barrier must allow explicit registered reacquisition");
    let current = observed_acquisition(fixture, &receipt).await;
    assert_eq!(current.process_run_uuid, lost.acquired.process_run_uuid);
    assert_ne!(current.lease_id, lost.acquired.lease_id);
    assert!(current.fence > lost.acquired.fence);
    assert_eq!(facts(fixture, &lost.acquired).lease_state, "released");
    assert_eq!(release_count(&lost.harness.paths), 1);
    same_child(fixture, &lost.native);
}

#[tokio::test]
async fn t_f011_010_reconcile_dispose_terminal_release_ipc() {
    let mut lost = lose_native_ack().await;
    assert_quarantined(&lost);
    assert_pre_attestation_refused(&mut lost).await;

    let (_, target, _) = history_target(&lost);
    let terminal_str = target.terminal_id.to_string();
    let before_snap = query_snapshot_terminal(
        &mut lost.harness.fixture.client,
        target.project_id,
        &terminal_str,
        0xf011_8304,
    )
    .await;

    let attest = attest_envelope(&lost, 0xf011_8305);
    let client = &mut lost.harness.fixture.client;
    let history_receipt = client.send_command(&attest).await.unwrap();
    let history_ref = history_receipt.result_ref.clone().unwrap();
    let history_query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xf011_8306),
        query_type: "GetCommandReceipt".into(),
        project_id: Some(target.project_id),
        payload: object(json!({
            "command_id": history_receipt.command_id,
            "result_ref": history_ref,
        })),
    };
    let history_resp = client.query(&history_query).await.unwrap();
    assert_release_history_projection(&lost, &history_receipt, &history_resp);
    let obs_hash = history_resp
        .result
        .get("observation_object_hash")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();

    let dispose = dispose_envelope(
        &lost,
        0xf011_8310,
        &history_receipt,
        &history_ref,
        &obs_hash,
    );
    assert_post_attestation_refusals(&mut lost, &dispose).await;

    let handshakes_before = count(&lost.harness.paths);
    assert_eq!(release_count(&lost.harness.paths), 1);

    let client = &mut lost.harness.fixture.client;
    let disp_receipt = client
        .send_command(&dispose)
        .await
        .expect("sealed release attestation must dispose cleanly over IPC");
    let next_revision = Revision::new(lost.acquired.control_revision.as_u64() + 1);
    let disposition_ref = format!(
        "terminal-release-disposition:{}:{}",
        target.action_id, target.dispatch_id
    );
    assert_eq!(disp_receipt.state, ReceiptState::Completed);
    assert_eq!(disp_receipt.new_revision, next_revision);
    assert_eq!(
        disp_receipt.result_ref.as_deref(),
        Some(disposition_ref.as_str())
    );

    assert_eq!(
        (
            count(&lost.harness.paths),
            release_count(&lost.harness.paths)
        ),
        (handshakes_before, 1)
    );
    let fixture = &lost.harness.fixture;
    same_live_host(fixture, &lost.harness.paths, &lost.host, &lost.native);
    assert_eq!(native_retirement(fixture), lost.ack);
    assert_disposed_ledger_and_events(&lost, &history_receipt, &disp_receipt, &obs_hash);
    assert!(fresh_pty_output(&lost.native, lost.output).await > lost.output);
    lost.old.assert_revoked();
    old_commands_refused(&mut lost.harness.fixture, &lost.acquired, next_revision).await;

    assert_post_disposition_queries_and_replay(
        &mut lost,
        &before_snap,
        &dispose,
        &disp_receipt,
        &history_query,
        &history_resp.result,
    )
    .await;
    assert_reacquisition_after_disposition(&mut lost, next_revision).await;
    drain(&mut lost.harness.fixture).await;
}
