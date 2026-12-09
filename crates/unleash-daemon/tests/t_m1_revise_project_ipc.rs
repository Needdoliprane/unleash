// SPDX-License-Identifier: Apache-2.0
//! REQ-CORE-003/004/005, REQ-PERSIST-001/004: mutation IPC réelle et refus strict.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing
)]
use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::AsyncReadExt;
use tokio::time::timeout;
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{
    DaemonConfig, DaemonHandle, DaemonStartOutcome, PostCommitAction, PostCommitHook, UnleashDaemon,
};
use unleash_domain::{CommandId, ProjectId, RequestId, Revision, Sequence};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, EventCausationKind, LineageStatus, ProtocolVersion,
    QueryEnvelope, ReceiptState, SubscribeEventsFrame, SubscribeEventsRequest,
};
use unleash_testkit::local_test_dir;

fn object(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(map) => map,
        _ => panic!("objet attendu"),
    }
}

async fn start_project_daemon(config: DaemonConfig) -> (DaemonHandle, UnleashClient) {
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(config).await.unwrap() else {
        panic!("daemon attendu")
    };
    let client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "test",
    ))
    .await
    .unwrap();
    (handle, client)
}

struct DropProjectReply {
    command_id: CommandId,
    armed: AtomicBool,
}

impl PostCommitHook for DropProjectReply {
    fn after_commit(&self, envelope: &CommandEnvelope) -> PostCommitAction {
        if envelope.command_id == self.command_id && self.armed.swap(false, Ordering::AcqRel) {
            PostCommitAction::DropConnection
        } else {
            PostCommitAction::Continue
        }
    }
}

#[tokio::test]
async fn revise_project_is_atomic_idempotent_and_rejects_unknown_fields() {
    let rdv = local_test_dir("m1-revise-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("m1-revise-data").unwrap();
    let cfg = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let (handle, mut client) = start_project_daemon(cfg).await;
    let pid = ProjectId::from_u128(0x70);
    let mut cmd = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(1),
        command_id: CommandId::from_u128(2),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: Some(pid),
        aggregate_id: pid.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: "CreateProject".into(),
        payload: object(json!({"name":"avant", "weight":1})),
    };
    let mut invalid_create = cmd.clone();
    invalid_create.command_id = CommandId::from_u128(10);
    invalid_create
        .payload
        .insert("unexpected".into(), json!("DO_NOT_ECHO"));
    assert!(
        matches!(client.send_command(&invalid_create).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument && !e.message.contains("DO_NOT_ECHO"))
    );
    invalid_create.payload = object(json!({"name":"avant", "weight":"not-a-number"}));
    assert!(
        matches!(client.send_command(&invalid_create).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument)
    );
    let created = client.send_command(&cmd).await.unwrap();
    let mut stream = client
        .subscribe_events(&SubscribeEventsRequest {
            stream_id: created.event_cursor.stream_id,
            after_sequence: Sequence::new(created.event_cursor.sequence.as_u64() - 1),
            project_id: Some(pid),
            aggregate_id: None,
            batch_limit: 16,
        })
        .await
        .unwrap();
    // La première trame confirme que le flux est actif avant la mutation.
    let initial = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next_frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        matches!(initial, SubscribeEventsFrame::Events { events, .. } if events.iter().any(|e| e.event_type == "ProjectCreated"))
    );
    cmd.command_type = "ReviseProject".into();
    cmd.command_id = CommandId::from_u128(3);
    cmd.expected_revision = Revision::new(1);
    cmd.payload = object(
        json!({"name":"après", "description":"description", "weight":2, "primary_root_path":null, "sources":[], "repositories":[], "settings_json":{}}),
    );
    let receipt = client.send_command(&cmd).await.unwrap();
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next_frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        matches!(frame, SubscribeEventsFrame::Events { events, .. } if events.iter().any(|e| e.event_type == "ProjectRevised" && e.sequence == receipt.event_cursor.sequence))
    );
    assert_eq!(
        client.send_command(&cmd).await.unwrap().receipt_id,
        receipt.receipt_id
    );
    let mut invalid = cmd.clone();
    invalid.command_id = CommandId::from_u128(4);
    invalid.expected_revision = Revision::new(2);
    invalid.payload.insert("unexpected".into(), json!(true));
    assert!(
        matches!(client.send_command(&invalid).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument)
    );
    invalid.payload.remove("unexpected");
    invalid.payload.insert("sources".into(), json!([{"kind":"directory", "path_or_uri":"/", "label":"root", "read_only":true, "unexpected":true}]));
    assert!(
        matches!(client.send_command(&invalid).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument)
    );
    invalid.payload = cmd.payload.clone();
    invalid
        .payload
        .insert("settings_json".into(), json!({"unknown_option":"secret"}));
    assert!(
        matches!(client.send_command(&invalid).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument && !e.message.contains("secret"))
    );
    invalid.payload = cmd.payload.clone();
    invalid.aggregate_id = uuid::Uuid::from_u128(0x71);
    assert!(
        matches!(client.send_command(&invalid).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument)
    );
    let mut probe = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Probe,
        "test",
    ))
    .await
    .unwrap();
    assert!(
        matches!(probe.send_command(&cmd).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::CapabilityDenied)
    );
    let (snapshot, cursor) = client
        .get_state_snapshot(RequestId::from_u128(9), Some(pid), Map::new())
        .await
        .unwrap();
    assert_eq!(snapshot["projects"][0]["name"], "après");
    assert_eq!(snapshot["projects"][0]["revision"], 2);
    assert_eq!(cursor, receipt.event_cursor);
    let mut stale = cmd.clone();
    stale.command_id = CommandId::from_u128(5);
    assert!(
        matches!(client.send_command(&stale).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::RevisionConflict)
    );
    handle.shutdown_graceful("test").await.unwrap();
}

#[tokio::test]
async fn t_f001_005_create_project_receipt_survives_restart() {
    let rdv = local_test_dir("f001-restart-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("f001-restart-data").unwrap();
    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let command_id = CommandId::from_u128(0x501);
    let hook = Arc::new(DropProjectReply {
        command_id,
        armed: AtomicBool::new(true),
    });
    let (handle, mut client) = start_project_daemon(DaemonConfig {
        post_commit_hook: Some(hook.clone()),
        ..config.clone()
    })
    .await;
    let lineage = client.hello().authority_generation;
    let stream_id = client.hello().stream_id;
    let first_instance = client.hello().daemon_instance_id;
    let first_epoch = client.hello().daemon_epoch;
    assert_eq!(first_epoch.as_u64(), 1);
    let project_id = ProjectId::from_u128(0x71);
    let mut command = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(1),
        command_id,
        authority_generation: lineage,
        actor_ref: None,
        project_id: Some(project_id),
        aggregate_id: project_id.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: "CreateProject".into(),
        payload: object(json!({"name": "Projet durable", "weight": 1})),
    };
    assert!(matches!(
        client.send_command(&command).await,
        Err(ClientError::Disconnected { .. })
    ));
    assert!(!hook.armed.load(Ordering::Acquire));
    drop(client);
    handle.shutdown_graceful("restart fixture").await.unwrap();
    drop(handle);

    let (handle, mut client) = start_project_daemon(config).await;
    assert_eq!(client.hello().authority_generation, lineage);
    assert_eq!(client.hello().stream_id, stream_id);
    let restarted_instance = client.hello().daemon_instance_id;
    let restarted_epoch = client.hello().daemon_epoch;
    assert_ne!(restarted_instance, first_instance);
    assert_eq!(restarted_epoch, first_epoch.next());
    let inspection = client
        .get_command_receipt(RequestId::from_u128(2), command_id)
        .await
        .unwrap();
    assert_eq!(inspection.lineage_status, LineageStatus::Current);
    assert_eq!(inspection.authority_generation, lineage);
    command.request_id = RequestId::from_u128(3);
    let receipt = client.send_command(&command).await.unwrap();
    assert_eq!(receipt, inspection.receipt);
    assert_eq!(receipt.aggregate_id, project_id.as_uuid());
    assert_eq!(receipt.new_revision, Revision::new(1));
    assert_eq!(receipt.event_cursor.stream_id, stream_id);

    let snapshot = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(4),
            query_type: "GetProject".into(),
            project_id: Some(project_id),
            payload: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(snapshot.result.get("project_id"), Some(&json!(project_id)));
    assert_eq!(snapshot.result.get("name"), Some(&json!("Projet durable")));
    assert_eq!(snapshot.result.get("revision"), Some(&json!(1)));
    let watermark = snapshot.watermark.expect("watermark de GetProject");
    assert_eq!(watermark.stream_id, stream_id);
    assert!(watermark.sequence >= receipt.event_cursor.sequence);

    let mut subscription = client
        .subscribe_events(&SubscribeEventsRequest {
            stream_id,
            after_sequence: Sequence::new(0),
            project_id: None,
            aggregate_id: None,
            batch_limit: 16,
        })
        .await
        .unwrap();
    // Lire le journal jusqu'au watermark, y compris les événements de reprise sans projet.
    let (created_ids, recovery_events) = tokio::time::timeout(Duration::from_secs(5), async {
        let mut created_ids = BTreeSet::new();
        let mut recovery_events = Vec::new();
        loop {
            let frame = subscription.next_frame().await.unwrap().unwrap();
            let SubscribeEventsFrame::Events { events, cursor } = frame else {
                panic!("rejeu du journal attendu, reçu {frame:?}");
            };
            assert_eq!(cursor.stream_id, stream_id);
            for event in events {
                if event.event_type == "ProjectCreated" {
                    assert_eq!(event.project_id, Some(project_id));
                    assert_eq!(event.aggregate_id, project_id.as_uuid());
                    assert_eq!(event.aggregate_revision, Revision::new(1));
                    assert_eq!(event.command_id, Some(command_id));
                    assert_eq!(event.sequence, receipt.event_cursor.sequence);
                    created_ids.insert(event.event_id);
                } else if matches!(
                    event.event_type.as_str(),
                    "DaemonRecoveryStarted" | "DaemonReady"
                ) {
                    recovery_events.push(event);
                }
            }
            if cursor.sequence >= watermark.sequence {
                break (created_ids, recovery_events);
            }
        }
    })
    .await
    .expect("le rejeu atteint le watermark de GetProject");
    assert_eq!(created_ids.len(), 1);
    let [first_started, first_ready, restart_started, restart_ready] = recovery_events.as_slice()
    else {
        panic!("deux paires d'événements de reprise attendues : {recovery_events:?}");
    };
    for (started, ready, epoch, instance, previous_mode) in [
        (
            first_started,
            first_ready,
            first_epoch,
            first_instance,
            "ready",
        ),
        (
            restart_started,
            restart_ready,
            restarted_epoch,
            restarted_instance,
            "stopped",
        ),
    ] {
        assert_eq!(started.event_type, "DaemonRecoveryStarted");
        assert_eq!(ready.event_type, "DaemonReady");
        assert!(started.sequence < ready.sequence);
        assert_eq!(ready.aggregate_revision, started.aggregate_revision.next());

        for event in [started, ready] {
            assert_eq!(event.stream_id, stream_id);
            assert!(event.sequence <= watermark.sequence);
            assert_eq!(event.aggregate_id, lineage.as_uuid());
            assert!(event.project_id.is_none());
            assert!(event.command_id.is_none());
            assert_eq!(
                event.payload.get("daemon_epoch"),
                Some(&json!(epoch.as_u64()))
            );
            assert_eq!(
                event.payload.get("daemon_instance_id"),
                Some(&json!(instance))
            );
        }

        assert_eq!(started.causation.kind, EventCausationKind::External);
        assert_eq!(started.causation.id, instance.to_string());
        assert_eq!(started.correlation_id, started.event_id);
        assert_eq!(
            started.payload.get("previous_mode"),
            Some(&json!(previous_mode))
        );

        assert_eq!(ready.causation.kind, EventCausationKind::Event);
        assert_eq!(ready.causation.id, started.event_id.to_string());
        assert_eq!(ready.correlation_id, started.event_id);
        assert_eq!(ready.payload.get("mode"), Some(&json!("ready")));
    }
    assert!(first_ready.sequence < receipt.event_cursor.sequence);
    assert!(receipt.event_cursor.sequence < restart_started.sequence);
    drop(subscription);
    drop(client);
    handle.shutdown_graceful("test").await.unwrap();
}

async fn run_project_cli(binary: &Path, socket: &Path, arguments: &[&str]) -> Output {
    const RUN_TIMEOUT: Duration = Duration::from_secs(10);
    const REAP_TIMEOUT: Duration = Duration::from_secs(5);

    let mut child = tokio::process::Command::new(binary)
        .arg("--socket")
        .arg(socket)
        .args(["--timeout-ms", "3000"])
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("lancement du binaire CLI du même arbre");
    let mut stdout_pipe = child.stdout.take().expect("pipe stdout de la CLI");
    let mut stderr_pipe = child.stderr.take().expect("pipe stderr de la CLI");
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let wait = async {
        if let Ok(status) = timeout(RUN_TIMEOUT, child.wait()).await {
            return status.map(|status| (status, false));
        }
        child.start_kill()?;
        timeout(REAP_TIMEOUT, child.wait())
            .await
            .map_err(std::io::Error::other)?
            .map(|status| (status, true))
    };
    // Les lectures restent actives pendant l'attente et la récolte du fils.
    let capture_timeout = RUN_TIMEOUT + REAP_TIMEOUT;
    let (status, stdout_capture, stderr_capture) = tokio::join!(
        wait,
        timeout(capture_timeout, stdout_pipe.read_to_end(&mut stdout)),
        timeout(capture_timeout, stderr_pipe.read_to_end(&mut stderr)),
    );
    let diagnostic = || describe_project_cli_output(&stdout, &stderr);
    let (status, timed_out) = status
        .unwrap_or_else(|error| panic!("attente ou récolte de la CLI: {error}\n{}", diagnostic()));
    assert!(
        !timed_out,
        "la CLI a dépassé le délai du test et a été récoltée ({status})\n{}",
        diagnostic()
    );
    assert!(
        matches!(stdout_capture, Ok(Ok(_))) && matches!(stderr_capture, Ok(Ok(_))),
        "capture incomplète: stdout {stdout_capture:?}, stderr {stderr_capture:?}\n{}",
        diagnostic()
    );
    Output {
        status,
        stdout,
        stderr,
    }
}

fn describe_project_cli_output(stdout: &[u8], stderr: &[u8]) -> String {
    format!(
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(stdout),
        String::from_utf8_lossy(stderr)
    )
}

// T-F015-003 / AC-F015-003 / REQ-CLI-003 : rattacher le rejeu CLI au vrai ledger SQLite.
#[tokio::test]
#[ignore = "fournir UNLEASH_TEST_CLI_BIN construit depuis le même arbre que le daemon"]
async fn t_f015_003_cli_replays_create_project_after_lost_reply() {
    const DAEMON_STEP_TIMEOUT: Duration = Duration::from_secs(15);

    let binary = PathBuf::from(
        std::env::var_os("UNLEASH_TEST_CLI_BIN").expect("chemin absolu du binaire CLI de fixture"),
    );
    assert!(binary.is_absolute() && binary.is_file());

    let rdv = local_test_dir("f015-replay-rdv").unwrap();
    tokio::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700))
        .await
        .unwrap();
    let data = local_test_dir("f015-replay-data").unwrap();
    let request = local_test_dir("f015-replay-request").unwrap();
    let payload = request.path().join("create-project.json");
    tokio::fs::write(&payload, br#"{"name":"Projet CLI durable","weight":1}"#)
        .await
        .unwrap();
    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let project_id = ProjectId::from_u128(0xf015_0301);
    let command_id = CommandId::from_u128(0xf015_0302);
    let hook = Arc::new(DropProjectReply {
        command_id,
        armed: AtomicBool::new(true),
    });
    let (handle, initial_client) = timeout(
        DAEMON_STEP_TIMEOUT,
        start_project_daemon(DaemonConfig {
            post_commit_hook: Some(hook.clone()),
            ..config.clone()
        }),
    )
    .await
    .expect("délai de démarrage de la fixture CLI");
    let hello = initial_client.hello();
    let (lineage, stream_id) = (hello.authority_generation, hello.stream_id);
    let (first_instance, first_epoch) = (hello.daemon_instance_id, hello.daemon_epoch);
    drop(initial_client);
    let project = project_id.to_string();
    let command = command_id.to_string();
    let generation = lineage.to_string();
    let payload_argument = format!("@{}", payload.display());
    let arguments = [
        "op",
        "command",
        "CreateProject",
        "--project",
        &project,
        "--aggregate",
        &project,
        "--expected-revision",
        "0",
        "--payload",
        &payload_argument,
        "--command-id",
        &command,
        "--authority-generation",
        &generation,
    ];

    let first = run_project_cli(&binary, handle.socket_path(), &arguments).await;
    assert_eq!(
        first.status.code(),
        Some(7),
        "issue de la commande attendue\n{}",
        describe_project_cli_output(&first.stdout, &first.stderr)
    );
    assert!(first.stdout.is_empty());
    let uncertain: Value = serde_json::from_slice(&first.stderr).unwrap();
    assert_eq!(uncertain.get("exit_code"), Some(&json!(7)));
    assert_eq!(uncertain.get("operation"), Some(&json!("CreateProject")));
    assert!(uncertain.get("receipt").is_none());
    assert!(
        uncertain
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|message| message.contains(command.as_str()))
    );
    let first_request: RequestId =
        serde_json::from_value(uncertain.get("request_id").unwrap().clone()).unwrap();
    assert!(!hook.armed.load(Ordering::Acquire));
    timeout(
        DAEMON_STEP_TIMEOUT,
        handle.shutdown_graceful("restart CLI fixture"),
    )
    .await
    .expect("délai d'arrêt avant réouverture de la fixture CLI")
    .unwrap();
    drop(handle);

    let (handle, mut reader) = timeout(DAEMON_STEP_TIMEOUT, start_project_daemon(config))
        .await
        .expect("délai de réouverture de la fixture CLI");
    let hello = reader.hello();
    assert_eq!(hello.authority_generation, lineage);
    assert_eq!(hello.stream_id, stream_id);
    assert_ne!(hello.daemon_instance_id, first_instance);
    assert_eq!(hello.daemon_epoch, first_epoch.next());
    let inspection = reader
        .get_command_receipt(RequestId::from_u128(1), command_id)
        .await
        .unwrap();
    assert_eq!(inspection.lineage_status, LineageStatus::Current);
    assert_eq!(inspection.authority_generation, lineage);
    let receipt = inspection.receipt;
    assert_eq!(receipt.command_id, command_id);
    assert_eq!(receipt.aggregate_id, project_id.as_uuid());
    assert_eq!(receipt.new_revision, Revision::new(1));
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(receipt.event_cursor.stream_id, stream_id);

    let replay = run_project_cli(&binary, handle.socket_path(), &arguments).await;
    assert_eq!(
        replay.status.code(),
        Some(0),
        "rejeu CLI attendu\n{}",
        describe_project_cli_output(&replay.stdout, &replay.stderr)
    );
    assert!(replay.stderr.is_empty());
    let output: Value = serde_json::from_slice(&replay.stdout).unwrap();
    assert_eq!(output.get("command_id"), Some(&json!(command_id)));
    assert_eq!(output.get("authority_generation"), Some(&json!(lineage)));
    assert_eq!(output.get("receipt"), Some(&json!(receipt)));
    let replay_request: RequestId =
        serde_json::from_value(output.get("request_id").unwrap().clone()).unwrap();
    assert_ne!(first_request, replay_request);

    let snapshot = reader
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(2),
            query_type: "GetProject".into(),
            project_id: Some(project_id),
            payload: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(snapshot.result.get("project_id"), Some(&json!(project_id)));
    assert_eq!(
        snapshot.result.get("name"),
        Some(&json!("Projet CLI durable"))
    );
    assert_eq!(snapshot.result.get("revision"), Some(&json!(1)));
    let watermark = snapshot.watermark.expect("watermark de GetProject");
    assert_eq!(watermark.stream_id, stream_id);
    assert!(watermark.sequence >= receipt.event_cursor.sequence);

    let mut subscription = reader
        .subscribe_events(&SubscribeEventsRequest {
            stream_id,
            after_sequence: Sequence::new(0),
            project_id: None,
            aggregate_id: None,
            batch_limit: 16,
        })
        .await
        .unwrap();
    let created = tokio::time::timeout(Duration::from_secs(5), async {
        let mut count = 0;
        loop {
            let frame = subscription.next_frame().await.unwrap().unwrap();
            let SubscribeEventsFrame::Events { events, cursor } = frame else {
                panic!("rejeu du journal attendu, reçu {frame:?}");
            };
            assert_eq!(cursor.stream_id, stream_id);
            for event in events {
                if event.event_type == "ProjectCreated" && event.sequence <= watermark.sequence {
                    assert_eq!(event.project_id, Some(project_id));
                    assert_eq!(event.aggregate_id, project_id.as_uuid());
                    assert_eq!(event.aggregate_revision, Revision::new(1));
                    assert_eq!(event.command_id, Some(command_id));
                    assert_eq!(event.sequence, receipt.event_cursor.sequence);
                    count += 1;
                }
            }
            if cursor.sequence >= watermark.sequence {
                break count;
            }
        }
    })
    .await
    .expect("le journal doit atteindre le watermark de GetProject");
    assert_eq!(created, 1);
    drop(subscription);
    drop(reader);
    timeout(
        DAEMON_STEP_TIMEOUT,
        handle.shutdown_graceful("test CLI replay"),
    )
    .await
    .expect("délai d'arrêt final de la fixture CLI")
    .unwrap();
}
