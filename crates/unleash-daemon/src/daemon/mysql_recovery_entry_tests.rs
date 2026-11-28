// SPDX-License-Identifier: Apache-2.0
//! T-F002-001 / AC-F002-001 / REQ-PERSIST-001.
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "Fixture setup and assertions"
)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};
use sqlx::mysql::{MySqlConnectOptions, MySqlSslMode};
use sqlx::{Connection, MySqlConnection};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_domain::{
    ActorId, CommandId, DaemonInstanceId, DaemonMode, ProjectId, RequestId, Revision, Sequence,
    StreamId,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, EventCausationKind, EventCursor, EventEnvelope,
    ProtocolVersion, QueryEnvelope, ReasonCode, ReceiptState, Sensitivity,
};
use unleash_store::mysql::MySqlProjectStore;
use unleash_store::{
    AggregateKind, CONNECT_OBSERVER_PRINCIPAL, CommandMutation, CommitCommandRequest,
    CommitOutcome, DaemonStateRow, EventAppendSpec, INVENTORY_OBSERVER_PRINCIPAL,
    NoopCutpointObserver, ProjectRecord, ReadEventsOutcome, SnapshotProjection, StoreError,
};
use unleash_testkit::local_test_dir;

use super::recovery_entry::{RecoveryEntryStore, prepare_daemon_recovery};
use crate::{DaemonConfig, DaemonError, DaemonStartOutcome, StorageBackend, UnleashDaemon};

#[tokio::test]
#[ignore = "requires a fresh, disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_daemon_lists_projects_on_socket_after_ready() {
    let (options, mut store, mut observer) = open_fixture().await;
    let initial = store.daemon_state().await.unwrap();
    let project = seed_socket_project(&mut store, &initial).await;
    store.shutdown().await.unwrap();

    let rdv = local_test_dir("f002-mysql-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("f002-mysql-data").unwrap();
    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        storage_backend: StorageBackend::MySql,
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) =
        UnleashDaemon::start_mysql_fixture(config, options.clone())
            .await
            .unwrap()
    else {
        panic!("a new MySQL daemon must own the fixture socket");
    };
    tokio::time::timeout(Duration::from_secs(15), handle.wait_ready())
        .await
        .unwrap_or_else(|_| panic!("the MySQL daemon did not signal Ready"))
        .unwrap();
    assert_eq!(handle.mode(), DaemonMode::Ready);

    let (epoch, instance, sequence): (u64, String, u64) = sqlx::query_as(
        "SELECT ledger.daemon_epoch, ledger.daemon_instance_id, ready.sequence_number
         FROM mysql_project_ledger AS ledger
         JOIN events AS ready ON ready.stream_id = ledger.stream_id
              AND ready.sequence_number = ledger.last_sequence
         JOIN events AS started ON started.stream_id = ready.stream_id
              AND started.event_id = ready.causation_event_id
              AND started.causation_instance_id = ledger.daemon_instance_id
         WHERE ledger.singleton = 1 AND ledger.authority_generation = ? AND ledger.stream_id = ?
           AND ledger.daemon_mode = 'ready' AND ready.event_type = 'DaemonReady'
           AND started.event_type = 'DaemonRecoveryStarted' AND started.sequence_number > ?",
    )
    .bind(initial.authority_generation.to_string())
    .bind(initial.stream_id.to_string())
    .bind(project.cursor.sequence.as_u64())
    .fetch_one(&mut observer)
    .await
    .unwrap_or_else(|_| panic!("expected the recovery's Ready event at the MySQL watermark"));
    let ready_cursor = EventCursor::new(initial.stream_id, Sequence::new(sequence));

    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "f002-mysql-fixture",
    ))
    .await
    .unwrap();
    let hello = client.hello();
    assert_eq!(hello.authority_generation, initial.authority_generation);
    assert_eq!(hello.stream_id, initial.stream_id);
    assert_eq!(hello.daemon_epoch.as_u64(), epoch);
    assert_eq!(hello.daemon_instance_id.to_string(), instance);
    let list = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xf002_1204),
            query_type: "ListProjects".into(),
            project_id: None,
            payload: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(list.result, serde_json::json!([&project.value]));
    assert_eq!(list.watermark, Some(ready_cursor));
    assert_socket_refusals(&mut client, handle.socket_path(), project.value.project_id).await;
    handle.shutdown_graceful("fixture").await.unwrap();
    assert!(!handle.socket_path().exists());
    drop(client);
    let successor = MySqlProjectStore::connect(options, Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    successor.shutdown().await.unwrap();
    observer.close().await.unwrap();
}

async fn assert_socket_refusals(client: &mut UnleashClient, socket: &Path, project: ProjectId) {
    let unsupported = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xf002_1205),
        query_type: "GetProject".into(),
        project_id: Some(project),
        payload: Map::new(),
    };
    assert!(matches!(
        client.query(&unsupported).await,
        Err(ClientError::Remote(error)) if error.reason_code == Some(ReasonCode::StorageUnavailable)
    ));
    let mut probe = UnleashClient::connect(ClientConfig::new(
        socket.to_path_buf(),
        ClientKind::Probe,
        "f002-mysql-fixture",
    ))
    .await
    .unwrap();
    let list = QueryEnvelope {
        query_type: "ListProjects".into(),
        project_id: None,
        request_id: RequestId::from_u128(0xf002_1206),
        ..unsupported
    };
    assert!(matches!(
        probe.query(&list).await,
        Err(ClientError::Remote(error)) if error.code == ErrorCode::CapabilityDenied
    ));
}

async fn seed_socket_project(
    store: &mut MySqlProjectStore,
    state: &DaemonStateRow,
) -> SnapshotProjection<ProjectRecord> {
    let project_id = ProjectId::from_u128(0xf002_1201);
    let request_id = RequestId::from_u128(0xf002_1202);
    let name = "Retained socket project";
    let weight = 4;
    let payload = Map::from_iter([
        ("name".into(), Value::from(name)),
        ("weight".into(), Value::from(weight)),
    ]);
    let request = CommitCommandRequest {
        actor_id: ActorId::new(format!("uid:{}", state.owner_uid)).unwrap(),
        envelope: CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id,
            command_id: CommandId::from_u128(0xf002_1203),
            authority_generation: state.authority_generation,
            actor_ref: None,
            project_id: Some(project_id),
            aggregate_id: project_id.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "CreateProject".into(),
            payload: payload.clone(),
        },
        target_aggregate: AggregateKind::Project,
        operation_id: None,
        receipt_state: ReceiptState::Accepted,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::CreateProject {
            project_id,
            name: name.into(),
            weight,
        },
        events: vec![EventAppendSpec {
            event_type: "ProjectCreated".into(),
            aggregate_type: AggregateKind::Project,
            aggregate_id: project_id.as_uuid(),
            aggregate_revision: Revision::new(1),
            project_id: Some(project_id),
            correlation_id: request_id.as_uuid(),
            causation_kind: EventCausationKind::Command,
            causation_id: None,
            payload,
            sensitivity: Sensitivity::Project,
            outbox_destinations: Vec::new(),
        }],
        capacity_reservations: Vec::new(),
        budget_reservations: Vec::new(),
    };
    let CommitOutcome::Committed(receipt) = store.commit_command(request).await.unwrap() else {
        panic!("the fresh MySQL fixture must commit the project");
    };
    let project = store.get_project_snapshot(project_id).await.unwrap();
    assert_eq!(project.value.project_id, project_id);
    assert_eq!(project.value.name, name);
    assert_eq!(project.value.weight, weight);
    assert_eq!(project.value.revision, receipt.new_revision);
    assert_eq!(project.cursor, receipt.event_cursor);
    project
}

#[tokio::test]
#[ignore = "requires a fresh, disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_daemon_recovery_entry_survives_restart() {
    let (options, mut store, mut observer) = open_fixture().await;
    let initial = store.daemon_state().await.unwrap();
    assert_eq!(initial.mode, DaemonMode::Ready);
    assert!(read_principals(&mut observer).await.is_empty());

    let first_instance = DaemonInstanceId::from_u128(0xf002_1101);
    let (first, previous, first_event) = prepare_daemon_recovery(
        RecoveryEntryStore::MySql {
            store: &mut store,
            instance: first_instance,
        },
        "fixture-boot",
    )
    .await
    .unwrap();
    assert_eq!(previous, initial.mode);
    assert_eq!(first.daemon_epoch, initial.daemon_epoch);
    assert_started(
        &initial,
        &first,
        &first_event,
        first_instance,
        Sequence::new(1),
    );
    let principals = read_principals(&mut observer).await;
    assert_three_principals(&principals, initial.owner_uid);
    store.shutdown().await.unwrap();

    let mut reopened = MySqlProjectStore::connect(options, Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    assert_eq!(reopened.daemon_state().await.unwrap(), first);
    assert_journal(
        &mut reopened,
        initial.stream_id,
        std::slice::from_ref(&first_event),
    )
    .await;
    assert_eq!(read_principals(&mut observer).await, principals);

    let second_instance = DaemonInstanceId::from_u128(0xf002_1102);
    let (second, previous, second_event) = prepare_daemon_recovery(
        RecoveryEntryStore::MySql {
            store: &mut reopened,
            instance: second_instance,
        },
        "fixture-boot",
    )
    .await
    .unwrap();
    assert_eq!(previous, DaemonMode::Recovering);
    assert_eq!(second.daemon_epoch, first.daemon_epoch.next());
    assert_started(
        &first,
        &second,
        &second_event,
        second_instance,
        first_event.sequence.next(),
    );
    assert_ne!(first_event.event_id, second_event.event_id);
    assert_eq!(reopened.daemon_state().await.unwrap(), second);
    assert_eq!(read_principals(&mut observer).await, principals);
    assert_journal(
        &mut reopened,
        initial.stream_id,
        &[first_event, second_event],
    )
    .await;
    reopened.shutdown().await.unwrap();
    observer
        .close()
        .await
        .unwrap_or_else(|_| panic!("failed to close fixture observer"));
}

#[tokio::test]
#[ignore = "requires a fresh, disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_daemon_principal_collision_prevents_recovery_entry() {
    let (_, mut store, mut observer) = open_fixture().await;
    let initial = store.daemon_state().await.unwrap();
    let inserted = sqlx::query(
        "INSERT INTO principals (principal_id, principal_kind, actor_id, state, created_at_ms)
         VALUES (?, 'system', ?, 'active', ?)",
    )
    .bind("system:fixture-daemon-inventory-collision")
    .bind(INVENTORY_OBSERVER_PRINCIPAL)
    .bind(1_700_000_000_000_i64)
    .execute(&mut observer)
    .await
    .unwrap_or_else(|_| panic!("failed to seed fixture actor collision"));
    assert_eq!(inserted.rows_affected(), 1);
    let seeded = read_principals(&mut observer).await;
    assert_eq!(seeded.len(), 1);

    let result = prepare_daemon_recovery(
        RecoveryEntryStore::MySql {
            store: &mut store,
            instance: DaemonInstanceId::from_u128(0xf002_1103),
        },
        "fixture-boot",
    )
    .await;
    assert!(matches!(
        result,
        Err(DaemonError::Store(StoreError::InvariantViolation(_)))
    ));
    assert_eq!(read_principals(&mut observer).await, seeded);
    assert_eq!(store.daemon_state().await.unwrap(), initial);
    assert_journal(&mut store, initial.stream_id, &[]).await;
    store.shutdown().await.unwrap();
    observer
        .close()
        .await
        .unwrap_or_else(|_| panic!("failed to close fixture observer"));
}

pub(super) async fn open_fixture() -> (MySqlConnectOptions, MySqlProjectStore, MySqlConnection) {
    let url =
        std::env::var("UNLEASH_TEST_MYSQL_URL").unwrap_or_else(|_| panic!("fixture URL required"));
    let ca =
        std::env::var_os("UNLEASH_TEST_MYSQL_CA").unwrap_or_else(|| panic!("fixture CA required"));
    let options = url
        .parse::<MySqlConnectOptions>()
        .unwrap_or_else(|_| panic!("invalid MySQL fixture URL"));
    assert!(
        options
            .get_database()
            .is_some_and(|name| name.starts_with("unleash_f002_")),
        "a disposable F002 schema is required"
    );
    let options = options
        .ssl_mode(MySqlSslMode::VerifyIdentity)
        .ssl_ca(PathBuf::from(ca));
    let store = MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    let observer = MySqlConnection::connect_with(&options)
        .await
        .unwrap_or_else(|_| panic!("failed to connect fixture observer"));
    (options, store, observer)
}

type PrincipalRow = (String, String, String, String, i64);

async fn read_principals(observer: &mut MySqlConnection) -> Vec<PrincipalRow> {
    sqlx::query_as(
        "SELECT principal_id, principal_kind, actor_id, state, created_at_ms
         FROM principals ORDER BY principal_id",
    )
    .fetch_all(observer)
    .await
    .unwrap_or_else(|_| panic!("failed to read fixture principals"))
}

fn assert_three_principals(rows: &[PrincipalRow], owner_uid: u32) {
    let owner = format!("uid:{owner_uid}");
    let expected = [
        (CONNECT_OBSERVER_PRINCIPAL, "system"),
        (INVENTORY_OBSERVER_PRINCIPAL, "system"),
        (owner.as_str(), "user"),
    ];
    assert_eq!(rows.len(), expected.len());
    let created_at = rows.first().unwrap().4;
    for ((id, kind, actor, state, created), (expected_id, expected_kind)) in
        rows.iter().zip(expected)
    {
        assert_eq!(id.as_str(), expected_id);
        assert_eq!(kind.as_str(), expected_kind);
        assert_eq!(actor, id);
        assert_eq!(state, "active");
        assert_eq!(*created, created_at);
    }
}

fn assert_started(
    previous: &DaemonStateRow,
    current: &DaemonStateRow,
    event: &EventEnvelope,
    instance: DaemonInstanceId,
    sequence: Sequence,
) {
    assert_eq!(current.mode, DaemonMode::Recovering);
    assert_eq!(current.daemon_instance_id, instance);
    assert_eq!(current.authority_generation, previous.authority_generation);
    assert_eq!(current.stream_id, previous.stream_id);
    assert_eq!(current.revision, previous.revision.next());
    assert_eq!(event.event_type, "DaemonRecoveryStarted");
    assert_eq!(event.stream_id, current.stream_id);
    assert_eq!(event.sequence, sequence);
    assert_eq!(event.causation.id, instance.to_string());
}

async fn assert_journal(
    store: &mut MySqlProjectStore,
    stream: StreamId,
    expected: &[EventEnvelope],
) {
    let start = Sequence::new(0);
    let last = expected.last().map_or(start, |event| event.sequence);
    assert_eq!(
        store.read_events(stream, start, 3, None).await.unwrap(),
        ReadEventsOutcome::Events {
            events: expected.to_vec(),
            cursor: EventCursor::new(stream, last),
        }
    );
}
