// SPDX-License-Identifier: Apache-2.0
//! T-F006-009 / AC-F006-009 / REQ-COMP-009 : publication d'une version au port du Store.

#![expect(
    clippy::unwrap_used,
    reason = "Fixture Store isolée et assertions du contrat de publication"
)]

use std::collections::HashSet;

use serde_json::{Map, Value, json};
use unleash_domain::{
    ActorId, CommandId, DraftId, ProjectId, RequestId, Revision, Sequence, Sha256Digest,
};
use unleash_protocol::workflow_validation::{
    WorkflowCatalogueSnapshotRef, WorkflowValidationBounds, WorkflowValidationProfile,
    WorkflowValidationProjection, WorkflowValidationStatus,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, ErrorCode, EventCausation, ProtocolVersion, ReasonCode,
    ReceiptState, canonicalize_to_vec,
};
use unleash_store::{
    AggregateKind, CallerAuthority, CallerRole, CommandMutation, CommitCommandRequest,
    CommitOutcome, PrepareObjectRequest, ReadEventsOutcome, ReceiptInspectionOutcome, StoreConfig,
    StoreError, UnleashStore,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

const OWNER: &str = "uid:publication-fixture";
const PROJECT: ProjectId = ProjectId::from_u128(0x6601);
const COMMAND: CommandId = CommandId::from_u128(0x6602);
const DRAFT: DraftId = DraftId::from_u128(0x6610);
const REPORT: Uuid = Uuid::from_u128(0x6611);
const WORKFLOW_ID: &str = "workflow.store-publication-fixture";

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
            receipt_state: ReceiptState::Completed,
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
    store.publish_workflow_version(
        envelope,
        CallerAuthority {
            actor_id: ActorId::new(OWNER).unwrap(),
            role: CallerRole::HumanOperator,
        },
        None,
    )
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

fn fixture_command(
    store: &UnleashStore,
    command_id: u128,
    aggregate_id: Uuid,
    expected_revision: Revision,
    command_type: &str,
    payload: Value,
) -> CommandEnvelope {
    let payload: Map<String, Value> = serde_json::from_value(payload).unwrap();
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(command_id),
        command_id: CommandId::from_u128(command_id),
        authority_generation: store.active_authority_generation().unwrap(),
        actor_ref: Some(OWNER.to_owned()),
        project_id: Some(PROJECT),
        aggregate_id,
        expected_revision,
        command_type: command_type.to_owned(),
        payload,
    }
}

fn seed_validated_v1_1_draft(store: &UnleashStore, actor: &ActorId) -> (Vec<u8>, Sha256Digest) {
    let definition = json!({
        "schema_version": WorkflowValidationProfile::V1_1,
        "workflow_id": WORKFLOW_ID,
        "version": 1,
        "name": "Publication Store nominale",
        "description": "Définition v1.1 locale sans dépendances de catalogue",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": 1,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 0
        },
        "body": {
            "id": "stop",
            "kind": "fail",
            "code": "FIXTURE",
            "message": "Fin locale de fixture"
        },
        "completion": { "success_when": { "op": "exists", "path": "/facts/done" } }
    });
    let text = serde_json::to_string_pretty(&definition).unwrap();
    let normalized = canonicalize_to_vec(&definition).unwrap();
    let normalized_digest = Sha256Digest::from_bytes(&normalized);
    let draft_digest = Sha256Digest::from_bytes(text.as_bytes());
    assert_ne!(draft_digest, normalized_digest);

    let create_draft = fixture_command(
        store,
        0x6612,
        DRAFT.as_uuid(),
        Revision::INITIAL,
        "CreateWorkflowDraft",
        json!({ "source": { "kind": "text", "text": text } }),
    );
    let draft_outcome = store
        .commit_command(CommitCommandRequest {
            actor_id: actor.clone(),
            envelope: create_draft,
            target_aggregate: AggregateKind::WorkflowDraft,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::CreateWorkflowDraft {
                draft_id: DRAFT,
                project_id: PROJECT,
                text_utf8: text.into_bytes(),
            },
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        })
        .unwrap();
    assert_eq!(draft_outcome.receipt().new_revision, Revision::new(1));
    record_v1_1_validation(store, actor, draft_digest, (&normalized, normalized_digest));
    (normalized, normalized_digest)
}

fn record_v1_1_validation(
    store: &UnleashStore,
    actor: &ActorId,
    draft_digest: Sha256Digest,
    (normalized, normalized_digest): (&[u8], Sha256Digest),
) {
    let manifest = canonicalize_to_vec(&json!({
        "schema_version": 1,
        "profiles": [WorkflowValidationProfile::V1_1],
    }))
    .unwrap();
    let report = WorkflowValidationProjection {
        schema_version: 1,
        project_id: PROJECT,
        validation_report_id: REPORT,
        draft_id: DRAFT,
        draft_revision: Revision::new(1),
        draft_digest,
        catalogue_snapshot_ref: WorkflowCatalogueSnapshotRef {
            schema_version: 1,
            digest: Sha256Digest::from_bytes(&manifest),
        },
        compiler_version: env!("CARGO_PKG_VERSION").to_owned(),
        workflow_profile: Some(WorkflowValidationProfile::V1_1),
        status: WorkflowValidationStatus::Valid,
        diagnostics: Vec::new(),
        diagnostics_truncated: false,
        bounds: Some(WorkflowValidationBounds {
            activation_upper_bound: 1,
            max_step_activations: 1,
            max_agent_executions: 0,
            max_concurrent_action_executions: 0,
        }),
        required_capabilities: Some(Vec::new()),
        normalized_digest: Some(normalized_digest),
    };
    let prepared = store
        .prepare_object(PrepareObjectRequest {
            object_hash: normalized_digest,
            byte_length: u64::try_from(normalized.len()).unwrap(),
            media_type: "application/json".to_owned(),
            owner_kind: AggregateKind::WorkflowValidationReport.as_str().to_owned(),
            owner_id: REPORT.to_string(),
        })
        .unwrap();
    store
        .write_prepared_object_bytes(&prepared, normalized)
        .unwrap();
    let validate = fixture_command(
        store,
        0x6613,
        REPORT,
        Revision::INITIAL,
        "ValidateWorkflowDraft",
        json!({
            "draft_id": DRAFT,
            "draft_revision": Revision::new(1),
            "catalogue_snapshot_ref": null
        }),
    );
    store
        .record_workflow_validation_with_normalized_object(
            CommitCommandRequest {
                actor_id: actor.clone(),
                envelope: validate,
                target_aggregate: AggregateKind::WorkflowValidationReport,
                operation_id: None,
                receipt_state: ReceiptState::Completed,
                result_ref: Some(format!("workflow-validation:{REPORT}")),
                retention_days_override: None,
                fence_assertion: None,
                mutation: CommandMutation::RecordWorkflowValidation {
                    report: Box::new(report),
                    catalogue_manifest_jcs: manifest,
                },
                events: Vec::new(),
                capacity_reservations: Vec::new(),
                budget_reservations: Vec::new(),
            },
            prepared,
        )
        .unwrap();
}

fn assert_durable_publication(
    store: &UnleashStore,
    version_id: &str,
    normalized_digest: Sha256Digest,
    normalized: &[u8],
) {
    let durable = store
        .read_snapshot(|conn, _| {
            let version_row = conn
                .query_row(
                    "SELECT registry_version_id, schema_version, visibility, content_hash, publication_project_id
                     FROM workflow_versions WHERE workflow_version_id = ?1",
                    [version_id],
                    |row| {
                        Ok((
                            row.get::<_, Option<String>>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, Option<String>>(4)?,
                        ))
                    },
                )
                .map_err(StoreError::from_rusqlite)?;
            let pub_row = conn
                .query_row(
                    "SELECT workflow_id, version, validation_report_id
                     FROM workflow_publication_versions WHERE workflow_version_id = ?1",
                    [version_id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, u32>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    },
                )
                .map_err(StoreError::from_rusqlite)?;
            let ref_state = conn
                .query_row(
                    "SELECT object_hash, state FROM object_references
                     WHERE owner_kind = 'workflow_version' AND owner_id = ?1 AND source_field = 'content_hash'",
                    [version_id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .map_err(StoreError::from_rusqlite)?;
            Ok((version_row, pub_row, ref_state))
        })
        .unwrap();
    assert_eq!(
        durable.0,
        (
            None,
            1,
            "published".to_owned(),
            normalized_digest.to_string(),
            Some(PROJECT.to_string()),
        )
    );
    assert_eq!(durable.1, (WORKFLOW_ID.to_owned(), 1, REPORT.to_string()));
    assert_eq!(
        durable.2,
        (normalized_digest.to_string(), "live".to_owned())
    );
    assert_eq!(
        store.read_verified_object_bytes(normalized_digest).unwrap(),
        normalized
    );
}

fn assert_published_event_and_receipt(
    store: &UnleashStore,
    actor: &ActorId,
    version_uuid: Uuid,
    publish_env: &CommandEnvelope,
    receipt: &unleash_protocol::CommandReceipt,
    normalized_digest: Sha256Digest,
) {
    let ReadEventsOutcome::Events { events, .. } = store
        .read_events(
            receipt.event_cursor.stream_id,
            Sequence::new(receipt.event_cursor.sequence.as_u64().saturating_sub(1)),
            8,
            None,
        )
        .unwrap()
    else {
        unreachable!("l'événement WorkflowVersionPublished doit être lisible");
    };
    let published_ev = events
        .iter()
        .find(|ev| ev.event_type == "WorkflowVersionPublished")
        .unwrap();
    assert_eq!(published_ev.sequence, receipt.event_cursor.sequence);
    assert_eq!(published_ev.aggregate_id, version_uuid);
    assert_eq!(published_ev.project_id, Some(PROJECT));
    assert_eq!(published_ev.command_id, Some(publish_env.command_id));
    assert_eq!(
        published_ev.causation,
        EventCausation::from_command_receipt(receipt.receipt_id)
    );
    assert_eq!(
        published_ev.payload.get("workflow_id"),
        Some(&json!(WORKFLOW_ID))
    );
    assert_eq!(published_ev.payload.get("version"), Some(&json!(1)));
    assert_eq!(
        published_ev.payload.get("normalized_digest"),
        Some(&json!(normalized_digest))
    );

    let inspected = match store
        .inspect_command_receipt(actor, publish_env.command_id)
        .unwrap()
    {
        ReceiptInspectionOutcome::Full(inspection) => Some(inspection.receipt),
        ReceiptInspectionOutcome::Tombstone { .. } => None,
    };
    assert_eq!(inspected.as_ref(), Some(receipt));
}

// T-F006-009 / AC-F006-009 / REQ-COMP-009
#[test]
fn t_f006_009_publishes_validated_workflow_and_rejects_stale_previous_version() {
    let dir = local_test_dir("f006-publication-nominal").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let actor = ActorId::new(OWNER).unwrap();
    store.register_principal(OWNER, "user", OWNER).unwrap();
    let _ = create_project(&store);
    let (normalized, normalized_digest) = seed_validated_v1_1_draft(&store, &actor);

    let caller = CallerAuthority {
        actor_id: actor.clone(),
        role: CallerRole::HumanOperator,
    };
    let projects = HashSet::from([PROJECT]);
    let mut publish_env = fixture_command(
        &store,
        0x6614,
        DRAFT.as_uuid(),
        Revision::new(1),
        "PublishWorkflowVersion",
        json!({
            "draft_id": DRAFT,
            "draft_revision": Revision::new(1),
            "validation_report_id": REPORT,
            "normalized_digest": normalized_digest,
            "workflow_id": WORKFLOW_ID,
            "expected_previous_version": 0
        }),
    );

    let outcome = store
        .publish_workflow_version(publish_env.clone(), caller.clone(), Some(&projects))
        .unwrap();
    let CommitOutcome::Committed(receipt) = outcome else {
        unreachable!("la première publication valide doit être engagée");
    };
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(receipt.command_id, publish_env.command_id);
    assert_eq!(receipt.aggregate_id, DRAFT.as_uuid());
    assert_eq!(receipt.new_revision, Revision::new(1));
    let version_id = receipt
        .result_ref
        .as_deref()
        .and_then(|value| value.strip_prefix("workflow-version:"))
        .unwrap();
    let version_uuid = Uuid::parse_str(version_id).unwrap();

    assert_durable_publication(&store, version_id, normalized_digest, &normalized);
    assert_published_event_and_receipt(
        &store,
        &actor,
        version_uuid,
        &publish_env,
        &receipt,
        normalized_digest,
    );

    publish_env.request_id = RequestId::from_u128(0x6615);
    let replay = store
        .publish_workflow_version(publish_env.clone(), caller.clone(), Some(&projects))
        .unwrap();
    assert_eq!(replay, CommitOutcome::IdempotentReplay(receipt));

    let stale_cmd = CommandId::from_u128(0x6616);
    publish_env.request_id = RequestId::from_u128(0x6616);
    publish_env.command_id = stale_cmd;
    let conflict = store
        .publish_workflow_version(publish_env, caller, Some(&projects))
        .unwrap_err();
    assert_eq!(
        conflict.reason_code(),
        Some(ReasonCode::PublicationConflict)
    );
    assert_eq!(conflict.to_ipc_error().code, ErrorCode::RevisionConflict);
    assert_eq!(publications_and_versions(&store), (1, 1));
    assert!(matches!(
        store.inspect_command_receipt(&actor, stale_cmd),
        Err(StoreError::NotFound(_))
    ));
    store.shutdown().unwrap();
}

// R7-009 / ADR-23 : PublishWorkflowVersion ignore les versions workflow_versions sans index
// de publication et calcule le CAS exclusivement sur workflow_publication_versions.
#[test]
fn t_r7_009_publish_workflow_version_ignores_unindexed_workflow_versions() {
    let dir = local_test_dir("r7-009-no-legacy-history").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let actor = ActorId::new(OWNER).unwrap();
    store.register_principal(OWNER, "user", OWNER).unwrap();
    let _ = create_project(&store);
    let (_normalized, normalized_digest) = seed_validated_v1_1_draft(&store, &actor);

    // Présence de lignes non indexées dans workflow_versions (ex. cibles d'automatisation
    // sans entrée workflow_publication_versions, ou objets absents du CAS).
    store
        .register_workflow_version(
            "wv-auto-replay-same-id",
            "published",
            Sha256Digest::from_bytes(
                b"{\"workflow_id\":\"workflow.store-publication-fixture\",\"version\":1}",
            ),
        )
        .unwrap();
    store
        .register_workflow_version(
            "wv-auto-supervised-same-id",
            "published",
            Sha256Digest::from_bytes(b"unindexed-missing-cas-blob"),
        )
        .unwrap();

    let caller = CallerAuthority {
        actor_id: actor,
        role: CallerRole::HumanOperator,
    };
    let projects = HashSet::from([PROJECT]);
    let publish_env = fixture_command(
        &store,
        0x6690,
        DRAFT.as_uuid(),
        Revision::new(1),
        "PublishWorkflowVersion",
        json!({
            "draft_id": DRAFT,
            "draft_revision": Revision::new(1),
            "validation_report_id": REPORT,
            "normalized_digest": normalized_digest,
            "workflow_id": WORKFLOW_ID,
            "expected_previous_version": 0
        }),
    );

    let outcome = store
        .publish_workflow_version(publish_env, caller.clone(), Some(&projects))
        .expect("PublishWorkflowVersion doit ignorer les lignes non indexées (ADR-23)");
    let receipt = outcome.receipt();
    let version_id = receipt
        .result_ref
        .as_deref()
        .and_then(|v| v.strip_prefix("workflow-version:"))
        .unwrap();

    let indexed_ver: u32 = store
        .read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT version FROM workflow_publication_versions WHERE workflow_version_id = ?1",
                [version_id],
                |r| r.get(0),
            )
            .map_err(StoreError::from_rusqlite)
        })
        .unwrap();
    assert_eq!(indexed_ver, 1);

    // Vérifier qu'une tentative avec un mauvais expected_previous_version échoue toujours en CAS.
    let stale_env = fixture_command(
        &store,
        0x6691,
        DRAFT.as_uuid(),
        Revision::new(1),
        "PublishWorkflowVersion",
        json!({
            "draft_id": DRAFT,
            "draft_revision": Revision::new(1),
            "validation_report_id": REPORT,
            "normalized_digest": normalized_digest,
            "workflow_id": WORKFLOW_ID,
            "expected_previous_version": 0
        }),
    );
    let conflict = store
        .publish_workflow_version(stale_env, caller, Some(&projects))
        .unwrap_err();
    assert_eq!(
        conflict.reason_code(),
        Some(ReasonCode::PublicationConflict)
    );
    store.shutdown().unwrap();
}
