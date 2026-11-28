//! REQ-PERSIST-001 / T-F001-005. `MySQL` 8.4 transaction test on a disposable schema.
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "Fixture setup and test assertions"
)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use sqlx::mysql::{MySqlConnectOptions, MySqlSslMode};
use sqlx::{Connection, MySqlConnection};
use unleash_domain::{
    AccountId, ActionId, ActorId, AuthorityGeneration, CommandId, DaemonEpoch, DaemonInstanceId,
    DaemonMode, LeaseId, ProjectId, RequestId, ReservationId, Revision, Sequence, Sha256Digest,
};
use unleash_protocol::{
    CommandEnvelope, EventCausation, EventCausationKind, EventCursor, EventEnvelope, LineageStatus,
    ProtocolVersion, ReasonCode, ReceiptState, Sensitivity,
};
use unleash_store::mysql::MySqlProjectStore;
use unleash_store::{
    AggregateKind, CONNECT_OBSERVER_PRINCIPAL, CommandMutation, CommitCommandRequest,
    CommitOutcome, CutpointObserver, DaemonStateRow, EventAppendSpec, INVENTORY_OBSERVER_PRINCIPAL,
    NoopCutpointObserver, ReadEventsOutcome, ReceiptInspectionOutcome, StoreCutpoint, StoreError,
};

struct LoseCommitReply;

impl CutpointObserver for LoseCommitReply {
    fn hit(&self, point: StoreCutpoint) -> Result<(), StoreError> {
        if point == StoreCutpoint::C2AfterCommandCommit {
            return Err(StoreError::CutpointInjected {
                cutpoint: "C2".into(),
                message: "fixture discarded the commit reply".into(),
            });
        }
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires a disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_create_project() {
    let options = fixture_options();
    let mut store = MySqlProjectStore::connect(options.clone(), Arc::new(LoseCommitReply))
        .await
        .unwrap();
    let lineage = store.active_authority_generation().await.unwrap();
    let mut request = project_request(lineage, 1, "Durable project");
    let project_id = request.envelope.project_id.unwrap();
    let command_id = request.envelope.command_id;

    assert!(matches!(
        store.commit_command(request.clone()).await,
        Err(StoreError::CutpointInjected { cutpoint, .. }) if cutpoint == "C2"
    ));
    store.shutdown().await.unwrap();

    let mut store = MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    assert_eq!(store.active_authority_generation().await.unwrap(), lineage);
    let ReceiptInspectionOutcome::Full(inspection) = store
        .inspect_command_receipt(&request.actor_id, command_id)
        .await
        .unwrap()
    else {
        panic!("full receipt expected after reconnecting");
    };
    assert_eq!(inspection.authority_generation, lineage);
    assert_eq!(inspection.lineage_status, LineageStatus::Current);
    let receipt = inspection.receipt;
    assert_eq!(receipt.command_id, command_id);
    assert_eq!(receipt.aggregate_id, project_id.as_uuid());
    assert_eq!(receipt.new_revision, Revision::new(1));
    assert_eq!(receipt.state, ReceiptState::Accepted);

    request.envelope.request_id = RequestId::from_u128(0xf002_0302);
    assert_eq!(
        store.commit_command(request).await.unwrap(),
        CommitOutcome::IdempotentReplay(receipt.clone())
    );
    assert!(matches!(
        store.commit_command(project_request(lineage, 1, "Different project name")).await,
        Err(StoreError::IdempotencyConflict { command_id: conflict }) if conflict == command_id
    ));
    let snapshot = store.get_project_snapshot(project_id).await.unwrap();
    assert_eq!(snapshot.value.project_id, project_id);
    assert_eq!(snapshot.value.name, "Durable project");
    assert_eq!(snapshot.value.revision, Revision::new(1));
    assert_eq!(snapshot.cursor, receipt.event_cursor);

    let ReadEventsOutcome::Events { events, cursor } = store
        .read_events(receipt.event_cursor.stream_id, Sequence::new(0), 16, None)
        .await
        .unwrap()
    else {
        panic!("event replay expected after reconnecting");
    };
    let [created] = events.as_slice() else {
        panic!("one committed journal event expected, got {}", events.len());
    };
    assert_eq!(cursor, receipt.event_cursor);
    assert_eq!(created.stream_id, cursor.stream_id);
    assert_eq!(created.sequence, cursor.sequence);
    assert_eq!(created.event_type, "ProjectCreated");
    assert_eq!(created.project_id, Some(project_id));
    assert_eq!(created.aggregate_id, project_id.as_uuid());
    assert_eq!(created.aggregate_revision, Revision::new(1));
    assert_eq!(created.command_id, Some(command_id));
    assert_eq!(
        created.causation,
        EventCausation::from_command_receipt(receipt.receipt_id)
    );

    assert_failed_append_rolls_back(&mut store, &options, lineage, cursor).await;
    store.shutdown().await.unwrap();
}

/// T-F002-001 / REQ-PERSIST-001.
#[tokio::test]
#[ignore = "requires a disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_lists_projects_in_one_snapshot_after_reopen() {
    const EARLY_MS: i64 = 1_700_000_000_000;
    const TIED_MS: i64 = EARLY_MS + 1;

    let options = fixture_options();
    let mut store = MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    let state = store.daemon_state().await.unwrap();
    let mut cursor = EventCursor::new(state.stream_id, Sequence::new(0));
    let empty = store.list_projects_snapshot().await.unwrap();
    assert!(empty.value.is_empty());
    assert_eq!(empty.cursor, cursor);

    let mut expected = Vec::new();
    for (slot, name) in [(2, "Zulu"), (1, "Alpha"), (3, "Bravo")] {
        let request = project_request(state.authority_generation, slot, name);
        let project_id = request.envelope.project_id.unwrap();
        let CommitOutcome::Committed(receipt) = store.commit_command(request).await.unwrap() else {
            panic!("a new project must return a committed receipt");
        };
        assert_eq!(
            receipt.event_cursor,
            EventCursor::new(cursor.stream_id, cursor.sequence.next())
        );
        cursor = receipt.event_cursor;
        let project = store.get_project_snapshot(project_id).await.unwrap().value;
        assert_eq!(project.project_id, project_id);
        assert_eq!(project.name, name);
        assert_eq!(project.weight, 1);
        assert_eq!(project.revision, receipt.new_revision);
        expected.push(project);
    }
    let [zulu, alpha, bravo] = expected.as_slice() else {
        panic!("three project records expected");
    };
    assert!(alpha.project_id < zulu.project_id && zulu.project_id < bravo.project_id);
    let fixed_order = [
        (bravo.project_id, EARLY_MS),
        (alpha.project_id, TIED_MS),
        (zulu.project_id, TIED_MS),
    ];
    expected.sort_by_key(|project| (project.created_at_ms, project.project_id));
    store.shutdown().await.unwrap();

    let mut reopened = MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    let listed = reopened.list_projects_snapshot().await.unwrap();
    assert_eq!(listed.value, expected);
    assert_eq!(listed.cursor, cursor);

    let mut fixture = MySqlConnection::connect_with(&options)
        .await
        .unwrap_or_else(|_| panic!("failed to connect to the project ordering fixture"));
    for (project_id, created_at_ms) in fixed_order {
        let changed = sqlx::query("UPDATE projects SET created_at_ms = ? WHERE project_id = ?")
            .bind(created_at_ms)
            .bind(project_id.to_string())
            .execute(&mut fixture)
            .await
            .unwrap();
        assert_eq!(changed.rows_affected(), 1);
    }
    fixture.close().await.unwrap();
    let ordered = reopened.list_projects_snapshot().await.unwrap();
    let keys: Vec<_> = ordered
        .value
        .iter()
        .map(|project| (project.project_id, project.created_at_ms.as_i64()))
        .collect();
    assert_eq!(keys, fixed_order);
    assert_eq!(ordered.cursor, cursor);
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_store_rejects_parallel_writer() {
    let options = fixture_options();
    let mut owner = MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    let lineage = owner.active_authority_generation().await.unwrap();
    assert!(
        matches!(
            MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver)).await,
            Err(StoreError::StorageUnavailable(detail))
                if detail == "MySQL autorité déjà détenue ou verrou indisponible"
        ),
        "the authority lock must reject the second Store"
    );

    let request = project_request(lineage, 4, "Project from the current writer");
    let actor = request.actor_id.clone();
    let command = request.envelope.command_id;
    let project = request.envelope.project_id.unwrap();
    let CommitOutcome::Committed(receipt) = owner.commit_command(request).await.unwrap() else {
        panic!("the current writer must be able to commit after refusing a second Store");
    };
    assert_eq!(receipt.command_id, command);
    assert_eq!(receipt.aggregate_id, project.as_uuid());
    assert_eq!(receipt.new_revision, Revision::new(1));
    assert_eq!(receipt.state, ReceiptState::Accepted);
    let initial_read = owner
        .inspect_command_receipt(&actor, command)
        .await
        .unwrap();
    let ReceiptInspectionOutcome::Full(inspection) = &initial_read else {
        panic!("the current writer must be able to read the committed receipt");
    };
    assert_eq!(inspection.receipt, receipt);
    assert_eq!(inspection.authority_generation, lineage);
    assert_eq!(inspection.lineage_status, LineageStatus::Current);

    let stream = receipt.event_cursor.stream_id;
    let original_journal = owner
        .read_events(stream, Sequence::new(0), 2, None)
        .await
        .unwrap();
    let ReadEventsOutcome::Events { events, cursor } = &original_journal else {
        panic!("the current writer must be able to read the authority stream");
    };
    let [event] = events.as_slice() else {
        panic!("one committed event expected, got {}", events.len());
    };
    assert_eq!(*cursor, receipt.event_cursor);
    assert_eq!(cursor.sequence, Sequence::new(1));
    assert_eq!(event.event_type, "ProjectCreated");
    assert_eq!(event.stream_id, stream);
    assert_eq!(event.sequence, cursor.sequence);
    assert_eq!(event.project_id, Some(project));
    assert_eq!(event.command_id, Some(command));
    assert_eq!(
        event.causation,
        EventCausation::from_command_receipt(receipt.receipt_id)
    );
    owner.shutdown().await.unwrap();

    let mut successor = MySqlProjectStore::connect(options, Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    assert_eq!(
        successor.active_authority_generation().await.unwrap(),
        lineage
    );
    assert_eq!(
        successor
            .inspect_command_receipt(&actor, command)
            .await
            .unwrap(),
        initial_read
    );
    assert_eq!(
        successor
            .read_events(stream, Sequence::new(0), 2, None)
            .await
            .unwrap(),
        original_journal
    );
    successor.shutdown().await.unwrap();
}

/// T-F002-005 / AC-F002-005 / REQ-PERSIST-005.
#[tokio::test]
#[ignore = "requires an empty, disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_initializes_and_reopens_current_schema() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let (options, mut fixture, mut store) = open_empty_schema_fixture().await;
        let tables = schema_tables(&mut fixture).await;
        let (version, digest, writer_epoch) = schema_identity(&mut fixture).await;
        let state = store.daemon_state().await.unwrap();
        let request = project_request(state.authority_generation, 30, "Current schema project");
        let project = request.envelope.project_id.unwrap();
        let CommitOutcome::Committed(receipt) = store.commit_command(request.clone()).await.unwrap()
        else {
            panic!("expected a committed project before reopening the current schema");
        };
        store.shutdown().await.unwrap();

        let mut reopened = MySqlProjectStore::connect(options, Arc::new(NoopCutpointObserver))
            .await
            .unwrap();
        let reopened_tables = schema_tables(&mut fixture).await;
        let reopened_identity = schema_identity(&mut fixture).await;
        let reopened_state = reopened.daemon_state().await.unwrap();
        let inspection = reopened
            .inspect_command_receipt(&request.actor_id, request.envelope.command_id)
            .await
            .unwrap();
        let snapshot = reopened.get_project_snapshot(project).await.unwrap();
        reopened.shutdown().await.unwrap();
        fixture.close().await.unwrap();

        assert_eq!(
            tables,
            [
                "actions",
                "budget_accounts",
                "budget_reservations",
                "command_receipts",
                "events",
                "mysql_project_ledger",
                "principals",
                "projects",
                "resource_fences",
                "resource_leases",
            ],
            "fresh MySQL schemas must contain only current tables and no migration journal"
        );
        assert_eq!(reopened_tables, tables);
        assert_eq!(version, 6);
        assert_eq!(
            digest,
            Sha256Digest::from_bytes(include_bytes!("../src/mysql/schema.sql")).as_prefixed_str()
        );
        assert_eq!(
            reopened_identity,
            (version, digest, writer_epoch.checked_add(1).unwrap())
        );
        assert_eq!(reopened_state, state);
        let ReceiptInspectionOutcome::Full(inspection) = inspection else {
            panic!("expected the retained receipt from the original schema");
        };
        assert_eq!(inspection.lineage_status, LineageStatus::Current);
        assert_eq!(inspection.authority_generation, state.authority_generation);
        assert_eq!(inspection.receipt, receipt);
        assert_eq!(snapshot.value.name, "Current schema project");
        assert_eq!(snapshot.value.revision, receipt.new_revision);
        assert_eq!(snapshot.cursor, receipt.event_cursor);
    })
    .await
    .unwrap_or_else(|_| panic!("current schema initialization and reopen timed out"));
}

/// T-F002-005 / AC-F002-005 / REQ-PERSIST-005.
#[tokio::test]
#[ignore = "requires an empty, disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_refuses_divergent_schema_without_writes() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let (options, mut fixture, mut store) = open_empty_schema_fixture().await;
        let lineage = store.active_authority_generation().await.unwrap();
        let request = project_request(lineage, 31, "Retained on schema refusal");
        assert!(matches!(
            store.commit_command(request).await.unwrap(),
            CommitOutcome::Committed(_)
        ));
        store.shutdown().await.unwrap();

        let (_, digest, _) = schema_identity(&mut fixture).await;
        let foreign = Sha256Digest::from_bytes(b"foreign fixture schema").as_prefixed_str();
        replace_fixture_digest(&mut fixture, &digest, &foreign).await;
        assert_schema_refused_without_writes(&options, &mut fixture).await;
        replace_fixture_digest(&mut fixture, &foreign, &digest).await;

        sqlx::raw_sql("RENAME TABLE budget_reservations TO fixture_reservations")
            .execute(&mut fixture)
            .await
            .unwrap();
        assert_schema_refused_without_writes(&options, &mut fixture).await;
        sqlx::raw_sql("RENAME TABLE fixture_reservations TO budget_reservations")
            .execute(&mut fixture)
            .await
            .unwrap();

        sqlx::raw_sql("ALTER TABLE projects ADD COLUMN fixture_note BIGINT NOT NULL DEFAULT 17")
            .execute(&mut fixture)
            .await
            .unwrap();
        assert_schema_refused_without_writes(&options, &mut fixture).await;
        let notes: Vec<i64> = sqlx::query_scalar("SELECT fixture_note FROM projects")
            .fetch_all(&mut fixture)
            .await
            .unwrap();
        assert_eq!(notes, [17]);
        fixture.close().await.unwrap();
    })
    .await
    .unwrap_or_else(|_| panic!("divergent schema refusal timed out"));
}

async fn open_empty_schema_fixture() -> (MySqlConnectOptions, MySqlConnection, MySqlProjectStore) {
    let options = fixture_options();
    let mut fixture = MySqlConnection::connect_with(&options)
        .await
        .unwrap_or_else(|_| panic!("failed to open the schema fixture observer"));
    assert!(
        schema_tables(&mut fixture).await.is_empty(),
        "the schema fixture must start empty"
    );
    let store = MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    (options, fixture, store)
}

async fn schema_tables(fixture: &mut MySqlConnection) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT TABLE_NAME FROM information_schema.TABLES
         WHERE TABLE_SCHEMA = DATABASE() ORDER BY BINARY TABLE_NAME",
    )
    .fetch_all(fixture)
    .await
    .unwrap()
}

async fn schema_identity(fixture: &mut MySqlConnection) -> (i64, String, u64) {
    sqlx::query_as(
        "SELECT schema_version, schema_digest, writer_epoch FROM mysql_project_ledger WHERE singleton = 1",
    )
    .fetch_one(fixture)
    .await
    .unwrap()
}

async fn replace_fixture_digest(fixture: &mut MySqlConnection, from: &str, to: &str) {
    let changed = sqlx::query(
        "UPDATE mysql_project_ledger SET schema_digest = ? WHERE singleton = 1 AND schema_digest = ?",
    )
    .bind(to)
    .bind(from)
    .execute(fixture)
    .await
    .unwrap();
    assert_eq!(changed.rows_affected(), 1);
}

async fn assert_schema_refused_without_writes(
    options: &MySqlConnectOptions,
    fixture: &mut MySqlConnection,
) {
    let tables = schema_tables(fixture).await;
    let identity = schema_identity(fixture).await;
    let rows = retained_schema_fixture_rows(fixture).await;
    assert_eq!(rows.len(), 1);
    let refusal = match MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver))
        .await
    {
        Ok(unexpected) => {
            unexpected.shutdown().await.unwrap();
            panic!("the incompatible MySQL schema admitted a writer");
        }
        Err(error) => error,
    };
    assert_eq!(refusal.reason_code(), Some(ReasonCode::InvariantViolation));
    assert_eq!(schema_tables(fixture).await, tables);
    assert_eq!(schema_identity(fixture).await, identity);
    assert_eq!(retained_schema_fixture_rows(fixture).await, rows);
}

async fn retained_schema_fixture_rows(
    fixture: &mut MySqlConnection,
) -> Vec<(String, String, u64, String, String, String)> {
    sqlx::query_as(
        "SELECT l.authority_generation, l.stream_id, l.last_sequence,
                p.name, r.response_json, e.envelope_json
         FROM mysql_project_ledger l
         JOIN events e ON e.stream_id = l.stream_id
         JOIN command_receipts r ON r.receipt_id = e.causation_receipt_id
         JOIN projects p ON p.project_id = e.project_id
         WHERE l.singleton = 1 ORDER BY e.sequence_number",
    )
    .fetch_all(fixture)
    .await
    .unwrap()
}

/// T-F002-001 / AC-F002-001 / REQ-PERSIST-001.
#[tokio::test]
#[ignore = "requires a disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_daemon_principals_are_atomic() {
    const FIXTURE_PRINCIPAL: &str = "system:fixture-inventory-collision";
    const FIXTURE_CREATED_AT_MS: i64 = 1_700_000_000_000;

    let options = fixture_options();
    let mut store = MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    let mut fixture = MySqlConnection::connect_with(&options)
        .await
        .unwrap_or_else(|_| panic!("failed to connect to the principals fixture"));
    let owner_uid = store
        .daemon_state()
        .await
        .unwrap()
        .owner_uid
        .wrapping_add(1);
    let owner = sqlx::query("UPDATE mysql_project_ledger SET owner_uid = ? WHERE singleton = 1")
        .bind(owner_uid)
        .execute(&mut fixture)
        .await
        .unwrap_or_else(|_| panic!("failed to set the principals fixture owner"));
    assert_eq!(owner.rows_affected(), 1);
    let initial_state = store.daemon_state().await.unwrap();
    assert_eq!(initial_state.owner_uid, owner_uid);
    let seeded = sqlx::query(
        "INSERT INTO principals (principal_id, principal_kind, actor_id, state, created_at_ms)
         VALUES (?, 'system', ?, 'active', ?)",
    )
    .bind(FIXTURE_PRINCIPAL)
    .bind(INVENTORY_OBSERVER_PRINCIPAL)
    .bind(FIXTURE_CREATED_AT_MS)
    .execute(&mut fixture)
    .await
    .unwrap_or_else(|_| panic!("failed to seed the principals fixture"));
    assert_eq!(seeded.rows_affected(), 1);
    let initial_principals = vec![(
        FIXTURE_PRINCIPAL.to_owned(),
        "system".to_owned(),
        INVENTORY_OBSERVER_PRINCIPAL.to_owned(),
        "active".to_owned(),
        FIXTURE_CREATED_AT_MS,
    )];
    assert_eq!(
        read_fixture_principals(&mut fixture).await,
        initial_principals
    );

    let refused = store.initialize_daemon_principals().await;
    assert!(
        matches!(refused, Err(StoreError::InvariantViolation(_))),
        "expected an inventory actor collision, got {refused:?}"
    );
    assert_eq!(
        read_fixture_principals(&mut fixture).await,
        initial_principals
    );
    assert_principal_initialization_preserves_recovery(&mut store, &initial_state).await;

    let removed = sqlx::query("DELETE FROM principals WHERE principal_id = ? AND actor_id = ?")
        .bind(FIXTURE_PRINCIPAL)
        .bind(INVENTORY_OBSERVER_PRINCIPAL)
        .execute(&mut fixture)
        .await
        .unwrap_or_else(|_| panic!("failed to remove the principals fixture row"));
    assert_eq!(removed.rows_affected(), 1);
    store.initialize_daemon_principals().await.unwrap();
    let mut initialized = read_fixture_principals(&mut fixture).await;
    assert_initialized_principals(&initialized, initial_state.owner_uid);

    let deactivated = sqlx::query(
        "UPDATE principals SET state = 'inactive', created_at_ms = ? WHERE principal_id = ?",
    )
    .bind(FIXTURE_CREATED_AT_MS)
    .bind(CONNECT_OBSERVER_PRINCIPAL)
    .execute(&mut fixture)
    .await
    .unwrap_or_else(|_| panic!("failed to update the principals fixture"));
    assert_eq!(deactivated.rows_affected(), 1);
    let observer = initialized
        .iter_mut()
        .find(|(id, ..)| id == CONNECT_OBSERVER_PRINCIPAL)
        .unwrap();
    observer.3 = "inactive".to_owned();
    observer.4 = FIXTURE_CREATED_AT_MS;
    store.shutdown().await.unwrap();

    let mut reopened = MySqlProjectStore::connect(options, Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    assert_eq!(read_fixture_principals(&mut fixture).await, initialized);
    reopened.initialize_daemon_principals().await.unwrap();
    assert_eq!(read_fixture_principals(&mut fixture).await, initialized);
    assert_principal_initialization_preserves_recovery(&mut reopened, &initial_state).await;
    reopened.shutdown().await.unwrap();
    fixture
        .close()
        .await
        .unwrap_or_else(|_| panic!("failed to close the principals fixture"));
}

type FixturePrincipalRow = (String, String, String, String, i64);

async fn read_fixture_principals(connection: &mut MySqlConnection) -> Vec<FixturePrincipalRow> {
    sqlx::query_as(
        "SELECT principal_id, principal_kind, actor_id, state, created_at_ms
         FROM principals ORDER BY principal_id",
    )
    .fetch_all(connection)
    .await
    .unwrap_or_else(|_| panic!("failed to read the principals fixture"))
}

fn assert_initialized_principals(rows: &[FixturePrincipalRow], owner_uid: u32) {
    let local = format!("uid:{owner_uid}");
    let identities: Vec<_> = rows
        .iter()
        .map(|(id, kind, actor, state, _)| {
            (id.as_str(), kind.as_str(), actor.as_str(), state.as_str())
        })
        .collect();
    assert_eq!(
        identities,
        [
            (
                CONNECT_OBSERVER_PRINCIPAL,
                "system",
                CONNECT_OBSERVER_PRINCIPAL,
                "active",
            ),
            (
                INVENTORY_OBSERVER_PRINCIPAL,
                "system",
                INVENTORY_OBSERVER_PRINCIPAL,
                "active",
            ),
            (local.as_str(), "user", local.as_str(), "active"),
        ]
    );
    let created_at_ms = rows.first().unwrap().4;
    assert!(rows.iter().all(|row| row.4 == created_at_ms));
}

async fn assert_principal_initialization_preserves_recovery(
    store: &mut MySqlProjectStore,
    initial_state: &DaemonStateRow,
) {
    assert_eq!(&store.daemon_state().await.unwrap(), initial_state);
    let cursor = EventCursor::new(initial_state.stream_id, Sequence::new(0));
    assert_eq!(
        store
            .read_events(cursor.stream_id, cursor.sequence, 3, None)
            .await
            .unwrap(),
        ReadEventsOutcome::Events {
            events: Vec::new(),
            cursor,
        }
    );
}

#[tokio::test]
#[ignore = "requires a disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_daemon_recovery_entry() {
    let options = fixture_options();
    let mut store = MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    let before = store.daemon_state().await.unwrap();
    assert_eq!(before.daemon_epoch, DaemonEpoch::INITIAL);
    let project = project_request(before.authority_generation, 3, "Project before recovery");
    let actor = project.actor_id.clone();
    let command = project.envelope.command_id;
    let CommitOutcome::Committed(receipt) = store.commit_command(project).await.unwrap() else {
        panic!("project receipt required before entering recovery");
    };

    let first_instance = DaemonInstanceId::from_u128(0xf002_0401);
    let (first, previous_mode, started) = store
        .enter_daemon_recovery("fixture-boot-a", first_instance)
        .await
        .unwrap();
    assert_eq!(previous_mode, before.mode);
    assert_eq!(first.daemon_epoch, before.daemon_epoch);
    let cursor = assert_recovery_started(
        &before,
        &first,
        &started,
        receipt.event_cursor,
        first_instance,
        "fixture-boot-a",
    );
    assert_eq!(
        store
            .read_events(cursor.stream_id, receipt.event_cursor.sequence, 3, None)
            .await
            .unwrap(),
        ReadEventsOutcome::Events {
            events: vec![started.clone()],
            cursor,
        }
    );
    store.shutdown().await.unwrap();

    let mut store = MySqlProjectStore::connect(options, Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    assert_eq!(store.daemon_state().await.unwrap(), first);
    let second_instance = DaemonInstanceId::from_u128(0xf002_0402);
    let (second, previous_mode, restarted) = store
        .enter_daemon_recovery("fixture-boot-b", second_instance)
        .await
        .unwrap();
    assert_eq!(previous_mode, DaemonMode::Recovering);
    assert_eq!(second.daemon_epoch, first.daemon_epoch.next());
    let cursor = assert_recovery_started(
        &first,
        &second,
        &restarted,
        cursor,
        second_instance,
        "fixture-boot-b",
    );
    assert_eq!(store.daemon_state().await.unwrap(), second);
    assert_eq!(
        store
            .read_events(cursor.stream_id, receipt.event_cursor.sequence, 3, None)
            .await
            .unwrap(),
        ReadEventsOutcome::Events {
            events: vec![started, restarted],
            cursor,
        }
    );
    let ReceiptInspectionOutcome::Full(inspection) = store
        .inspect_command_receipt(&actor, command)
        .await
        .unwrap()
    else {
        panic!("project receipt required after reopening and entering recovery again");
    };
    assert_eq!(inspection.authority_generation, before.authority_generation);
    assert_eq!(inspection.lineage_status, LineageStatus::Current);
    assert_eq!(inspection.receipt, receipt);
    store.shutdown().await.unwrap();
}

/// T-F002-001 / AC-F002-001 / REQ-PERSIST-001.
#[tokio::test]
#[ignore = "requires a disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_daemon_recovery_completion() {
    let options = fixture_options();
    let mut store = MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    let before = store.daemon_state().await.unwrap();
    let instance = DaemonInstanceId::from_u128(0xf002_0404);
    let boot = "fixture-boot-ready";
    let (recovering, previous_mode, started) =
        store.enter_daemon_recovery(boot, instance).await.unwrap();
    assert_eq!(previous_mode, before.mode);
    let beginning = EventCursor::new(before.stream_id, Sequence::new(0));
    let started_cursor =
        assert_recovery_started(&before, &recovering, &started, beginning, instance, boot);

    let (finished, ready): (DaemonStateRow, EventEnvelope) = store
        .finish_daemon_recovery(started.event_id)
        .await
        .unwrap();
    let expected_state = DaemonStateRow {
        mode: DaemonMode::Ready,
        revision: recovering.revision.next(),
        ..recovering
    };
    assert_eq!(finished, expected_state);
    assert_eq!(store.daemon_state().await.unwrap(), expected_state);

    assert_eq!(ready.event_type, "DaemonReady");
    assert_eq!(ready.stream_id, started_cursor.stream_id);
    assert_eq!(ready.sequence, started_cursor.sequence.next());
    assert_eq!(ready.aggregate_id, started.aggregate_id);
    assert_eq!(ready.aggregate_revision, expected_state.revision);
    assert_eq!(ready.project_id, None);
    assert_eq!(ready.command_id, None);
    assert_eq!(ready.causation.kind, EventCausationKind::Event);
    assert_eq!(ready.causation.id, started.event_id.to_string());
    assert_eq!(ready.correlation_id, started.event_id);
    assert_eq!(ready.sensitivity, Sensitivity::Public);
    assert_eq!(
        ready.payload,
        serde_json::Map::from_iter([
            ("mode".into(), Value::from("ready")),
            (
                "daemon_epoch".into(),
                Value::from(expected_state.daemon_epoch.as_u64()),
            ),
            (
                "daemon_instance_id".into(),
                Value::from(instance.to_string())
            ),
        ])
    );

    let cursor = EventCursor::new(ready.stream_id, ready.sequence);
    let expected_page = ReadEventsOutcome::Events {
        events: vec![started, ready],
        cursor,
    };
    assert_eq!(
        store
            .read_events(beginning.stream_id, beginning.sequence, 3, None)
            .await
            .unwrap(),
        expected_page
    );
    store.shutdown().await.unwrap();

    let mut reopened = MySqlProjectStore::connect(options, Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    assert_eq!(reopened.daemon_state().await.unwrap(), expected_state);
    assert_eq!(
        reopened.active_authority_generation().await.unwrap(),
        expected_state.authority_generation
    );
    assert_eq!(
        reopened
            .read_events(beginning.stream_id, beginning.sequence, 3, None)
            .await
            .unwrap(),
        expected_page
    );
    reopened.shutdown().await.unwrap();
}

/// T-F002-001 / AC-F002-001 / REQ-PERSIST-001.
#[tokio::test]
#[ignore = "requires a disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_recovery_classifies_leases_atomically() {
    let options = fixture_options();
    let mut store = MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    let mut observer = MySqlConnection::connect_with(&options)
        .await
        .unwrap_or_else(|_| panic!("failed to connect to the lease fixture"));
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE()
         AND TABLE_NAME IN ('resource_fences', 'resource_leases') ORDER BY TABLE_NAME",
    )
    .fetch_all(&mut observer)
    .await
    .unwrap();
    assert_eq!(
        tables,
        ["resource_fences", "resource_leases"],
        "the qualified MySQL schema must retain leases and fences"
    );
    let (_, _, initial_start) = store
        .enter_daemon_recovery("lease-boot-a", DaemonInstanceId::from_u128(0xf002_0910))
        .await
        .unwrap();
    let (previous, baseline) = finish_lease_recovery(&mut store, &initial_start).await;
    seed_recovery_leases(&mut observer, &previous).await;
    let mut expected = read_recovery_leases(&mut observer).await;
    assert_eq!(expected.states, ["held", "released", "held"]);
    assert_eq!(expected.fences.len(), 3);

    let (recovering, _, started) = store
        .enter_daemon_recovery("lease-boot-b", DaemonInstanceId::from_u128(0xf002_0911))
        .await
        .unwrap();
    assert_eq!(recovering.mode, DaemonMode::Recovering);
    assert_eq!(recovering.daemon_epoch, previous.daemon_epoch.next());
    assert_eq!(started.sequence, baseline.sequence.next());
    let mut trigger = install_failed_append_trigger(&options).await;
    let refused = store.finish_daemon_recovery(started.event_id).await;
    remove_failed_append_trigger(&mut trigger).await;
    assert!(matches!(refused, Err(StoreError::StorageUnavailable(_))));
    assert_eq!(store.daemon_state().await.unwrap(), recovering);
    assert_eq!(read_recovery_leases(&mut observer).await, expected);
    assert_eq!(
        store
            .read_events(started.stream_id, started.sequence, 2, None)
            .await
            .unwrap(),
        ReadEventsOutcome::Events {
            events: Vec::new(),
            cursor: EventCursor::new(started.stream_id, started.sequence),
        }
    );

    let (finished, ready) = finish_lease_recovery(&mut store, &started).await;
    "suspect".clone_into(expected.states.first_mut().unwrap());
    assert_eq!(
        read_recovery_leases(&mut observer).await,
        expected,
        "DaemonReady must classify only the current authority's held lease"
    );
    store.shutdown().await.unwrap();
    let mut reopened = MySqlProjectStore::connect(options, Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    assert_eq!(reopened.daemon_state().await.unwrap(), finished);
    assert_eq!(read_recovery_leases(&mut observer).await, expected);

    let (next, _, restarted) = reopened
        .enter_daemon_recovery("lease-boot-c", DaemonInstanceId::from_u128(0xf002_0912))
        .await
        .unwrap();
    assert_eq!(next.daemon_epoch, finished.daemon_epoch.next());
    assert_eq!(restarted.sequence, ready.sequence.next());
    let (_, again) = finish_lease_recovery(&mut reopened, &restarted).await;
    assert_eq!(read_recovery_leases(&mut observer).await, expected);
    assert_eq!(
        reopened
            .read_events(baseline.stream_id, baseline.sequence, 5, None)
            .await
            .unwrap(),
        ReadEventsOutcome::Events {
            cursor: EventCursor::new(baseline.stream_id, again.sequence),
            events: vec![started, ready, restarted, again],
        }
    );
    reopened.shutdown().await.unwrap();
}

async fn finish_lease_recovery(
    store: &mut MySqlProjectStore,
    started: &EventEnvelope,
) -> (DaemonStateRow, EventEnvelope) {
    let (finished, ready) = store
        .finish_daemon_recovery(started.event_id)
        .await
        .unwrap();
    assert_eq!(finished.mode, DaemonMode::Ready);
    assert_eq!(ready.event_type, "DaemonReady");
    assert_eq!(ready.stream_id, started.stream_id);
    assert_eq!(ready.sequence, started.sequence.next());
    assert_eq!(ready.correlation_id, started.event_id);
    assert_eq!(ready.causation.kind, EventCausationKind::Event);
    assert_eq!(ready.causation.id, started.event_id.to_string());
    (finished, ready)
}

/// T-F002-001 / AC-F002-001 / REQ-PERSIST-001.
#[tokio::test]
#[ignore = "requires a disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_recovery_classifies_actions_and_reservations_atomically() {
    let options = fixture_options();
    let mut store = MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    let mut fixture = MySqlConnection::connect_with(&options)
        .await
        .unwrap_or_else(|_| panic!("failed to connect to the action fixture"));
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE()
         AND TABLE_NAME IN ('actions', 'budget_accounts', 'budget_reservations') ORDER BY TABLE_NAME",
    )
    .fetch_all(&mut fixture)
    .await
    .unwrap();
    assert_eq!(
        tables,
        ["actions", "budget_accounts", "budget_reservations"],
        "the qualified MySQL schema must retain actions, budget accounts, and reservations"
    );
    store.initialize_daemon_principals().await.unwrap();
    let (_, _, initial_start) = store
        .enter_daemon_recovery("actions-boot-a", DaemonInstanceId::from_u128(0xf002_0a10))
        .await
        .unwrap();
    let (previous, baseline) = store
        .finish_daemon_recovery(initial_start.event_id)
        .await
        .unwrap();
    seed_recovery_actions(&mut fixture, &previous).await;
    seed_action_budgets(&mut fixture).await;
    let mut expected = read_action_recovery_rows(&mut fixture).await;

    let instance = DaemonInstanceId::from_u128(0xf002_0a11);
    let (recovering, previous_mode, started) = store
        .enter_daemon_recovery("actions-boot-b", instance)
        .await
        .unwrap();
    assert_eq!(previous_mode, DaemonMode::Ready);
    assert_eq!(recovering.daemon_epoch, previous.daemon_epoch.next());
    assert_recovery_started(
        &previous,
        &recovering,
        &started,
        EventCursor::new(baseline.stream_id, baseline.sequence),
        instance,
        "actions-boot-b",
    );
    assert_rejected_ready_preserves_actions(
        &mut store,
        &mut fixture,
        &recovering,
        &started,
        &expected,
    )
    .await;

    let (finished, ready) = store
        .finish_daemon_recovery(started.event_id)
        .await
        .unwrap();
    assert_eq!(
        finished,
        DaemonStateRow {
            mode: DaemonMode::Ready,
            revision: recovering.revision.next(),
            ..recovering
        }
    );
    expect_classified_action_rows(&mut expected);
    assert_eq!(
        read_action_recovery_rows(&mut fixture).await,
        expected,
        "DaemonReady must classify only interrupted actions and their held reservations"
    );
    let page = action_recovery_page(&mut store, &started).await;
    assert_action_recovery_events(&page, &started, &ready, &finished);
    store.shutdown().await.unwrap();

    let mut reopened = MySqlProjectStore::connect(options, Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    assert_eq!(reopened.daemon_state().await.unwrap(), finished);
    assert_eq!(action_recovery_page(&mut reopened, &started).await, page);
    assert_eq!(read_action_recovery_rows(&mut fixture).await, expected);
    assert_second_action_recovery(&mut reopened, &finished, &started, &ready, page).await;
    assert_eq!(read_action_recovery_rows(&mut fixture).await, expected);
    reopened.shutdown().await.unwrap();
}

async fn assert_second_action_recovery(
    reopened: &mut MySqlProjectStore,
    finished: &DaemonStateRow,
    started: &EventEnvelope,
    ready: &EventEnvelope,
    first_page: ReadEventsOutcome,
) {
    let (next, mode, restarted) = reopened
        .enter_daemon_recovery("actions-boot-c", DaemonInstanceId::from_u128(0xf002_0a12))
        .await
        .unwrap();
    assert_eq!(mode, DaemonMode::Ready);
    assert_eq!(next.daemon_epoch, finished.daemon_epoch.next());
    assert_eq!(restarted.sequence, ready.sequence.next());
    let (done, again) = reopened
        .finish_daemon_recovery(restarted.event_id)
        .await
        .unwrap();
    assert_eq!(done.mode, DaemonMode::Ready);
    assert_eq!(again.event_type, "DaemonReady");
    assert_eq!(again.sequence, restarted.sequence.next());
    assert_eq!(again.correlation_id, restarted.event_id);
    assert_eq!(again.causation.kind, EventCausationKind::Event);
    assert_eq!(again.causation.id, restarted.event_id.to_string());
    let ReadEventsOutcome::Events { mut events, .. } = first_page else {
        panic!("expected the original classification journal");
    };
    let cursor = EventCursor::new(ready.stream_id, again.sequence);
    events.extend([restarted, again]);
    assert_eq!(
        action_recovery_page(reopened, started).await,
        ReadEventsOutcome::Events { events, cursor }
    );
}

const INTERRUPTED_ACTIONS: [(u128, &str, u64); 3] = [
    (1, "dispatching", 5),
    (2, "in_flight", 7),
    (3, "cancel_requested", 9),
];

fn recovery_action_id(slot: u128) -> ActionId {
    ActionId::from_u128(0xf002_0a00 + slot)
}

fn recovery_reservation_id(slot: u128) -> ReservationId {
    ReservationId::from_u128(0xf002_0c00 + slot)
}

async fn seed_recovery_actions(fixture: &mut MySqlConnection, previous: &DaemonStateRow) {
    let current = previous.authority_generation;
    let foreign = AuthorityGeneration::from_u128(0xf002_0a20);
    assert_ne!(foreign, current);
    let principal = format!("uid:{}", previous.owner_uid);
    let hash = Sha256Digest::from_bytes(b"fixture-action").as_prefixed_str();
    let interrupted = INTERRUPTED_ACTIONS.map(|(slot, state, rev)| (slot, state, rev, current));
    for (slot, state, revision, authority) in interrupted.into_iter().chain([
        (4, "in_flight", 11, foreign),
        (5, "outcome_unknown", 13, current),
    ]) {
        let inserted = sqlx::query(
            "INSERT INTO actions
             (action_id, origin_kind, control_principal_id, action_type, payload_hash,
              policy_revision, authority_generation, daemon_epoch, fence, state,
              reconcile_strategy, revision, created_at_ms)
             VALUES (?, 'control_plane', ?, 'fixture_observation', ?, 1, ?, ?, 1, ?,
                     'observe_then_decide', ?, ?)",
        )
        .bind(recovery_action_id(slot).to_string())
        .bind(&principal)
        .bind(&hash)
        .bind(authority.to_string())
        .bind(previous.daemon_epoch.as_u64())
        .bind(state)
        .bind(revision)
        .bind(previous.started_at_ms.as_i64())
        .execute(&mut *fixture)
        .await
        .unwrap();
        assert_eq!(inserted.rows_affected(), 1);
    }
}

async fn seed_action_budgets(fixture: &mut MySqlConnection) {
    let global = AccountId::from_u128(0xf002_0b01);
    let provider = AccountId::from_u128(0xf002_0b02);
    for (account, scope, key, spent, reserved) in [
        (global, "global", "global", 80_u64, 880_u64),
        (provider, "provider", "fixture-provider", 30, 840),
    ] {
        let inserted = sqlx::query(
            "INSERT INTO budget_accounts
             (account_id, scope_type, scope_id, currency, limit_micros, spent_micros, reserved_micros, revision)
             VALUES (?, ?, ?, 'USD', 5000, ?, ?, 3)",
        )
        .bind(account.to_string())
        .bind(scope)
        .bind(key)
        .bind(spent)
        .bind(reserved)
        .execute(&mut *fixture)
        .await
        .unwrap();
        assert_eq!(inserted.rows_affected(), 1);
    }
    let hash = Sha256Digest::from_bytes(b"fixture-reservation").as_prefixed_str();
    for (slot, action, account, amount, settled, state) in [
        (1, 1, global, 110_u64, None, "held"),
        (2, 2, global, 220, None, "held"),
        (3, 3, provider, 330, None, "held"),
        (4, 4, provider, 440, None, "held"),
        (5, 5, global, 550, None, "unknown"),
        (6, 1, provider, 40, Some(30_u64), "settled"),
        (7, 2, provider, 70, None, "held"),
    ] {
        let inserted = sqlx::query(
            "INSERT INTO budget_reservations
             (reservation_id, account_id, action_id, reserved_micros, settled_micros, state,
              pricing_version, max_request_hash) VALUES (?, ?, ?, ?, ?, ?, 'fixture-v1', ?)",
        )
        .bind(recovery_reservation_id(slot).to_string())
        .bind(account.to_string())
        .bind(recovery_action_id(action).to_string())
        .bind(amount)
        .bind(settled)
        .bind(state)
        .bind(&hash)
        .execute(&mut *fixture)
        .await
        .unwrap();
        assert_eq!(inserted.rows_affected(), 1);
    }
}

type ActionRecoveryRow = (String, String, u64, u64, String, u64);
type ReservationRecoveryRow = (
    String,
    String,
    String,
    u64,
    Option<u64>,
    String,
    String,
    String,
);
type AccountRecoveryRow = (String, String, String, String, u64, u64, u64, u64);

#[derive(Debug, PartialEq, Eq)]
struct ActionRecoveryRows {
    actions: Vec<ActionRecoveryRow>,
    reservations: Vec<ReservationRecoveryRow>,
    accounts: Vec<AccountRecoveryRow>,
}

async fn read_action_recovery_rows(fixture: &mut MySqlConnection) -> ActionRecoveryRows {
    let actions = sqlx::query_as(
        "SELECT action_id, authority_generation, CAST(daemon_epoch AS UNSIGNED), CAST(fence AS UNSIGNED),
                state, CAST(revision AS UNSIGNED) FROM actions ORDER BY action_id",
    )
    .fetch_all(&mut *fixture)
    .await
    .unwrap();
    let reservations = sqlx::query_as(
        "SELECT reservation_id, action_id, account_id, CAST(reserved_micros AS UNSIGNED),
                CAST(settled_micros AS UNSIGNED), state, pricing_version, max_request_hash
         FROM budget_reservations ORDER BY reservation_id",
    )
    .fetch_all(&mut *fixture)
    .await
    .unwrap();
    let accounts = sqlx::query_as(
        "SELECT account_id, scope_type, scope_id, currency, CAST(limit_micros AS UNSIGNED),
                CAST(spent_micros AS UNSIGNED), CAST(reserved_micros AS UNSIGNED), CAST(revision AS UNSIGNED)
         FROM budget_accounts ORDER BY account_id",
    )
    .fetch_all(fixture)
    .await
    .unwrap();
    ActionRecoveryRows {
        actions,
        reservations,
        accounts,
    }
}

fn expect_classified_action_rows(rows: &mut ActionRecoveryRows) {
    assert_eq!(rows.actions.len(), 5);
    assert_eq!(rows.reservations.len(), 7);
    assert_eq!(rows.accounts.len(), 2);
    for (slot, initial, revision) in INTERRUPTED_ACTIONS {
        let action_id = recovery_action_id(slot).to_string();
        let (_, _, _, _, state, stored_revision) = rows
            .actions
            .iter_mut()
            .find(|(id, ..)| id == &action_id)
            .unwrap();
        assert_eq!(state.as_str(), initial);
        assert_eq!(*stored_revision, revision);
        "outcome_unknown".clone_into(state);
        *stored_revision = revision + 1;
    }
    for (slot, action) in [(1, 1), (2, 2), (3, 3), (7, 2)] {
        let reservation_id = recovery_reservation_id(slot).to_string();
        let (_, reserved_action, _, _, _, state, _, _) = rows
            .reservations
            .iter_mut()
            .find(|(id, ..)| id == &reservation_id)
            .unwrap();
        assert_eq!(
            reserved_action.as_str(),
            recovery_action_id(action).to_string()
        );
        assert_eq!(state.as_str(), "held");
        "unknown".clone_into(state);
    }
}

async fn assert_rejected_ready_preserves_actions(
    store: &mut MySqlProjectStore,
    fixture: &mut MySqlConnection,
    recovering: &DaemonStateRow,
    started: &EventEnvelope,
    before: &ActionRecoveryRows,
) {
    sqlx::raw_sql(
        "CREATE TRIGGER f002_reject_ready BEFORE INSERT ON events FOR EACH ROW
         BEGIN IF NEW.event_type = 'DaemonReady' THEN
             SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'f002 ready fixture refusal';
         END IF; END",
    )
    .execute(&mut *fixture)
    .await
    .unwrap();
    let refused = store.finish_daemon_recovery(started.event_id).await;
    sqlx::raw_sql("DROP TRIGGER f002_reject_ready")
        .execute(&mut *fixture)
        .await
        .unwrap();
    assert!(matches!(refused, Err(StoreError::StorageUnavailable(_))));
    assert_eq!(store.daemon_state().await.unwrap(), *recovering);
    assert_eq!(read_action_recovery_rows(fixture).await, *before);
    assert_eq!(
        action_recovery_page(store, started).await,
        ReadEventsOutcome::Events {
            events: Vec::new(),
            cursor: EventCursor::new(started.stream_id, started.sequence),
        }
    );
}

async fn action_recovery_page(
    store: &mut MySqlProjectStore,
    after: &EventEnvelope,
) -> ReadEventsOutcome {
    store
        .read_events(after.stream_id, after.sequence, 8, None)
        .await
        .unwrap()
}

fn assert_action_recovery_events(
    page: &ReadEventsOutcome,
    started: &EventEnvelope,
    ready: &EventEnvelope,
    finished: &DaemonStateRow,
) {
    let ReadEventsOutcome::Events { events, cursor } = page else {
        panic!("expected a replay of the action classification");
    };
    let [first, second, third, last] = events.as_slice() else {
        panic!("expected three classified actions followed by DaemonReady");
    };
    assert_eq!(last, ready);
    assert_eq!(ready.event_type, "DaemonReady");
    assert_eq!(ready.aggregate_id, finished.authority_generation.as_uuid());
    assert_eq!(ready.aggregate_revision, finished.revision);
    assert_eq!(*cursor, EventCursor::new(started.stream_id, ready.sequence));
    let mut sequence = started.sequence;
    let actor = format!("uid:{}", finished.owner_uid);
    for event in events {
        sequence = sequence.next();
        assert_eq!(event.sequence, sequence);
        assert_eq!(event.stream_id, started.stream_id);
        assert_eq!(event.correlation_id, started.event_id);
        assert_eq!(event.causation.kind, EventCausationKind::Event);
        assert_eq!(event.causation.id, started.event_id.to_string());
        assert_eq!(event.actor_ref, actor);
        assert_eq!(event.project_id, None);
        assert_eq!(event.command_id, None);
    }
    let mut required: BTreeMap<_, _> = INTERRUPTED_ACTIONS
        .map(|(slot, _, rev)| (recovery_action_id(slot).as_uuid(), Revision::new(rev + 1)))
        .into_iter()
        .collect();
    for event in [first, second, third] {
        assert_eq!(event.event_type, "ActionOutcomeUnknown");
        assert_eq!(
            required.remove(&event.aggregate_id),
            Some(event.aggregate_revision)
        );
        assert_eq!(event.sensitivity, Sensitivity::Project);
        assert_eq!(
            event.payload,
            serde_json::Map::from_iter([
                (
                    "action_id".into(),
                    Value::from(event.aggregate_id.to_string())
                ),
                (
                    "reason".into(),
                    Value::from("daemon_recovery_classification")
                ),
            ])
        );
        assert_eq!(
            event.payload_hash,
            unleash_protocol::canonical_sha256(&event.payload).unwrap()
        );
    }
    assert!(required.is_empty());
}

/// T-F002-001 / AC-F002-001 / REQ-PERSIST-001.
#[tokio::test]
#[ignore = "requires a disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_v4_lease_migration_resumes_after_committed_ddl() {
    const V4_DIGEST: &str =
        "sha256:4d8e1a3a0dd0d9cf46b9351be723c66a672c49682905c56ae0c2422d671be355";
    const V4_DDL: &str = include_str!("../src/mysql/schema.sql");
    let options = fixture_options();
    let mut fixture = MySqlConnection::connect_with(&options)
        .await
        .unwrap_or_else(|_| panic!("failed to connect to the migration fixture"));
    assert_eq!(
        unleash_domain::Sha256Digest::from_bytes(V4_DDL.as_bytes()).as_prefixed_str(),
        V4_DIGEST
    );
    sqlx::raw_sql(V4_DDL).execute(&mut fixture).await.unwrap();
    sqlx::query(
        "INSERT INTO mysql_project_ledger VALUES
         (1, 4, ?, UUID(), UUID(), 11, 0, 702, 1, UUID(), 'fixture-v4-boot', 'ready', 0, 1700000000000)",
    )
    .bind(V4_DIGEST)
    .execute(&mut fixture)
    .await
    .unwrap();
    sqlx::raw_sql(
        "INSERT INTO principals VALUES ('legacy-worker', 'service', 'legacy-actor', 'inactive', 1700000000001)",
    )
    .execute(&mut fixture)
    .await
    .unwrap();
    let legacy = seed_v4_recovery_event(&mut fixture).await;
    let before = read_v4_lease_fixture(&mut fixture).await;

    // Resume the durable cut just after journal creation. Refuse the first progress
    // update so the first InnoDB table exists while the ledger still advertises V4.
    let migration = include_str!("../src/mysql/v5_recovery_leases.sql");
    let journal_ddl = migration.split(';').next().unwrap();
    sqlx::raw_sql(journal_ddl)
        .execute(&mut fixture)
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE TRIGGER f002_refuse_progress BEFORE UPDATE ON mysql_schema_migrations
         FOR EACH ROW SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'fixture paused migration'",
    )
    .execute(&mut fixture)
    .await
    .unwrap();
    let partial = MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver)).await;
    assert!(matches!(
        partial,
        Err(StoreError::MigrationInterrupted { version: 5, .. })
    ));
    assert_eq!(read_v4_lease_fixture(&mut fixture).await, before);
    assert_first_ddl_committed_before_progress(&mut fixture).await;
    sqlx::raw_sql("DROP TRIGGER f002_refuse_progress")
        .execute(&mut fixture)
        .await
        .unwrap();

    sqlx::raw_sql("ALTER TABLE resource_fences MODIFY last_fence BIGINT NOT NULL")
        .execute(&mut fixture)
        .await
        .unwrap();
    let divergent =
        MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver)).await;
    assert!(matches!(
        divergent,
        Err(StoreError::MigrationInterrupted { version: 5, .. })
    ));
    assert_eq!(read_v4_lease_fixture(&mut fixture).await, before);
    sqlx::raw_sql("ALTER TABLE resource_fences MODIFY last_fence BIGINT UNSIGNED NOT NULL")
        .execute(&mut fixture)
        .await
        .unwrap();

    assert_functional_index_refused(&mut fixture, &options).await;
    assert_eq!(read_v4_lease_fixture(&mut fixture).await, before);
    assert_v4_history_survives_v6(&mut fixture, options, &before, legacy).await;
}

async fn assert_v4_history_survives_v6(
    fixture: &mut MySqlConnection,
    options: MySqlConnectOptions,
    before: &(i64, String, u64, RetainedV4Daemon, FixturePrincipalRow),
    legacy: EventEnvelope,
) {
    let v5_ddl = concat!(
        include_str!("../src/mysql/schema.sql"),
        include_str!("../src/mysql/v5_recovery_leases.sql")
    );
    let v5_digest = Sha256Digest::from_bytes(v5_ddl.as_bytes()).as_prefixed_str();
    let v6_ddl = include_str!("../src/mysql/v6_recovery_actions.sql");
    let v6_digest =
        Sha256Digest::from_bytes(format!("{v5_ddl}{v6_ddl}").as_bytes()).as_prefixed_str();
    assert_v6_event_ddl_cut(fixture, &options, &v5_digest, &v6_digest).await;
    let (version, digest, epoch, retained, principal) = read_v4_lease_fixture(fixture).await;
    assert_eq!((version, digest, epoch), (5, v5_digest.clone(), 11));
    assert_eq!(retained, before.3);
    assert_eq!(principal, before.4);
    let history: (String, String, u8) = sqlx::query_as(
        "SELECT source_digest, target_digest, completed_steps FROM mysql_schema_migrations WHERE version = 5",
    )
    .fetch_one(&mut *fixture)
    .await
    .unwrap();
    assert_eq!(history, (before.1.clone(), v5_digest.clone(), 2));
    let mut migrated = MySqlProjectStore::connect(options, Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    assert_eq!(migrated.daemon_state().await.unwrap().schema_version, 6);
    let (version, digest, epoch, retained, principal) = read_v4_lease_fixture(fixture).await;
    assert_eq!((version, digest, epoch), (6, v6_digest.clone(), 12));
    assert_eq!(retained, before.3);
    assert_eq!(principal, before.4);
    assert_eq!(read_v6_history(fixture).await, (v5_digest, v6_digest, 4));
    assert_v6_legacy_event(&mut migrated, fixture, legacy).await;
    migrated.shutdown().await.unwrap();
}

async fn seed_v4_recovery_event(fixture: &mut MySqlConnection) -> EventEnvelope {
    let (authority, stream, _, uid, epoch, instance, _, _, _, at) =
        read_v4_lease_fixture(fixture).await.3;
    let id = uuid::Uuid::from_u128(0xf002_0d01);
    let timestamp = chrono::DateTime::from_timestamp_millis(at).unwrap();
    let payload = serde_json::Map::from_iter([
        ("previous_mode".into(), Value::from("ready")),
        ("daemon_epoch".into(), Value::from(epoch)),
        ("daemon_instance_id".into(), Value::from(instance.clone())),
    ]);
    let event = EventEnvelope {
        event_id: id,
        stream_id: stream.parse().unwrap(),
        sequence: Sequence::new(1),
        event_type: "DaemonRecoveryStarted".into(),
        schema_version: 1,
        occurred_at: timestamp,
        recorded_at: timestamp,
        project_id: None,
        aggregate_id: authority.parse().unwrap(),
        aggregate_revision: Revision::new(1),
        actor_ref: format!("uid:{uid}"),
        correlation_id: id,
        causation: EventCausation {
            kind: EventCausationKind::External,
            id: instance.clone(),
        },
        command_id: None,
        payload_hash: unleash_protocol::canonical_sha256(&payload).unwrap(),
        payload,
        sensitivity: Sensitivity::Public,
    };
    sqlx::query(
        "INSERT INTO events (stream_id, sequence_number, event_id, event_type, causation_instance_id,
         recorded_at_ms, envelope_json) VALUES (?, 1, ?, 'DaemonRecoveryStarted', ?, ?, ?)",
    )
    .bind(stream)
    .bind(id.to_string())
    .bind(instance)
    .bind(at)
    .bind(serde_json::to_string(&event).unwrap())
    .execute(&mut *fixture)
    .await
    .unwrap();
    sqlx::query("UPDATE mysql_project_ledger SET last_sequence = 1, daemon_revision = 1, daemon_mode = 'recovering'")
        .execute(fixture)
        .await
        .unwrap();
    event
}

async fn assert_v6_legacy_event(
    store: &mut MySqlProjectStore,
    fixture: &mut MySqlConnection,
    legacy: EventEnvelope,
) {
    let (_, ready) = store.finish_daemon_recovery(legacy.event_id).await.unwrap();
    assert_eq!(
        store
            .read_events(legacy.stream_id, Sequence::new(0), 3, None)
            .await
            .unwrap(),
        ReadEventsOutcome::Events {
            cursor: EventCursor::new(ready.stream_id, ready.sequence),
            events: vec![legacy, ready.clone()],
        }
    );
    let copy = "INSERT INTO events (stream_id, sequence_number, event_id, event_type,
                causation_event_id, recorded_at_ms, envelope_json)
                SELECT stream_id, sequence_number + 1, ?, ?, ?, recorded_at_ms, envelope_json
                FROM events WHERE event_id = ?";
    let duplicate = sqlx::query(copy)
        .bind(uuid::Uuid::from_u128(0xf002_0d02).to_string())
        .bind("DaemonReady")
        .bind(&ready.causation.id)
        .bind(ready.event_id.to_string())
        .execute(&mut *fixture)
        .await
        .unwrap_err();
    assert!(
        duplicate
            .as_database_error()
            .is_some_and(sqlx::error::DatabaseError::is_unique_violation)
    );
    let wrong_parent = sqlx::query(copy)
        .bind(uuid::Uuid::from_u128(0xf002_0d03).to_string())
        .bind("ActionOutcomeUnknown")
        .bind(ready.event_id.to_string())
        .bind(ready.event_id.to_string())
        .execute(fixture)
        .await
        .unwrap_err();
    assert!(
        wrong_parent
            .as_database_error()
            .is_some_and(sqlx::error::DatabaseError::is_foreign_key_violation)
    );
}

async fn read_v6_history(fixture: &mut MySqlConnection) -> (String, String, u8) {
    sqlx::query_as(
        "SELECT source_digest, target_digest, completed_steps FROM mysql_schema_migrations WHERE version = 6",
    )
    .fetch_one(fixture)
    .await
    .unwrap()
}

async fn assert_v6_event_ddl_cut(
    fixture: &mut MySqlConnection,
    options: &MySqlConnectOptions,
    source: &str,
    target: &str,
) {
    sqlx::raw_sql(
        "CREATE TRIGGER f002_pause_event_ddl BEFORE UPDATE ON mysql_schema_migrations FOR EACH ROW
         BEGIN IF NEW.version = 6 AND NEW.completed_steps = 4 THEN
             SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'fixture paused after event DDL';
         END IF; END",
    )
    .execute(&mut *fixture)
    .await
    .unwrap();
    let refused = MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver)).await;
    assert!(matches!(
        refused,
        Err(StoreError::MigrationInterrupted { version: 6, detail })
            if detail == "enregistrement de l'étape V6"
    ));
    let progress = (source.to_owned(), target.to_owned(), 3);
    assert_eq!(read_v6_history(fixture).await, progress);
    let slot: String = sqlx::query_scalar(
        "SELECT EXTRA FROM information_schema.COLUMNS
         WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'events' AND COLUMN_NAME = 'ready_slot'",
    )
    .fetch_one(&mut *fixture)
    .await
    .unwrap();
    assert_eq!(slot, "STORED GENERATED");
    sqlx::raw_sql("DROP TRIGGER f002_pause_event_ddl")
        .execute(&mut *fixture)
        .await
        .unwrap();
    sqlx::raw_sql("ALTER TABLE budget_accounts DROP INDEX budget_scope")
        .execute(&mut *fixture)
        .await
        .unwrap();
    let refused = MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver)).await;
    assert!(matches!(
        refused,
        Err(StoreError::MigrationInterrupted { version: 6, detail })
            if detail == "structure de budget_accounts divergente (index)"
    ));
    assert_eq!(read_v6_history(fixture).await, progress);
    sqlx::raw_sql(
        "ALTER TABLE budget_accounts ADD UNIQUE KEY budget_scope (scope_type, scope_digest, currency_digest)",
    )
    .execute(fixture)
    .await
    .unwrap();
}

async fn assert_first_ddl_committed_before_progress(fixture: &mut MySqlConnection) {
    let progress: u8 =
        sqlx::query_scalar("SELECT completed_steps FROM mysql_schema_migrations WHERE version = 5")
            .fetch_one(&mut *fixture)
            .await
            .unwrap();
    assert_eq!(progress, 0);
    let physical: Vec<String> = sqlx::query_scalar(
        "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE()
         AND TABLE_NAME IN ('resource_fences', 'resource_leases') ORDER BY TABLE_NAME",
    )
    .fetch_all(fixture)
    .await
    .unwrap();
    assert_eq!(physical, ["resource_fences"]);
}

async fn assert_functional_index_refused(
    fixture: &mut MySqlConnection,
    options: &MySqlConnectOptions,
) {
    // MySQL represents a functional index part with a NULL COLUMN_NAME.
    sqlx::raw_sql(
        "ALTER TABLE resource_fences DROP INDEX fence_identity,
         ADD UNIQUE INDEX fence_identity (authority_generation, kind_digest, key_digest, (last_fence + 1))",
    )
    .execute(&mut *fixture)
    .await
    .unwrap();
    let extra_part =
        MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver)).await;
    assert!(matches!(
        extra_part,
        Err(StoreError::MigrationInterrupted { version: 5, detail })
            if detail == "structure de resource_fences divergente (index)"
    ));
    sqlx::raw_sql(
        "ALTER TABLE resource_fences DROP INDEX fence_identity,
         ADD UNIQUE INDEX fence_identity (authority_generation, kind_digest, key_digest)",
    )
    .execute(fixture)
    .await
    .unwrap();
}

type RetainedV4Daemon = (
    String,
    String,
    u64,
    u32,
    u64,
    String,
    String,
    String,
    u64,
    i64,
);

async fn read_v4_lease_fixture(
    fixture: &mut MySqlConnection,
) -> (i64, String, u64, RetainedV4Daemon, FixturePrincipalRow) {
    let (version, digest, epoch) = sqlx::query_as(
        "SELECT schema_version, schema_digest, writer_epoch FROM mysql_project_ledger WHERE singleton = 1",
    )
    .fetch_one(&mut *fixture)
    .await
    .unwrap();
    let daemon = sqlx::query_as(
        "SELECT authority_generation, stream_id, last_sequence, owner_uid, daemon_epoch, daemon_instance_id,
                boot_identity, daemon_mode, daemon_revision, daemon_started_at_ms
         FROM mysql_project_ledger WHERE singleton = 1",
    )
    .fetch_one(&mut *fixture)
    .await
    .unwrap();
    let principal = sqlx::query_as(
        "SELECT principal_id, principal_kind, actor_id, state, created_at_ms FROM principals WHERE principal_id = 'legacy-worker'",
    )
    .fetch_one(fixture)
    .await
    .unwrap();
    (version, digest, epoch, daemon, principal)
}

async fn seed_recovery_leases(observer: &mut MySqlConnection, previous: &DaemonStateRow) {
    const TTL_MS: i64 = 86_400_000;
    let current = previous.authority_generation;
    let foreign = AuthorityGeneration::from_u128(0xf002_0920);
    let expiry = previous.started_at_ms.as_i64().checked_add(TTL_MS).unwrap();
    assert_ne!(current, foreign);
    for (id, authority, key, state, fence, last_fence) in [
        (0xf002_0921, current, "shared", "held", 7_u64, 7_u64),
        (0xf002_0922, current, "released", "released", 13, 17),
        (0xf002_0923, foreign, "shared", "held", 29, 29),
    ] {
        let inserted = sqlx::query(
            "INSERT INTO resource_fences (authority_generation, resource_kind, resource_key, last_fence)
             VALUES (?, 'worktree', ?, ?)",
        )
        .bind(authority.to_string())
        .bind(key)
        .bind(last_fence)
        .execute(&mut *observer)
        .await
        .unwrap_or_else(|_| panic!("failed to seed a durable resource fence"));
        assert_eq!(inserted.rows_affected(), 1);
        let inserted = sqlx::query(
            "INSERT INTO resource_leases
             (lease_id, authority_generation, resource_kind, resource_key, owner_type, owner_id,
              daemon_epoch, fence, boot_identity, ttl_ms, last_heartbeat_seq, expires_at_ms, state)
             VALUES (?, ?, 'worktree', ?, 'worker', ?, ?, ?, ?, ?, 2, ?, ?)",
        )
        .bind(LeaseId::from_u128(id).to_string())
        .bind(authority.to_string())
        .bind(key)
        .bind(format!("worker-{fence}"))
        .bind(previous.daemon_epoch.as_u64())
        .bind(fence)
        .bind(&previous.boot_identity)
        .bind(TTL_MS)
        .bind(expiry)
        .bind(state)
        .execute(&mut *observer)
        .await
        .unwrap_or_else(|_| panic!("failed to seed a durable resource lease"));
        assert_eq!(inserted.rows_affected(), 1);
    }
}

type LeaseMetadata = (
    String,
    String,
    String,
    String,
    String,
    String,
    u64,
    u64,
    String,
    u64,
    u64,
    i64,
);

#[derive(Debug, PartialEq, Eq)]
struct RecoveryLeaseRows {
    states: Vec<String>,
    leases: Vec<LeaseMetadata>,
    fences: Vec<(String, String, String, u64)>,
}

async fn read_recovery_leases(observer: &mut MySqlConnection) -> RecoveryLeaseRows {
    let states = sqlx::query_scalar("SELECT state FROM resource_leases ORDER BY lease_id")
        .fetch_all(&mut *observer)
        .await
        .unwrap();
    let leases = sqlx::query_as(
        "SELECT lease_id, authority_generation, resource_kind, resource_key, owner_type, owner_id,
                CAST(daemon_epoch AS UNSIGNED), CAST(fence AS UNSIGNED), boot_identity,
                CAST(ttl_ms AS UNSIGNED), CAST(last_heartbeat_seq AS UNSIGNED),
                CAST(expires_at_ms AS SIGNED) FROM resource_leases ORDER BY lease_id",
    )
    .fetch_all(&mut *observer)
    .await
    .unwrap();
    let fences = sqlx::query_as(
        "SELECT authority_generation, resource_kind, resource_key, CAST(last_fence AS UNSIGNED)
         FROM resource_fences ORDER BY authority_generation, resource_kind, resource_key",
    )
    .fetch_all(observer)
    .await
    .unwrap();
    RecoveryLeaseRows {
        states,
        leases,
        fences,
    }
}

/// T-F002-001 / AC-F002-001 / REQ-PERSIST-001.
#[tokio::test]
#[ignore = "requires a disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_daemon_recovery_completion_rejects_stale_start() {
    let mut store = MySqlProjectStore::connect(fixture_options(), Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    let (previous, recovering, started) = record_two_recovery_starts(&mut store).await;
    let stream = started.stream_id;
    let before = ReadEventsOutcome::Events {
        events: vec![previous.clone(), started.clone()],
        cursor: EventCursor::new(stream, started.sequence),
    };
    assert_eq!(
        store
            .read_events(stream, Sequence::new(0), 3, None)
            .await
            .unwrap(),
        before
    );

    assert!(matches!(
        store.finish_daemon_recovery(previous.event_id).await,
        Err(StoreError::StaleFence { .. })
    ));
    assert_eq!(store.daemon_state().await.unwrap(), recovering);
    assert_eq!(
        store
            .read_events(stream, Sequence::new(0), 3, None)
            .await
            .unwrap(),
        before
    );

    let (finished, ready) = store
        .finish_daemon_recovery(started.event_id)
        .await
        .unwrap();
    assert_eq!(
        finished,
        DaemonStateRow {
            mode: DaemonMode::Ready,
            revision: recovering.revision.next(),
            ..recovering
        }
    );
    assert_eq!(ready.event_type, "DaemonReady");
    assert_eq!(ready.sequence, started.sequence.next());
    assert_eq!(ready.correlation_id, started.event_id);
    assert_eq!(ready.causation.kind, EventCausationKind::Event);
    assert_eq!(ready.causation.id, started.event_id.to_string());
    assert_eq!(
        store
            .read_events(stream, started.sequence, 2, None)
            .await
            .unwrap(),
        ReadEventsOutcome::Events {
            cursor: EventCursor::new(stream, ready.sequence),
            events: vec![ready],
        }
    );
    store.shutdown().await.unwrap();
}

/// T-F002-001 / AC-F002-001 / REQ-PERSIST-001.
#[tokio::test]
#[ignore = "requires a disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_read_events_rejects_daemon_ready_with_stale_start() {
    let options = fixture_options();
    let mut store = MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    let (previous, _, started) = record_two_recovery_starts(&mut store).await;
    let (_, mut ready) = store
        .finish_daemon_recovery(started.event_id)
        .await
        .unwrap();
    let stream = started.stream_id;
    assert_eq!(
        store
            .read_events(stream, started.sequence, 1, None)
            .await
            .unwrap(),
        ReadEventsOutcome::Events {
            cursor: EventCursor::new(stream, ready.sequence),
            events: vec![ready.clone()],
        }
    );
    store.shutdown().await.unwrap();

    // The previous Started is a real parent row of the same type and stream, for another entry.
    // Repoint only the causal link in the disposable fixture, preserving the Ready payload.
    ready.correlation_id = previous.event_id;
    ready.causation.id = previous.event_id.to_string();
    let mut fixture = MySqlConnection::connect_with(&options)
        .await
        .unwrap_or_else(|_| panic!("failed to connect to the journal fixture"));
    let repointed = sqlx::query(
        "UPDATE events SET causation_event_id = ?, envelope_json = ?
         WHERE stream_id = ? AND event_id = ? AND causation_event_id = ?",
    )
    .bind(previous.event_id.to_string())
    .bind(serde_json::to_string(&ready).unwrap())
    .bind(stream.to_string())
    .bind(ready.event_id.to_string())
    .bind(started.event_id.to_string())
    .execute(&mut fixture)
    .await
    .unwrap_or_else(|_| panic!("failed to prepare the divergent journal fixture"));
    assert_eq!(repointed.rows_affected(), 1);
    fixture
        .close()
        .await
        .unwrap_or_else(|_| panic!("failed to close the journal fixture"));

    let mut reopened = MySqlProjectStore::connect(options, Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    let result = reopened
        .read_events(stream, started.sequence, 1, None)
        .await;
    assert!(
        matches!(result, Err(StoreError::InvariantViolation(_))),
        "expected a journal invariant error for the divergent parent, got {result:?}"
    );
    reopened.shutdown().await.unwrap();
}

/// T-F002-001 / AC-F002-001 / REQ-PERSIST-001.
#[tokio::test]
#[ignore = "requires a disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_read_events_rejects_recovery_child_with_divergent_parent_time() {
    let options = fixture_options();
    let mut store = MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    let (_, _, started) = store
        .enter_daemon_recovery(
            "fixture-boot-parent-time",
            DaemonInstanceId::from_u128(0xf002_0e01),
        )
        .await
        .unwrap();
    let (_, ready) = store
        .finish_daemon_recovery(started.event_id)
        .await
        .unwrap();
    let stream = started.stream_id;
    assert_eq!(
        store
            .read_events(stream, started.sequence, 1, None)
            .await
            .unwrap(),
        ReadEventsOutcome::Events {
            cursor: EventCursor::new(stream, ready.sequence),
            events: vec![ready],
        }
    );
    store.shutdown().await.unwrap();

    let mut fixture = MySqlConnection::connect_with(&options)
        .await
        .unwrap_or_else(|_| panic!("failed to connect to the journal fixture"));
    let changed = sqlx::query(
        "UPDATE events SET recorded_at_ms = recorded_at_ms + 1
         WHERE stream_id = ? AND event_id = ? AND event_type = 'DaemonRecoveryStarted'
           AND recorded_at_ms = ?",
    )
    .bind(stream.to_string())
    .bind(started.event_id.to_string())
    .bind(started.recorded_at.timestamp_millis())
    .execute(&mut fixture)
    .await
    .unwrap();
    assert_eq!(changed.rows_affected(), 1);
    fixture.close().await.unwrap();

    let mut reopened = MySqlProjectStore::connect(options, Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    let result = reopened
        .read_events(stream, started.sequence, 1, None)
        .await;
    reopened.shutdown().await.unwrap();
    assert!(
        matches!(result, Err(StoreError::InvariantViolation(_))),
        "the child page must reject the divergent parent timestamp, got {result:?}"
    );
}

async fn record_two_recovery_starts(
    store: &mut MySqlProjectStore,
) -> (EventEnvelope, DaemonStateRow, EventEnvelope) {
    let (first, _, previous) = store
        .enter_daemon_recovery(
            "fixture-boot-previous",
            DaemonInstanceId::from_u128(0xf002_0405),
        )
        .await
        .unwrap();
    let (current, previous_mode, started) = store
        .enter_daemon_recovery(
            "fixture-boot-current",
            DaemonInstanceId::from_u128(0xf002_0406),
        )
        .await
        .unwrap();
    assert_eq!(previous_mode, DaemonMode::Recovering);
    assert_eq!(current.daemon_epoch, first.daemon_epoch.next());
    assert_eq!(started.stream_id, previous.stream_id);
    assert_eq!(started.sequence, previous.sequence.next());
    (previous, current, started)
}

fn assert_recovery_started(
    before: &DaemonStateRow,
    recovering: &DaemonStateRow,
    event: &EventEnvelope,
    after: EventCursor,
    instance: DaemonInstanceId,
    boot_identity: &str,
) -> EventCursor {
    assert_eq!(recovering.mode, DaemonMode::Recovering);
    assert_eq!(recovering.daemon_instance_id, instance);
    assert_eq!(recovering.boot_identity, boot_identity);
    assert_eq!(recovering.revision, before.revision.next());
    assert_eq!(recovering.authority_generation, before.authority_generation);
    assert_eq!(recovering.stream_id, after.stream_id);
    assert_eq!(event.event_type, "DaemonRecoveryStarted");
    assert_eq!(event.stream_id, after.stream_id);
    assert_eq!(event.sequence, after.sequence.next());
    assert_eq!(
        event.aggregate_id,
        recovering.authority_generation.as_uuid()
    );
    assert_eq!(event.aggregate_revision, recovering.revision);
    assert_eq!(event.project_id, None);
    assert_eq!(event.command_id, None);
    assert_eq!(event.causation.kind, EventCausationKind::External);
    assert_eq!(event.causation.id, instance.to_string());
    assert_eq!(event.correlation_id, event.event_id);
    assert_eq!(event.sensitivity, Sensitivity::Public);
    assert_eq!(
        event.recorded_at.timestamp_millis(),
        recovering.started_at_ms.as_i64()
    );
    assert_eq!(
        event.payload,
        serde_json::Map::from_iter([
            (
                "daemon_epoch".into(),
                Value::from(recovering.daemon_epoch.as_u64())
            ),
            (
                "daemon_instance_id".into(),
                Value::from(instance.to_string())
            ),
            ("previous_mode".into(), Value::from(before.mode.to_string())),
        ])
    );
    EventCursor::new(event.stream_id, event.sequence)
}

#[tokio::test]
#[ignore = "requires a disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_daemon_recovery_entry_rolls_back_failed_append() {
    let options = fixture_options();
    let mut store = MySqlProjectStore::connect(options.clone(), Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    let before = store.daemon_state().await.unwrap();
    let cursor = EventCursor::new(before.stream_id, Sequence::new(0));
    let instance = DaemonInstanceId::from_u128(0xf002_0403);

    let mut fixture = install_failed_append_trigger(&options).await;
    let refused = store.enter_daemon_recovery("fixture-boot", instance).await;
    remove_failed_append_trigger(&mut fixture).await;

    assert!(matches!(refused, Err(StoreError::StorageUnavailable(_))));
    assert_eq!(store.daemon_state().await.unwrap(), before);
    assert_eq!(
        store
            .read_events(cursor.stream_id, cursor.sequence, 2, None)
            .await
            .unwrap(),
        ReadEventsOutcome::Events {
            events: Vec::new(),
            cursor,
        }
    );
    let (recovering, previous_mode, event) = store
        .enter_daemon_recovery("fixture-boot", instance)
        .await
        .unwrap();
    assert_eq!(previous_mode, before.mode);
    assert_eq!(recovering.daemon_epoch, before.daemon_epoch);
    assert_recovery_started(
        &before,
        &recovering,
        &event,
        cursor,
        instance,
        "fixture-boot",
    );
    store.shutdown().await.unwrap();
}

async fn assert_failed_append_rolls_back(
    store: &mut MySqlProjectStore,
    options: &MySqlConnectOptions,
    lineage: AuthorityGeneration,
    cursor: EventCursor,
) {
    let mut fixture = install_failed_append_trigger(options).await;

    let request = project_request(lineage, 2, "Rollback project");
    let project_id = request.envelope.project_id.unwrap();
    let command_id = request.envelope.command_id;
    let failed = store.commit_command(request.clone()).await;
    let project = store.get_project_snapshot(project_id).await;
    let receipt = store
        .inspect_command_receipt(&request.actor_id, command_id)
        .await;
    let events = store
        .read_events(cursor.stream_id, cursor.sequence, 16, None)
        .await;
    remove_failed_append_trigger(&mut fixture).await;

    assert!(matches!(failed, Err(StoreError::StorageUnavailable(_))));
    assert!(matches!(project, Err(StoreError::NotFound(_))));
    assert!(matches!(receipt, Err(StoreError::NotFound(_))));
    assert_eq!(
        events.unwrap(),
        ReadEventsOutcome::Events {
            events: Vec::new(),
            cursor,
        }
    );
    let CommitOutcome::Committed(receipt) = store.commit_command(request).await.unwrap() else {
        panic!("the same command must commit when the fixture trigger is removed");
    };
    assert_eq!(receipt.new_revision, Revision::new(1));
    assert_eq!(
        receipt.event_cursor,
        EventCursor::new(cursor.stream_id, cursor.sequence.next())
    );
}

async fn install_failed_append_trigger(options: &MySqlConnectOptions) -> MySqlConnection {
    let mut fixture = MySqlConnection::connect_with(options)
        .await
        .unwrap_or_else(|_| panic!("failed to connect to the journal fixture"));
    sqlx::raw_sql(
        "CREATE TRIGGER f002_reject_test_event BEFORE INSERT ON events
         FOR EACH ROW SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'f002 journal fixture refusal'",
    )
    .execute(&mut fixture)
    .await
    .unwrap_or_else(|_| panic!("failed to install the journal fixture trigger"));
    fixture
}

async fn remove_failed_append_trigger(fixture: &mut MySqlConnection) {
    sqlx::raw_sql("DROP TRIGGER f002_reject_test_event")
        .execute(fixture)
        .await
        .unwrap_or_else(|_| panic!("failed to remove the journal fixture trigger"));
}

fn fixture_options() -> MySqlConnectOptions {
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
    options
        .ssl_mode(MySqlSslMode::VerifyIdentity)
        .ssl_ca(PathBuf::from(ca))
}

fn project_request(
    authority_generation: AuthorityGeneration,
    slot: u128,
    name: &str,
) -> CommitCommandRequest {
    let project_id = ProjectId::from_u128(0xf002_0100 + slot);
    let request_id = RequestId::from_u128(0xf002_0300 + slot);
    let payload = [
        ("name".into(), Value::from(name)),
        ("weight".into(), Value::from(1)),
    ]
    .into_iter()
    .collect::<serde_json::Map<_, _>>();
    CommitCommandRequest {
        actor_id: ActorId::new("uid:f002-fixture").unwrap(),
        envelope: CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id,
            command_id: CommandId::from_u128(0xf002_0200 + slot),
            authority_generation,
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
            weight: 1,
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
    }
}
