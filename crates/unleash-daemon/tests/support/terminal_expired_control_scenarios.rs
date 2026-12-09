// SPDX-License-Identifier: Apache-2.0
//! T-F011-001 / REQ-TERM-001, REQ-TERM-003: an expired owner's control can be
//! explicitly reacquired in the same daemon incarnation, without another PTY.
//! Only the product writes the ledger, publishes proofs, or rotates native control.
#![allow(clippy::indexing_slicing, clippy::too_many_lines)]

use super::resize_scenarios::{observed_acquisition, terminal_event};
use super::*;
use unleash_process_host::{
    HostClient, HostControlSecret, HostManifest, HostRequest, HostResponse,
};
use unleash_protocol::{CommandReceipt, ErrorCode};
use unleash_store::terminal_allocations::terminal_acquisition_query::TerminalAcquisitionResult;

fn connection(fixture: &LiveFixture) -> rusqlite::Connection {
    rusqlite::Connection::open_with_flags(
        fixture.data.path().join("unleash-authority.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
}

fn facts(fixture: &LiveFixture, original: &TerminalAcquisitionResult) -> Value {
    let encoded: String = connection(fixture)
        .query_row(
            "SELECT json_object('lease_id',s.lease_id,'revision',s.control_revision,
             'fence',l.fence,'epoch',l.daemon_epoch,'expiry',l.expires_at_ms,
             'old_expiry',old.expires_at_ms,'old_state',old.state,
             'allocations',(SELECT COUNT(*) FROM terminal_allocations),
             'processes',(SELECT COUNT(*) FROM processes),
             'reservations',(SELECT COUNT(*) FROM capacity_reservations),
             'active_holds',(SELECT COUNT(*) FROM capacity_reservations WHERE state IN ('held','reconciling')),
             'leases',(SELECT COUNT(*) FROM resource_leases WHERE resource_kind='terminal'),
             'controls',(SELECT COUNT(*) FROM terminal_control_intents),
             'dispatches',(SELECT COUNT(*) FROM action_dispatches),
             'release_intents',(SELECT COUNT(*) FROM terminal_release_intents),
             'stop_intents',(SELECT COUNT(*) FROM command_receipts WHERE command_type='StopProcess'))
             FROM terminal_sessions s JOIN resource_leases l ON l.lease_id=s.lease_id
             JOIN resource_leases old ON old.lease_id=?2 WHERE s.terminal_id=?1",
            [original.terminal_id.to_string(), original.lease_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    serde_json::from_str(&encoded).unwrap()
}

fn utc_ms() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

async fn expired_fixture() -> (LiveFixture, TerminalAcquisitionResult) {
    let mut fixture = LiveFixture::new(false).await;
    let mut runtime = terminal_configuration();
    runtime["lease_ttl_ms"] = json!(5000);
    let mut settings = command(
        fixture.authority,
        0xf011_4104,
        fixture.project,
        fixture.authority.as_uuid(),
        0,
        "SetSettings",
        json!({"scope_kind":"user","scope_id":"default","patch":{"terminal_runtime":runtime}}),
    );
    settings.project_id = None;
    assert_eq!(
        fixture.client.send_command(&settings).await.unwrap().state,
        ReceiptState::Accepted
    );
    let mut allocation = fixture.allocation(0xf011_4105);
    allocation.payload.get_mut("readiness").unwrap()["timeout_ms"] = json!(2500);
    fixture.start_terminal_with(allocation).await;
    let receipt = fixture
        .client
        .get_command_receipt(
            RequestId::from_u128(0xf011_8501),
            CommandId::from_u128(0xf011_4105),
        )
        .await
        .unwrap()
        .receipt;
    let acquired = observed_acquisition(&mut fixture, &receipt).await;
    (fixture, acquired)
}

fn same_live_child(fixture: &LiveFixture, before: &HostManifest) {
    let after = fixture.host_manifest();
    // Survival and identity are observed. This does not claim that every possible
    // signal is observable; absence of stop/release intentions is checked separately.
    for field in [
        "host_id",
        "process_id",
        "process_run_uuid",
        "pid",
        "pgid",
        "owner_uid",
        "boot_identity",
        "start_identity",
        "identity_backend",
        "socket_path",
        "launch_state",
        "authority_generation",
        "daemon_epoch",
        "effective_environment_digest",
    ] {
        assert_eq!(
            serde_json::to_value(&after).unwrap().get(field),
            serde_json::to_value(before).unwrap().get(field),
            "reacquisition retains {field}"
        );
    }
    let expected = unleash_platform::OsProcessIdentity {
        pid: before.pid.unwrap(),
        pgid: before.pgid.unwrap(),
        owner_uid: before.owner_uid,
        boot_identity: before.boot_identity.clone().unwrap(),
        start_identity: before.start_identity.clone().unwrap(),
        backend: before.identity_backend,
    };
    assert_eq!(
        unleash_platform::verify_process_identity(&expected).unwrap(),
        unleash_platform::ProcessVerification::Match
    );
    assert_eq!(
        std::fs::read(fixture.project_root.path().join("worker-starts")).unwrap(),
        b"started\n"
    );
}

fn control_request(
    fixture: &LiveFixture,
    acquired: &TerminalAcquisitionResult,
    revision: Revision,
    id: u128,
    kind: &str,
    extra: Value,
) -> CommandEnvelope {
    let mut request = command(
        fixture.authority,
        id,
        fixture.project,
        acquired.terminal_id.as_uuid(),
        revision.as_u64(),
        kind,
        json!({"terminal_id":acquired.terminal_id,"process_run_uuid":acquired.process_run_uuid,
            "lease_id":acquired.lease_id,"fence":acquired.fence}),
    );
    request.payload.extend(object(extra));
    request
}

async fn stale_commands(
    fixture: &mut LiveFixture,
    original: &TerminalAcquisitionResult,
    revision: Revision,
    base: u128,
) {
    for (offset, kind, extra) in [
        (
            0,
            "SendTerminalInput",
            json!({"input_seq":original.input_seq+1,"payload_bytes":b"apply-effect\n"}),
        ),
        (1, "ResizeTerminal", json!({"rows":37,"cols":112})),
    ] {
        let request = control_request(fixture, original, revision, base + offset, kind, extra);
        assert!(matches!(fixture.client.send_command(&request).await,
            Err(unleash_client::ClientError::Remote(error)) if error.code==ErrorCode::StaleFence));
        let count: i64 = connection(fixture)
            .query_row(
                "SELECT COUNT(*) FROM command_receipts WHERE command_id=?1",
                [request.command_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0, "a stale tuple prepares no input or resize");
    }
}

fn proof(fixture: &LiveFixture, receipt: &CommandReceipt) -> Value {
    let connection = connection(fixture);
    let (path, hash, action, dispatch, context_digest, count): (String, String, String, String, String, i64) = connection.query_row(
        "SELECT o.relative_path,o.object_hash,c.action_id,c.dispatch_id,c.context_digest,
          (SELECT COUNT(*) FROM action_dispatches d WHERE d.action_id=c.action_id)
         FROM terminal_control_intents c JOIN actions a ON a.action_id=c.action_id AND a.state='observed_success'
         JOIN broker_phase_records p ON p.action_id=c.action_id AND p.phase_key LIKE 'observation:%'
          AND json_extract(p.phase_json,'$.phase.receipt.state')='observed_success'
          AND json_extract(p.phase_json,'$.phase.receipt.dispatch_id')=c.dispatch_id
          AND json_extract(p.phase_json,'$.phase.receipt.output_digest')=c.observation_object_hash
         JOIN object_references r ON r.owner_kind='terminal_control_observation' AND r.owner_id=c.action_id
          AND r.source_field=c.dispatch_id AND r.object_hash=c.observation_object_hash AND r.state='live'
         JOIN object_records o ON o.object_hash=r.object_hash AND o.state='live'
         WHERE c.receipt_id=?1 AND c.state='observed'",
        [receipt.receipt_id.to_string()], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)),
    ).unwrap();
    assert_eq!(count, 1, "one native rotation is dispatched");
    let observation: Value = serde_json::from_slice(
        &std::fs::read(fixture.data.path().join("artifacts").join(path)).unwrap(),
    )
    .unwrap();
    assert_eq!(
        unleash_protocol::canonical_sha256(&observation)
            .unwrap()
            .to_string(),
        hash
    );
    assert_eq!(observation["action_id"], json!(action));
    assert_eq!(observation["dispatch_id"], json!(dispatch));
    assert_eq!(observation["context_digest"], json!(context_digest));
    let ack_hash: unleash_domain::Sha256Digest =
        serde_json::from_value(observation["transfer_ack_digest"].clone()).unwrap();
    assert!(ack_hash.as_raw_bytes().iter().any(|byte| *byte != 0));
    let (ack_path, context_json): (String, String) = connection.query_row(
        "SELECT o.relative_path,c.context_json FROM terminal_control_intents c
         JOIN object_references r ON r.owner_kind='terminal_expired_control_ack' AND r.owner_id=c.action_id
          AND r.source_field=c.dispatch_id AND r.object_hash=?2 AND r.state='live'
         JOIN object_records o ON o.object_hash=r.object_hash AND o.state='live'
         WHERE c.receipt_id=?1",
        [receipt.receipt_id.to_string(),ack_hash.to_string()], |row|Ok((row.get(0)?,row.get(1)?)),
    ).expect("activation retains the exact native ACK as a published object");
    let ack: Value = serde_json::from_slice(
        &std::fs::read(fixture.data.path().join("artifacts").join(ack_path)).unwrap(),
    )
    .unwrap();
    let context: Value = serde_json::from_str(&context_json).unwrap();
    assert_eq!(unleash_protocol::canonical_sha256(&ack).unwrap(), ack_hash);
    assert_eq!(ack["header"]["action_id"], json!(action));
    assert_eq!(ack["header"]["command_id"], json!(receipt.command_id));
    assert_eq!(ack["header"]["payload_hash"], json!(context_digest));
    assert_eq!(ack["dispatch_id"], json!(dispatch));
    assert_eq!(
        ack["header"]["resource_fence"],
        observation["resource_fence"]
    );
    assert_eq!(ack["header"]["daemon_epoch"], observation["daemon_epoch"]);
    assert_eq!(
        ack["header"]["process_run_uuid"],
        observation["process_run_uuid"]
    );
    assert_eq!(ack["expired_control"], context["expired_control"]);
    let source = &ack["expired_control"];
    assert!(
        source.is_object(),
        "a same-epoch rotation requires the expired source"
    );
    assert_eq!(source["previous_lease_id"], context["previous_lease_id"]);
    assert_eq!(source["previous_epoch"], context["previous_epoch"]);
    assert_eq!(source["previous_fence"], context["previous_fence"]);
    let old_expiry: i64 = connection
        .query_row(
            "SELECT expires_at_ms FROM resource_leases WHERE lease_id=?1",
            [source["previous_lease_id"].as_str().unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(source["expires_at_ms"], json!(old_expiry));
    assert!(source["observed_at_ms"].as_i64().unwrap() >= old_expiry);
    assert_eq!(
        ack["last_confirmed_input_seq"],
        observation["last_confirmed_input_seq"]
    );
    assert_eq!(ack["unknown_input_seqs"], json!([]));
    observation
}

#[tokio::test]
async fn t_f011_001_expired_owner_reacquires_same_live_pty_in_same_epoch() {
    let (mut fixture, original) = expired_fixture().await;
    let before = facts(&fixture, &original);
    assert_eq!(before["old_state"], "held");
    assert_eq!(before["active_holds"], 3);
    let native = fixture.host_manifest();
    let old_secret =
        unleash_process_host::load_control_secret(&native.control_secret_path).unwrap();
    let mut old_channel = HostClient::connect(
        &native.socket_path,
        native.process_run_uuid,
        native.authority_generation,
        native.daemon_epoch,
        native.highest_fence,
    )
    .unwrap();
    let header = old_channel.make_header(
        CommandId::from_u128(0xf011_8502),
        native.action_id,
        native.command_digest,
    );
    assert!(matches!(
        old_channel
            .call(&HostRequest::Handshake {
                header,
                current_secret: old_secret.expose_secret().into(),
                rotate_to_secret: None,
                require_higher_epoch: false
            })
            .unwrap(),
        HostResponse::HandshakeAck { .. }
    ));
    let daemon_pid = fixture.daemon.child.id();
    let expiry = before["expiry"].as_i64().unwrap();
    let deadline = Instant::now() + DEADLINE;
    while utc_ms() <= expiry {
        assert!(
            Instant::now() < deadline,
            "the fixture's real lease reaches its deadline"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        facts(&fixture, &original),
        before,
        "expiry alone does not rotate or renew control"
    );
    stale_commands(
        &mut fixture,
        &original,
        original.control_revision,
        0xf011_8510,
    )
    .await;
    same_live_child(&fixture, &native);
    assert!(!fixture.project_root.path().join("worker-effects").exists());

    let request = command(
        fixture.authority,
        0xf011_8520,
        fixture.project,
        original.terminal_id.as_uuid(),
        original.control_revision.as_u64(),
        "AcquireTerminal",
        json!({"terminal_id":original.terminal_id,"process_run_uuid":original.process_run_uuid,"scope_revision":2,"control_mode":"exclusive"}),
    );
    let receipt = fixture
        .client
        .send_command(&request)
        .await
        .expect("an expired owner may explicitly reacquire its live PTY in the same epoch");
    assert_eq!(receipt.state, ReceiptState::Accepted);
    let current = observed_acquisition(&mut fixture, &receipt).await;
    assert!(current.reused);
    assert_eq!(current.terminal_id, original.terminal_id);
    assert_eq!(current.process_id, original.process_id);
    assert_eq!(current.process_run_uuid, original.process_run_uuid);
    assert_eq!(current.daemon_epoch, original.daemon_epoch);
    assert_eq!(current.authority_generation, original.authority_generation);
    assert_eq!(
        current.control_revision.as_u64(),
        original.control_revision.as_u64() + 1
    );
    assert_ne!(current.lease_id, original.lease_id);
    assert!(current.fence > original.fence);
    let after = facts(&fixture, &original);
    assert_eq!(
        after["old_expiry"], before["old_expiry"],
        "an expired lease is never renewed"
    );
    for field in [
        "allocations",
        "processes",
        "reservations",
        "active_holds",
        "release_intents",
        "stop_intents",
    ] {
        assert_eq!(after[field], before[field], "no additional {field}");
    }
    assert_eq!(
        after["leases"].as_i64().unwrap(),
        before["leases"].as_i64().unwrap() + 1
    );
    assert_eq!(
        after["controls"].as_i64().unwrap(),
        before["controls"].as_i64().unwrap() + 1
    );
    assert_eq!(
        after["dispatches"].as_i64().unwrap(),
        before["dispatches"].as_i64().unwrap() + 1
    );
    let observed = proof(&fixture, &receipt);
    assert_eq!(observed["resource_fence"], json!(current.fence));
    assert_eq!(observed["daemon_epoch"], json!(current.daemon_epoch));
    assert_eq!(observed["host_id"], json!(native.host_id));
    assert_eq!(observed["process_run_uuid"], json!(native.process_run_uuid));
    assert_eq!(observed["os_identity"]["pid"], json!(native.pid.unwrap()));
    let rotated = fixture.host_manifest();
    assert_eq!(rotated.highest_fence, current.fence);
    let new_secret: HostControlSecret =
        unleash_process_host::load_control_secret(&rotated.control_secret_path).unwrap();
    assert!(
        !old_secret.constant_time_eq(new_secret.expose_secret()),
        "successful acquisition rotates the native capability"
    );
    let header = old_channel.make_header(
        CommandId::from_u128(0xf011_8521),
        native.action_id,
        native.command_digest,
    );
    assert!(
        matches!(old_channel.call(&HostRequest::Resize {header,secret:old_secret.expose_secret().into(),rows:43,cols:119}).unwrap(),
        HostResponse::Error {error} if matches!(error.code,ErrorCode::StaleFence | ErrorCode::AuthenticationFailed | ErrorCode::CapabilityDenied))
    );
    stale_commands(
        &mut fixture,
        &original,
        current.control_revision,
        0xf011_8530,
    )
    .await;
    same_live_child(&fixture, &native);

    assert_eq!(
        fixture.client.send_command(&request).await.unwrap(),
        receipt
    );
    assert_eq!(observed_acquisition(&mut fixture, &receipt).await, current);
    assert_eq!(proof(&fixture, &receipt), observed);
    assert_eq!(
        facts(&fixture, &original),
        after,
        "replay rotates no control and extends no deadline"
    );
    let input = control_request(
        &fixture,
        &current,
        current.control_revision,
        0xf011_8540,
        "SendTerminalInput",
        json!({"input_seq":current.input_seq+1,"payload_bytes":b"apply-effect\n"}),
    );
    let input_receipt = fixture.client.send_command(&input).await.unwrap();
    let input_action: String = connection(&fixture)
        .query_row(
            "SELECT action_id FROM terminal_input_intents WHERE command_id=?1",
            [input.command_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    let event = terminal_event(&fixture, &input_receipt, |event| {
        event.event_type == "ActionObserved"
            && event.payload.get("action_id") == Some(&json!(input_action))
    })
    .await;
    assert_eq!(event.payload.get("state"), Some(&json!("observed_success")));
    assert_eq!(
        fixture.client.send_command(&input).await.unwrap(),
        input_receipt
    );
    let deadline = Instant::now() + DEADLINE;
    loop {
        let page = fixture
            .client
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(0xf011_8541),
                query_type: "ReadTerminalLog".into(),
                project_id: Some(fixture.project),
                payload: object(
                    json!({"terminal_id":current.terminal_id,"after_offset":0,"max_bytes":65536}),
                ),
            })
            .await
            .unwrap();
        if page.result["text"]
            .as_str()
            .unwrap()
            .lines()
            .any(|line| line == "effect-recorded")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the retained child receives the new control's input"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        std::fs::read(fixture.project_root.path().join("worker-effects")).unwrap(),
        b"effect\n"
    );
    let inputs: (i64,i64) = connection(&fixture).query_row(
        "SELECT COUNT(*),(SELECT COUNT(*) FROM action_dispatches d JOIN terminal_input_intents i ON i.action_id=d.action_id WHERE i.command_id=?1) FROM terminal_input_intents WHERE command_id=?1",
        [input.command_id.to_string()], |row|Ok((row.get(0)?,row.get(1)?))).unwrap();
    assert_eq!(
        inputs,
        (1, 1),
        "replayed input has one durable intention and one dispatch"
    );
    same_live_child(&fixture, &native);
    assert_eq!(fixture.daemon.child.id(), daemon_pid);
    assert!(fixture.daemon.child.try_wait().unwrap().is_none());
}
