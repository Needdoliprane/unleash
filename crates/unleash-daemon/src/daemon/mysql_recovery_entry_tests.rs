// SPDX-License-Identifier: Apache-2.0
//! T-F002-001 / AC-F002-001 / REQ-PERSIST-001.
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "Fixture setup and assertions"
)]

use std::path::PathBuf;
use std::sync::Arc;

use sqlx::mysql::{MySqlConnectOptions, MySqlSslMode};
use sqlx::{Connection, MySqlConnection};
use unleash_domain::{DaemonInstanceId, DaemonMode, Sequence, StreamId};
use unleash_protocol::{EventCursor, EventEnvelope};
use unleash_store::mysql::MySqlProjectStore;
use unleash_store::{
    CONNECT_OBSERVER_PRINCIPAL, DaemonStateRow, INVENTORY_OBSERVER_PRINCIPAL, NoopCutpointObserver,
    ReadEventsOutcome, StoreError,
};

use super::recovery_entry::{RecoveryEntryStore, prepare_daemon_recovery};
use crate::error::DaemonError;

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

async fn open_fixture() -> (MySqlConnectOptions, MySqlProjectStore, MySqlConnection) {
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
