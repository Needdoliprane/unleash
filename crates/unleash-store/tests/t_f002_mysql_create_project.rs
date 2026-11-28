//! REQ-PERSIST-001 / T-F001-005. `MySQL` 8.4 transaction test on a disposable schema.
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "Fixture setup and test assertions"
)]

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use sqlx::mysql::{MySqlConnectOptions, MySqlSslMode};
use sqlx::{Connection, MySqlConnection};
use unleash_domain::{
    ActorId, AuthorityGeneration, CommandId, ProjectId, RequestId, Revision, Sequence,
};
use unleash_protocol::{
    CommandEnvelope, EventCausation, EventCausationKind, EventCursor, LineageStatus,
    ProtocolVersion, ReceiptState, Sensitivity,
};
use unleash_store::mysql::MySqlProjectStore;
use unleash_store::{
    AggregateKind, CommandMutation, CommitCommandRequest, CommitOutcome, CutpointObserver,
    EventAppendSpec, NoopCutpointObserver, ReadEventsOutcome, ReceiptInspectionOutcome,
    StoreCutpoint, StoreError,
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

async fn assert_failed_append_rolls_back(
    store: &mut MySqlProjectStore,
    options: &MySqlConnectOptions,
    lineage: AuthorityGeneration,
    cursor: EventCursor,
) {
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
    sqlx::raw_sql("DROP TRIGGER f002_reject_test_event")
        .execute(&mut fixture)
        .await
        .unwrap_or_else(|_| panic!("failed to remove the journal fixture trigger"));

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
