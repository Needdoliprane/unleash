//! T-F006-009 / AC-F006-009 / REQ-COMP-009 : publication d'une version au port du Store.

#![expect(
    clippy::unwrap_used,
    reason = "Fixture Store isolée et assertions du contrat de publication"
)]

use serde_json::Map;
use unleash_domain::{ActorId, CommandId, ProjectId, RequestId, Revision};
use unleash_protocol::{CommandEnvelope, CommandReceipt, ErrorCode, ProtocolVersion, ReceiptState};
use unleash_store::{
    AggregateKind, CommandMutation, CommitCommandRequest, CommitOutcome, ReceiptInspectionOutcome,
    StoreConfig, StoreError, UnleashStore,
};
use unleash_testkit::local_test_dir;

const OWNER: &str = "uid:publication-fixture";
const PROJECT: ProjectId = ProjectId::from_u128(0x6601);
const COMMAND: CommandId = CommandId::from_u128(0x6602);

fn create_project(store: &UnleashStore) -> CommandReceipt {
    let outcome = store
        .commit_command(CommitCommandRequest {
            actor_id: ActorId::new(OWNER).unwrap(),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(0x6603),
                command_id: COMMAND,
                authority_generation: store.active_authority_generation().unwrap(),
                actor_ref: None,
                project_id: Some(PROJECT),
                aggregate_id: PROJECT.as_uuid(),
                expected_revision: Revision::INITIAL,
                command_type: "CreateProject".to_owned(),
                payload: Map::new(),
            },
            target_aggregate: AggregateKind::Project,
            operation_id: None,
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::CreateProject {
                project_id: PROJECT,
                name: "publication fixture".to_owned(),
                weight: 1,
            },
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        })
        .unwrap();
    let receipt = outcome.receipt().clone();
    assert!(matches!(outcome, CommitOutcome::Committed(_)));
    receipt
}

/// Soumet la commande de publication de l'exemple du dossier, sur la clé donnée.
fn publish(
    store: &UnleashStore,
    request: u128,
    command: CommandId,
) -> Result<CommitOutcome, StoreError> {
    let mut envelope: CommandEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-publish-workflow-version.json"
    ))
    .unwrap();
    envelope.request_id = RequestId::from_u128(request);
    envelope.command_id = command;
    envelope.authority_generation = store.active_authority_generation()?;
    envelope.project_id = Some(PROJECT);
    store.commit_command(CommitCommandRequest {
        actor_id: ActorId::new(OWNER).unwrap(),
        envelope,
        target_aggregate: AggregateKind::WorkflowVersion,
        operation_id: None,
        receipt_state: ReceiptState::Accepted,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::PublishWorkflowVersion,
        events: Vec::new(),
        capacity_reservations: Vec::new(),
        budget_reservations: Vec::new(),
    })
}

/// Reçus de publication et versions de workflow retenues.
fn publications_and_versions(store: &UnleashStore) -> (i64, i64) {
    store
        .read_snapshot(|conn, _| {
            let receipts = conn
                .query_row(
                    "SELECT COUNT(*) FROM command_receipts
                     WHERE command_type='PublishWorkflowVersion'",
                    [],
                    |row| row.get(0),
                )
                .map_err(StoreError::from_rusqlite)?;
            let versions = conn
                .query_row("SELECT COUNT(*) FROM workflow_versions", [], |row| {
                    row.get(0)
                })
                .map_err(StoreError::from_rusqlite)?;
            Ok((receipts, versions))
        })
        .unwrap()
}

// T-F006-009 / AC-F006-009 / REQ-COMP-009
#[test]
fn t_f006_009_publication_conflicts_on_a_reused_key_and_engages_nothing_without_a_report() {
    let dir = local_test_dir("f006-publication").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let actor = ActorId::new(OWNER).unwrap();
    let original = create_project(&store);
    let before = publications_and_versions(&store);

    // Une autre intention sur la même clé est un conflit, décidé avant toute application.
    let conflict = publish(&store, 0x6604, COMMAND).unwrap_err();
    assert_eq!(conflict.error_code(), ErrorCode::IdempotencyConflict);
    assert_eq!(conflict.to_ipc_error().command_id, Some(COMMAND));
    let receipt = match store.inspect_command_receipt(&actor, COMMAND).unwrap() {
        ReceiptInspectionOutcome::Full(inspection) => Some(inspection.receipt),
        ReceiptInspectionOutcome::Tombstone { .. } => None,
    };
    assert_eq!(receipt, Some(original));

    // Sans rapport de validation retenu, une publication fraîche n'engage ni version ni reçu.
    let fresh = CommandId::from_u128(0x6605);
    let refused = publish(&store, 0x6606, fresh).unwrap_err();
    assert_eq!(refused.error_code(), ErrorCode::NotFoundOrHidden);
    assert_eq!(publications_and_versions(&store), before);
    store.shutdown().unwrap();
}
