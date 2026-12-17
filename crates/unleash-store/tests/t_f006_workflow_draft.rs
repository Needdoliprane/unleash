// SPDX-License-Identifier: Apache-2.0
//! T-F006-010 / AC-F006-010 / REQ-COMP-010 : brouillon manuel au port du Store.

#![expect(
    clippy::unwrap_used,
    reason = "Fixture Store isolée et assertions du contrat de brouillon"
)]

#[path = "support/workflow_run.rs"]
mod workflow_run;

use std::collections::HashSet;
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use serde_json::{Map, Value, json};
use unleash_domain::{
    ActorId, AgentLevel, CommandId, DraftId, ProjectId, RequestId, Revision, Sha256Digest,
};
use unleash_protocol::{
    CommandEnvelope, CreateRunSource, ErrorCode, EventCausation, EventCausationKind,
    ProtocolVersion, ReasonCode, ReceiptState, Sensitivity, WorkflowDraftProjection,
    WorkflowValidationProjection, canonicalize_to_vec,
    workflow_validation::{
        WorkflowCatalogueSnapshotRef, WorkflowDiagnosticSeverity, WorkflowValidationDiagnostic,
        WorkflowValidationStatus,
    },
};
use unleash_store::{
    AggregateKind, CallerAuthority, CommandMutation, CommitCommandRequest, CommitOutcome,
    CutpointObserver, EventAppendSpec, PrepareObjectRequest, PreparedObjectHandle,
    ReadEventsOutcome, ReceiptInspectionOutcome, StoreConfig, StoreCutpoint, StoreError,
    UnleashStore, WriteCriticality,
};
use unleash_testkit::local_test_dir;

/// Texte retenu tel quel : fins de ligne CRLF, caractère non ASCII et clé dupliquée.
const TEXT: &str = "{\r\n  \"nom\": \"été\",\r\n  \"nom\": \"deux\"\r\n}\r\n";
/// Empreinte indépendante des octets UTF-8 de `TEXT`.
const TEXT_HASH: &str = "sha256:14d14d88e93a53254026a0c0adfaf3db12ef7cb681b1b6c8711b4316755b21e6";
const OTHER_TEXT: &str = "{\"nom\": \"autre\"}";
const SECOND_TEXT: &str = "{\"nom\": \"second\"}";
const OWNER: &str = "uid:draft-fixture";
const PROJECT: ProjectId = ProjectId::from_u128(0x6610);
const OTHER_PROJECT: ProjectId = ProjectId::from_u128(0x6611);
const ABSENT_PROJECT: ProjectId = ProjectId::from_u128(0x6612);
const DRAFT: DraftId = DraftId::from_u128(0x6641);
const OTHER_DRAFT: DraftId = DraftId::from_u128(0x6642);

fn commit_envelope(
    store: &UnleashStore,
    command: u128,
    verb: &str,
    project: ProjectId,
    aggregate: uuid::Uuid,
    expected: Revision,
    payload: Map<String, Value>,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(command),
        command_id: CommandId::from_u128(command),
        authority_generation: store.active_authority_generation().unwrap(),
        actor_ref: None,
        project_id: Some(project),
        aggregate_id: aggregate,
        expected_revision: expected,
        command_type: verb.to_owned(),
        payload,
    }
}

fn create_project(store: &UnleashStore, project: ProjectId, command: u128) {
    let outcome = store
        .commit_command(CommitCommandRequest {
            actor_id: ActorId::new(OWNER).unwrap(),
            envelope: commit_envelope(
                store,
                command,
                "CreateProject",
                project,
                project.as_uuid(),
                Revision::INITIAL,
                Map::new(),
            ),
            target_aggregate: AggregateKind::Project,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::CreateProject {
                project_id: project,
                name: "draft fixture".to_owned(),
                weight: 1,
            },
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        })
        .unwrap();
    assert!(matches!(outcome, CommitOutcome::Committed(_)));
}

/// Soumet la création d'un brouillon de texte ; le texte voyage dans l'enveloppe, comme sur le
/// fil, donc il entre dans le digest de la commande.
fn retain_draft(
    store: &UnleashStore,
    draft: DraftId,
    project: ProjectId,
    expected: Revision,
    command: u128,
    text: &str,
) -> Result<CommitOutcome, StoreError> {
    store.commit_command(draft_request(
        store, draft, project, expected, command, text,
    ))
}

fn draft_request(
    store: &UnleashStore,
    draft: DraftId,
    project: ProjectId,
    expected: Revision,
    command: u128,
    text: &str,
) -> CommitCommandRequest {
    let aggregate = draft.as_uuid();
    let payload: Map<String, Value> = serde_json::from_value(json!({
        "source": {"kind": "text", "text": text}
    }))
    .unwrap();
    CommitCommandRequest {
        actor_id: ActorId::new(OWNER).unwrap(),
        envelope: commit_envelope(
            store,
            command,
            "CreateWorkflowDraft",
            project,
            aggregate,
            expected,
            payload,
        ),
        target_aggregate: AggregateKind::WorkflowDraft,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::CreateWorkflowDraft {
            draft_id: draft,
            project_id: project,
            text_utf8: text.as_bytes().to_vec(),
        },
        events: Vec::new(),
        capacity_reservations: Vec::new(),
        budget_reservations: Vec::new(),
    }
}

/// Ouvre un Store qui détient deux projets.
fn seeded(path: &Path) -> UnleashStore {
    seeded_with_config(StoreConfig::new(path))
}

fn seeded_with_config(config: StoreConfig) -> UnleashStore {
    let store = UnleashStore::open(config).unwrap();
    create_project(&store, PROJECT, 0x6620);
    create_project(&store, OTHER_PROJECT, 0x6621);
    store
}

fn retained() -> WorkflowDraftProjection {
    WorkflowDraftProjection {
        project_id: PROJECT,
        draft_id: DRAFT,
        revision: Revision::new(1),
        text: TEXT.to_owned(),
        text_hash: Sha256Digest::from_bytes(TEXT.as_bytes()),
    }
}

fn assert_mismatched_mutation_is_rejected(name: &str, mutation: CommandMutation) {
    let dir = local_test_dir(name).unwrap();
    let store = seeded(dir.path());
    let request = draft_request(&store, DRAFT, PROJECT, Revision::INITIAL, 0x6650, TEXT);
    let mut inconsistent = request.clone();
    inconsistent.mutation = mutation;

    let error = store.commit_command(inconsistent).unwrap_err();
    assert_eq!(error.error_code(), ErrorCode::InvalidArgument);

    for project in [PROJECT, OTHER_PROJECT] {
        for draft in [DRAFT, OTHER_DRAFT] {
            let error = store
                .get_workflow_draft_snapshot(draft, project, None)
                .unwrap_err();
            assert_eq!(error.error_code(), ErrorCode::NotFoundOrHidden);
        }
    }
    let missing_receipt = store
        .inspect_command_receipt(&request.actor_id, request.envelope.command_id)
        .unwrap_err();
    assert_eq!(missing_receipt.error_code(), ErrorCode::NotFoundOrHidden);

    // Le refus n'a pas consommé la clé : la commande exacte reste engageable.
    let outcome = store.commit_command(request.clone()).unwrap();
    assert!(matches!(outcome, CommitOutcome::Committed(_)));
    let receipt = outcome.receipt().clone();
    assert_eq!(receipt.aggregate_id, DRAFT.as_uuid());
    assert_eq!(receipt.new_revision, Revision::new(1));
    assert_eq!(
        store
            .get_workflow_draft_snapshot(DRAFT, PROJECT, None)
            .unwrap()
            .value,
        retained()
    );
    assert_eq!(
        store.commit_command(request).unwrap(),
        CommitOutcome::IdempotentReplay(receipt)
    );
    store.shutdown().unwrap();
}

// T-F006-010 / AC-F006-010 / REQ-COMP-010
#[test]
fn t_f006_010_rejects_mutation_with_a_different_project() {
    assert_mismatched_mutation_is_rejected(
        "f006-draft-mismatched-project",
        CommandMutation::CreateWorkflowDraft {
            draft_id: DRAFT,
            project_id: OTHER_PROJECT,
            text_utf8: TEXT.as_bytes().to_vec(),
        },
    );
}

// T-F006-010 / AC-F006-010 / REQ-COMP-010
#[test]
fn t_f006_010_rejects_mutation_with_a_different_draft_id() {
    assert_mismatched_mutation_is_rejected(
        "f006-draft-mismatched-id",
        CommandMutation::CreateWorkflowDraft {
            draft_id: OTHER_DRAFT,
            project_id: PROJECT,
            text_utf8: TEXT.as_bytes().to_vec(),
        },
    );
}

// T-F006-010 / AC-F006-010 / REQ-COMP-010
#[test]
fn t_f006_010_rejects_mutation_with_different_text_bytes() {
    assert_mismatched_mutation_is_rejected(
        "f006-draft-mismatched-text",
        CommandMutation::CreateWorkflowDraft {
            draft_id: DRAFT,
            project_id: PROJECT,
            text_utf8: OTHER_TEXT.as_bytes().to_vec(),
        },
    );
}

// T-F006-010 / AC-F006-010 / REQ-COMP-010
#[test]
fn t_f006_010_draft_keeps_its_exact_bytes_across_read_replay_and_restart() {
    let dir = local_test_dir("f006-draft-bytes").unwrap();
    let store = seeded(dir.path());
    let outcome = retain_draft(&store, DRAFT, PROJECT, Revision::INITIAL, 0x6622, TEXT).unwrap();
    let receipt = outcome.receipt().clone();
    assert!(matches!(outcome, CommitOutcome::Committed(_)));
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(receipt.new_revision, Revision::new(1));
    assert_eq!(receipt.aggregate_id, DRAFT.as_uuid());

    let read = store
        .get_workflow_draft_snapshot(DRAFT, PROJECT, None)
        .unwrap();
    assert_eq!(read.value, retained());
    assert_eq!(read.value.text.as_bytes(), TEXT.as_bytes());
    assert_eq!(read.value.text_hash.to_string(), TEXT_HASH);
    assert!(read.cursor.sequence >= receipt.event_cursor.sequence);

    // Le rejeu exact rend le reçu engagé, sans seconde création.
    let replay = retain_draft(&store, DRAFT, PROJECT, Revision::INITIAL, 0x6622, TEXT).unwrap();
    assert_eq!(replay, CommitOutcome::IdempotentReplay(receipt));

    // La même clé avec une autre intention est un conflit : le texte engagé ne change pas.
    let conflict = retain_draft(
        &store,
        DRAFT,
        PROJECT,
        Revision::INITIAL,
        0x6622,
        OTHER_TEXT,
    );
    assert_eq!(
        conflict.unwrap_err().error_code(),
        ErrorCode::IdempotencyConflict
    );
    assert_eq!(
        store
            .get_workflow_draft_snapshot(DRAFT, PROJECT, None)
            .unwrap()
            .value,
        retained()
    );

    // Un redémarrage dans la même lignée relit les mêmes octets et la même empreinte.
    let store = store.restart_same_lineage().unwrap();
    assert_eq!(
        store
            .get_workflow_draft_snapshot(DRAFT, PROJECT, None)
            .unwrap()
            .value,
        retained()
    );
    store.shutdown().unwrap();
}

// T-F006-010 / AC-F006-010 / REQ-COMP-010
#[test]
fn t_f006_010_rejects_a_save_exceeding_the_wire_revision_range() {
    const LAST_WIRE_REVISION: u64 = (1 << 53) - 1;
    let dir = local_test_dir("f006-draft-revision-ceiling").unwrap();
    let config = StoreConfig::new(dir.path());
    let store = seeded_with_config(config.clone());
    let creation = retain_draft(&store, DRAFT, PROJECT, Revision::INITIAL, 0xA0, TEXT).unwrap();
    assert_eq!(creation.receipt().new_revision, Revision::new(1));
    store.shutdown().unwrap();

    {
        let fixture = rusqlite::Connection::open_with_flags(
            &config.db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
        .unwrap();
        assert_eq!(
            fixture
                .execute(
                    "UPDATE workflow_drafts SET revision=?1
                     WHERE draft_id=?2 AND project_id=?3 AND revision=1",
                    rusqlite::params![
                        i64::try_from(LAST_WIRE_REVISION - 1).unwrap(),
                        DRAFT.to_string(),
                        PROJECT.to_string()
                    ],
                )
                .unwrap(),
            1
        );
    }

    let store = UnleashStore::open(config).unwrap();
    let save = |command, expected, text: &str| CommitCommandRequest {
        actor_id: ActorId::new(OWNER).unwrap(),
        envelope: commit_envelope(
            &store,
            command,
            "SaveWorkflowDraft",
            PROJECT,
            DRAFT.as_uuid(),
            expected,
            Map::from_iter([("text".to_owned(), json!(text))]),
        ),
        target_aggregate: AggregateKind::WorkflowDraft,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::SaveWorkflowDraft {
            draft_id: DRAFT,
            project_id: PROJECT,
            text_utf8: text.as_bytes().to_vec(),
        },
        events: Vec::new(),
        capacity_reservations: Vec::new(),
        budget_reservations: Vec::new(),
    };
    let last_revision = Revision::new(LAST_WIRE_REVISION);
    let outcome = store
        .commit_command(save(
            0xA1,
            Revision::new(LAST_WIRE_REVISION - 1),
            SECOND_TEXT,
        ))
        .unwrap();
    assert!(matches!(outcome, CommitOutcome::Committed(_)));
    assert_eq!(outcome.receipt().state, ReceiptState::Completed);
    assert_eq!(outcome.receipt().aggregate_id, DRAFT.as_uuid());
    assert_eq!(outcome.receipt().new_revision, last_revision);
    let expected_draft = WorkflowDraftProjection {
        project_id: PROJECT,
        draft_id: DRAFT,
        revision: last_revision,
        text: SECOND_TEXT.to_owned(),
        text_hash: Sha256Digest::from_bytes(SECOND_TEXT.as_bytes()),
    };
    assert_eq!(
        store
            .get_workflow_draft_snapshot(DRAFT, PROJECT, None)
            .unwrap()
            .value,
        expected_draft
    );

    let rejected = save(0xA2, last_revision, OTHER_TEXT);
    let error = store.commit_command(rejected.clone()).unwrap_err();
    assert!(matches!(&error, StoreError::InvalidArgument { .. }));
    assert_eq!(error.error_code(), ErrorCode::InvalidArgument);
    assert_eq!(
        store
            .get_workflow_draft_snapshot(DRAFT, PROJECT, None)
            .unwrap()
            .value,
        expected_draft
    );
    let absent = store
        .inspect_command_receipt(&rejected.actor_id, rejected.envelope.command_id)
        .unwrap_err();
    assert_eq!(absent.error_code(), ErrorCode::NotFoundOrHidden);
    store.shutdown().unwrap();
}

fn retain_fixture_publication_project(store: &UnleashStore, project: ProjectId) -> Sha256Digest {
    // Le banc prépare l'état durable attendu après une publication. La provenance relève
    // du writer de publication et reste indépendante de l'enveloppe de création du brouillon.
    let digest: String = store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            Ok(tx.query_row(
                "UPDATE workflow_versions SET publication_project_id=?1
                 WHERE workflow_version_id=?2 AND visibility='published'
                 RETURNING content_hash",
                rusqlite::params![project.to_string(), workflow_run::PUBLISHED],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    digest.parse().unwrap()
}

fn assert_derived_creation_absent(
    store: &UnleashStore,
    command: &CommandEnvelope,
    actor: &ActorId,
    scope: &HashSet<ProjectId>,
) {
    let draft = DraftId::from_uuid(command.aggregate_id);
    let project = command.project_id.unwrap();
    let missing = store
        .get_derived_workflow_draft_snapshot(draft, project, Some(scope))
        .unwrap_err();
    assert_eq!(missing.error_code(), ErrorCode::NotFoundOrHidden);
    let missing = store
        .get_workflow_draft_snapshot(draft, project, Some(scope))
        .unwrap_err();
    assert_eq!(missing.error_code(), ErrorCode::NotFoundOrHidden);
    let missing = store
        .inspect_command_receipt(actor, command.command_id)
        .unwrap_err();
    assert_eq!(missing.error_code(), ErrorCode::NotFoundOrHidden);
}

// T-F006-010 / AC-F006-010 / REQ-COMP-010
#[test]
fn t_f006_010_published_version_draft_preserves_origin_bytes_and_receipt_after_reopen() {
    let dir = local_test_dir("f006-derived-draft").unwrap();
    let (fixture, run, caller) = workflow_run::prepare(
        StoreConfig::new(dir.path()),
        ActorId::new(OWNER).unwrap(),
        AgentLevel::N,
        |_, _, _| {},
    );
    let unscoped_digest = fixture.plan.definition_hash;
    let store = fixture.store;
    let project = run.project_id.unwrap();
    create_project(&store, OTHER_PROJECT, 0x6660);
    let digest = retain_fixture_publication_project(&store, project);
    assert_ne!(digest, unscoped_digest);
    let bytes = store.read_verified_object_bytes(digest).unwrap();
    let source = CreateRunSource::WorkflowVersion {
        id: "workflow.merge-only".to_owned(),
        version: 1,
        digest,
    };
    let command = commit_envelope(
        &store,
        0x6661,
        "CreateWorkflowDraft",
        project,
        DRAFT.as_uuid(),
        Revision::INITIAL,
        serde_json::from_value(json!({"source": &source})).unwrap(),
    );

    // Le client peut créer dans le second projet, mais sa session n'a pas accès à la source.
    let other_scope = HashSet::from([OTHER_PROJECT]);
    let mut foreign = command.clone();
    foreign.request_id = RequestId::from_u128(0x6662);
    foreign.command_id = CommandId::from_u128(0x6662);
    foreign.project_id = Some(OTHER_PROJECT);
    foreign.aggregate_id = OTHER_DRAFT.as_uuid();
    let denied = store
        .create_workflow_draft_from_version(foreign.clone(), caller.clone(), Some(&other_scope))
        .unwrap_err();
    assert!(
        matches!(
            denied.error_code(),
            ErrorCode::ScopeDenied | ErrorCode::NotFoundOrHidden
        ),
        "la source hors de la portée doit être refusée, reçu {denied:?}"
    );
    assert_derived_creation_absent(&store, &foreign, &caller.actor_id, &other_scope);

    let allowed = HashSet::from([project]);
    // La publication historique de la fixture F005 conserve ses octets mais n'a aucun projet source.
    let mut unscoped = command.clone();
    unscoped.request_id = RequestId::from_u128(0x6663);
    unscoped.command_id = CommandId::from_u128(0x6663);
    let mut old_source = source.clone();
    let CreateRunSource::WorkflowVersion {
        digest: old_hash, ..
    } = &mut old_source
    else {
        panic!("expected workflow_version source");
    };
    *old_hash = unscoped_digest;
    unscoped.payload = serde_json::from_value(json!({"source": old_source})).unwrap();
    let missing = store
        .create_workflow_draft_from_version(unscoped.clone(), caller.clone(), None)
        .unwrap_err();
    assert_eq!(missing.error_code(), ErrorCode::NotFoundOrHidden);
    assert_derived_creation_absent(&store, &unscoped, &caller.actor_id, &allowed);

    let outcome = store
        .create_workflow_draft_from_version(command.clone(), caller.clone(), Some(&allowed))
        .unwrap();
    assert!(matches!(outcome, CommitOutcome::Committed(_)));
    let receipt = outcome.receipt().clone();
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(receipt.aggregate_id, DRAFT.as_uuid());
    assert_eq!(receipt.new_revision, Revision::new(1));

    let store = store.restart_same_lineage().unwrap();
    let read = store
        .get_derived_workflow_draft_snapshot(DRAFT, project, Some(&allowed))
        .unwrap();
    assert_eq!(read.value.source, source);
    assert_eq!(read.value.draft.project_id, project);
    assert_eq!(read.value.draft.draft_id, DRAFT);
    assert_eq!(read.value.draft.revision, Revision::new(1));
    assert_eq!(read.value.draft.text.as_bytes(), bytes.as_slice());
    assert_eq!(read.value.draft.text_hash, digest);
    assert_eq!(read.cursor.stream_id, receipt.event_cursor.stream_id);
    assert!(read.cursor.sequence >= receipt.event_cursor.sequence);
    assert_eq!(
        store
            .create_workflow_draft_from_version(command, caller, Some(&allowed))
            .unwrap(),
        CommitOutcome::IdempotentReplay(receipt)
    );
    store.shutdown().unwrap();
}

fn version_visibility_fixture(
    dir: &Path,
    visibility: &'static str,
) -> (
    UnleashStore,
    CommandEnvelope,
    CallerAuthority,
    CreateRunSource,
) {
    let (fixture, run, caller) = workflow_run::prepare(
        StoreConfig::new(dir),
        ActorId::new(OWNER).unwrap(),
        AgentLevel::N,
        |_, _, _| {},
    );
    let store = fixture.store;
    let project = run.project_id.unwrap();
    let digest = retain_fixture_publication_project(&store, project);
    // La transition de la fixture conserve le projet de publication et son objet vivant.
    let changed = store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            Ok(tx.execute(
                "UPDATE workflow_versions SET visibility=?1
                 WHERE workflow_version_id=?2 AND publication_project_id=?3
                   AND content_hash=?4 AND visibility='published'",
                rusqlite::params![
                    visibility,
                    workflow_run::PUBLISHED,
                    project.to_string(),
                    digest.to_string(),
                ],
            )?)
        })
        .unwrap();
    assert_eq!(changed, 1);
    let source = CreateRunSource::WorkflowVersion {
        id: "workflow.merge-only".to_owned(),
        version: 1,
        digest,
    };
    let command = commit_envelope(
        &store,
        0x6664,
        "CreateWorkflowDraft",
        project,
        DRAFT.as_uuid(),
        Revision::INITIAL,
        serde_json::from_value(json!({"source": &source})).unwrap(),
    );
    (store, command, caller, source)
}

// T-F006-010 / REQ-COMP-010
#[test]
fn t_f006_010_version_visibility_accepts_deprecated_source() {
    let dir = local_test_dir("f006-derived-deprecated").unwrap();
    let (store, command, caller, source) = version_visibility_fixture(dir.path(), "deprecated");
    let project = command.project_id.unwrap();
    let scope = HashSet::from([project]);
    let CreateRunSource::WorkflowVersion { digest, .. } = &source else {
        panic!("expected workflow_version source");
    };
    let bytes = store.read_verified_object_bytes(*digest).unwrap();

    let created = store
        .create_workflow_draft_from_version(command.clone(), caller.clone(), Some(&scope))
        .unwrap();
    assert!(matches!(created, CommitOutcome::Committed(_)));
    let receipt = created.receipt().clone();
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(receipt.aggregate_id, DRAFT.as_uuid());
    assert_eq!(receipt.new_revision, Revision::new(1));

    let store = store.restart_same_lineage().unwrap();
    let read = store
        .get_derived_workflow_draft_snapshot(DRAFT, project, Some(&scope))
        .unwrap();
    assert_eq!(read.value.draft.text.as_bytes(), bytes.as_slice());
    assert_eq!(read.value.draft.text_hash, *digest);
    assert_eq!(read.value.draft.revision, Revision::new(1));
    assert_eq!(read.value.source, source);
    assert_eq!(
        store
            .create_workflow_draft_from_version(command, caller, Some(&scope))
            .unwrap(),
        CommitOutcome::IdempotentReplay(receipt)
    );
    store.shutdown().unwrap();
}

// T-F006-010 / REQ-COMP-010
#[test]
fn t_f006_010_version_visibility_rejects_visible_revoked_source() {
    let dir = local_test_dir("f006-derived-revoked").unwrap();
    let (store, command, caller, _) = version_visibility_fixture(dir.path(), "revoked");
    let scope = HashSet::from([command.project_id.unwrap()]);
    let denied = store
        .create_workflow_draft_from_version(command.clone(), caller.clone(), Some(&scope))
        .unwrap_err();
    assert_derived_creation_absent(&store, &command, &caller.actor_id, &scope);
    assert_eq!(
        denied.reason_code(),
        Some(ReasonCode::DefinitionRevoked),
        "La version révoquée et visible doit produire DEFINITION_REVOKED, reçu {denied:?}"
    );
    assert_eq!(denied.error_code(), ErrorCode::CapabilityDenied);
    store.shutdown().unwrap();
}

// T-F006-010 / AC-F006-010 / REQ-COMP-010
#[test]
fn t_f006_010_draft_is_hidden_outside_its_project_and_refuses_bad_creations() {
    let dir = local_test_dir("f006-draft-scope").unwrap();
    let store = seeded(dir.path());
    retain_draft(&store, DRAFT, PROJECT, Revision::INITIAL, 0x6630, TEXT).unwrap();

    // L'identité d'un brouillon n'ouvre aucun autre projet, même autorisé.
    let other = store
        .get_workflow_draft_snapshot(DRAFT, OTHER_PROJECT, None)
        .unwrap_err();
    assert_eq!(other.error_code(), ErrorCode::NotFoundOrHidden);
    let allowed = HashSet::from([OTHER_PROJECT]);
    let denied = store
        .get_workflow_draft_snapshot(DRAFT, PROJECT, Some(&allowed))
        .unwrap_err();
    assert_eq!(denied.error_code(), ErrorCode::ScopeDenied);
    assert_eq!(denied.reason_code(), Some(ReasonCode::AccessDenied));

    // Une création annonce la révision zéro ; une identité retenue ne se crée pas deux fois.
    let stale = retain_draft(&store, DRAFT, PROJECT, Revision::new(1), 0x6631, TEXT);
    assert_eq!(stale.unwrap_err().error_code(), ErrorCode::RevisionConflict);
    let twice = retain_draft(
        &store,
        DRAFT,
        PROJECT,
        Revision::INITIAL,
        0x6632,
        SECOND_TEXT,
    );
    assert_eq!(twice.unwrap_err().error_code(), ErrorCode::RevisionConflict);

    // Un projet absent ne retient rien.
    let orphan = retain_draft(
        &store,
        OTHER_DRAFT,
        ABSENT_PROJECT,
        Revision::INITIAL,
        0x6633,
        TEXT,
    );
    assert_eq!(
        orphan.unwrap_err().error_code(),
        ErrorCode::NotFoundOrHidden
    );

    // Rien des tentatives refusées n'est lisible ; le brouillon engagé est inchangé.
    let absent = store
        .get_workflow_draft_snapshot(OTHER_DRAFT, ABSENT_PROJECT, None)
        .unwrap_err();
    assert_eq!(absent.error_code(), ErrorCode::NotFoundOrHidden);
    assert_eq!(
        store
            .get_workflow_draft_snapshot(DRAFT, PROJECT, None)
            .unwrap()
            .value,
        retained()
    );
    store.shutdown().unwrap();
}

// T-F006-010 / AC-F006-010 / REQ-COMP-010 : un projet réouvert sert ses brouillons.
#[test]
fn t_f006_010_reopens_the_project_and_reloads_the_durable_draft() {
    let dir = local_test_dir("f006-draft-reopened-project").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    create_project(&store, PROJECT, 0x6640);
    let project_before = store.get_project_snapshot(PROJECT).unwrap().value;
    let store = store.restart_same_lineage().unwrap();
    assert_eq!(
        store.daemon_state().unwrap().schema_version,
        unleash_store::CURRENT_SCHEMA_VERSION
    );
    assert_eq!(
        store.get_project_snapshot(PROJECT).unwrap().value,
        project_before
    );
    let absent = store.get_workflow_draft_snapshot(DRAFT, PROJECT, None);
    assert_eq!(
        absent.unwrap_err().error_code(),
        ErrorCode::NotFoundOrHidden
    );
    let creation = retain_draft(&store, DRAFT, PROJECT, Revision::INITIAL, 0x6641, TEXT).unwrap();
    assert!(matches!(creation, CommitOutcome::Committed(_)));
    assert_eq!(
        store
            .get_workflow_draft_snapshot(DRAFT, PROJECT, None)
            .unwrap()
            .value,
        retained()
    );
    let replay = retain_draft(&store, DRAFT, PROJECT, Revision::INITIAL, 0x6641, TEXT).unwrap();
    assert_eq!(
        replay,
        CommitOutcome::IdempotentReplay(creation.receipt().clone())
    );
    let store = store.restart_same_lineage().unwrap();
    let after_restart = store
        .get_workflow_draft_snapshot(DRAFT, PROJECT, None)
        .unwrap();
    assert_eq!(after_restart.value.text.as_bytes(), TEXT.as_bytes());
    assert_eq!(after_restart.value, retained());
    store.shutdown().unwrap();
}

#[derive(Default)]
struct InterruptValidationCommit(AtomicBool);

impl CutpointObserver for InterruptValidationCommit {
    fn hit(&self, point: StoreCutpoint) -> Result<(), StoreError> {
        if point == StoreCutpoint::C1BeforeCommandCommit && self.0.swap(false, Ordering::AcqRel) {
            return Err(StoreError::CutpointInjected {
                cutpoint: "C1".to_owned(),
                message: "interruption du rapport de validation".to_owned(),
            });
        }
        Ok(())
    }
}

fn invalid_report(report_id: uuid::Uuid, manifest: &[u8]) -> WorkflowValidationProjection {
    WorkflowValidationProjection {
        schema_version: 1,
        project_id: PROJECT,
        validation_report_id: report_id,
        draft_id: DRAFT,
        draft_revision: Revision::new(1),
        draft_digest: TEXT_HASH.parse().unwrap(),
        catalogue_snapshot_ref: WorkflowCatalogueSnapshotRef {
            schema_version: 1,
            digest: Sha256Digest::from_bytes(manifest),
        },
        compiler_version: "fixture-compiler".to_owned(),
        workflow_profile: None,
        status: WorkflowValidationStatus::Invalid,
        diagnostics: vec![WorkflowValidationDiagnostic {
            code: "DuplicateKey".to_owned(),
            severity: WorkflowDiagnosticSeverity::Error,
            pointer: "/nom".to_owned(),
            message: "clé JSON dupliquée à la ligne 3, colonne 7".to_owned(),
            rule: None,
            source_span_ref: None,
            related_node_ids: None,
            suggestion: None,
        }],
        diagnostics_truncated: false,
        bounds: None,
        required_capabilities: None,
        normalized_digest: None,
    }
}

fn validation_request(
    store: &UnleashStore,
    report: WorkflowValidationProjection,
    catalogue_manifest_jcs: Vec<u8>,
) -> CommitCommandRequest {
    let report_id = report.validation_report_id;
    let command = 0x6652;
    let payload = serde_json::from_value(json!({
        "draft_id": report.draft_id,
        "draft_revision": report.draft_revision,
        "catalogue_snapshot_ref": null,
    }))
    .unwrap();
    CommitCommandRequest {
        actor_id: ActorId::new(OWNER).unwrap(),
        envelope: commit_envelope(
            store,
            command,
            "ValidateWorkflowDraft",
            PROJECT,
            report_id,
            Revision::INITIAL,
            payload,
        ),
        target_aggregate: AggregateKind::WorkflowValidationReport,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: Some(format!("workflow-validation:{report_id}")),
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::RecordWorkflowValidation {
            report: Box::new(report),
            catalogue_manifest_jcs,
        },
        // Un événement de fixture exerce la déduplication du journal du writer commun.
        events: vec![EventAppendSpec {
            event_type: "WorkflowValidationFixtureCommitted".to_owned(),
            aggregate_type: AggregateKind::WorkflowValidationReport,
            aggregate_id: report_id,
            aggregate_revision: Revision::new(1),
            project_id: Some(PROJECT),
            correlation_id: RequestId::from_u128(command).as_uuid(),
            causation_kind: EventCausationKind::Command,
            causation_id: None,
            payload: Map::new(),
            sensitivity: Sensitivity::Project,
            outbox_destinations: Vec::new(),
        }],
        capacity_reservations: Vec::new(),
        budget_reservations: Vec::new(),
    }
}

// T-F006-002 / AC-F006-002 / REQ-COMP-002
#[test]
fn t_f006_002_validation_report_keeps_exact_draft_and_receipt_after_reopen() {
    let dir = local_test_dir("f006-validation-report").unwrap();
    let interrupt = Arc::new(InterruptValidationCommit::default());
    let mut config = StoreConfig::new(dir.path());
    config.cutpoints = interrupt.clone();
    let store = seeded_with_config(config);
    retain_draft(&store, DRAFT, PROJECT, Revision::INITIAL, 0x6651, TEXT).unwrap();
    let draft = store
        .get_workflow_draft_snapshot(DRAFT, PROJECT, None)
        .unwrap();
    // Entrée du banc. Le daemon produira le catalogue installé dans un parcours distinct.
    let manifest = canonicalize_to_vec(&json!({
        "schema_version": 1,
        "profiles": ["unleash.workflow.v1"],
    }))
    .unwrap();
    let report_id = uuid::Uuid::from_u128(0x6653);
    let expected = invalid_report(report_id, &manifest);
    assert_eq!(draft.value.text.as_bytes(), TEXT.as_bytes());
    assert_eq!(draft.value.text_hash, expected.draft_digest);
    assert_eq!(draft.value.revision, expected.draft_revision);
    let request = validation_request(&store, expected.clone(), manifest.clone());
    let command_id = request.envelope.command_id;
    let actor = request.actor_id.clone();
    let allowed = HashSet::from([PROJECT, OTHER_PROJECT]);

    interrupt.0.store(true, Ordering::Release);
    assert!(matches!(
        store.commit_command(request.clone()),
        Err(StoreError::CutpointInjected { cutpoint, .. }) if cutpoint == "C1"
    ));
    let missing_report = store
        .get_workflow_validation_snapshot(report_id, PROJECT, Some(&allowed))
        .unwrap_err();
    assert_eq!(missing_report.error_code(), ErrorCode::NotFoundOrHidden);
    let missing_receipt = store
        .inspect_command_receipt(&actor, command_id)
        .unwrap_err();
    assert_eq!(missing_receipt.error_code(), ErrorCode::NotFoundOrHidden);

    let outcome = store.commit_command(request.clone()).unwrap();
    assert!(matches!(outcome, CommitOutcome::Committed(_)));
    let receipt = outcome.receipt().clone();
    assert_eq!(receipt.command_id, command_id);
    assert_eq!(receipt.aggregate_id, report_id);
    assert_eq!(receipt.new_revision, Revision::new(1));
    assert_eq!(receipt.state, ReceiptState::Completed);
    let reference = format!("workflow-validation:{report_id}");
    assert_eq!(receipt.result_ref.as_deref(), Some(reference.as_str()));
    let journal = store
        .read_events(draft.cursor.stream_id, draft.cursor.sequence, 2, None)
        .unwrap();
    assert!(
        matches!(&journal, ReadEventsOutcome::Events { events, cursor }
            if *cursor == receipt.event_cursor
                && matches!(events.as_slice(), [event]
                    if event.aggregate_id == report_id
                        && event.project_id == Some(PROJECT)
                        && event.command_id == Some(command_id)
                        && event.causation == EventCausation::from_command_receipt(receipt.receipt_id))),
        "Un seul événement du rapport doit être engagé avec le reçu ({journal:?})"
    );

    let store = store.restart_same_lineage().unwrap();
    let reopened = store
        .get_workflow_validation_snapshot(report_id, PROJECT, Some(&allowed))
        .unwrap();
    assert_eq!(reopened.value, expected);
    assert_eq!(reopened.cursor.stream_id, receipt.event_cursor.stream_id);
    assert!(reopened.cursor.sequence >= receipt.event_cursor.sequence);
    let catalogue = reopened.value.catalogue_snapshot_ref;
    let retained_manifest = store
        .read_workflow_validation_catalogue_manifest(PROJECT, catalogue, Some(&allowed))
        .unwrap();
    assert_eq!(retained_manifest, manifest);
    assert_eq!(
        catalogue.digest,
        Sha256Digest::from_bytes(&retained_manifest)
    );
    let other = store
        .get_workflow_validation_snapshot(report_id, OTHER_PROJECT, Some(&allowed))
        .unwrap_err();
    assert_eq!(other.error_code(), ErrorCode::NotFoundOrHidden);
    let inspected = store.inspect_command_receipt(&actor, command_id).unwrap();
    assert!(matches!(inspected, ReceiptInspectionOutcome::Full(full) if full.receipt == receipt));
    assert_eq!(
        store.commit_command(request).unwrap(),
        CommitOutcome::IdempotentReplay(receipt)
    );
    assert_eq!(
        store
            .read_events(reopened.cursor.stream_id, reopened.cursor.sequence, 1, None)
            .unwrap(),
        ReadEventsOutcome::Events {
            events: Vec::new(),
            cursor: reopened.cursor,
        }
    );
    store.shutdown().unwrap();
}

fn report_references(store: &UnleashStore, report_id: uuid::Uuid) -> Vec<(String, String, String)> {
    store
        .read_snapshot(|db, _| {
            let mut statement = db.prepare(
                "SELECT object_hash, source_field, state FROM object_references
                 WHERE owner_kind=?1 AND owner_id=?2",
            )?;
            let references = statement.query_map(
                rusqlite::params![
                    AggregateKind::WorkflowValidationReport.as_str(),
                    report_id.to_string()
                ],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            references
                .collect::<Result<Vec<_>, _>>()
                .map_err(StoreError::from)
        })
        .unwrap()
}

fn preparation_pin_state(store: &UnleashStore, pin: &PreparedObjectHandle) -> String {
    store
        .read_snapshot(|db, _| {
            db.query_row(
                "SELECT state FROM object_pins
                 WHERE pin_id=?1 AND object_hash=?2 AND object_generation=?3 AND pin_kind='preparation'",
                rusqlite::params![pin.pin_id, pin.object_hash.to_string(), pin.object_generation],
                |row| row.get(0),
            )
            .map_err(StoreError::from)
        })
        .unwrap()
}

fn assert_validation_uncommitted(store: &UnleashStore, request: &CommitCommandRequest) {
    let report_id = request.envelope.aggregate_id;
    let project = request.envelope.project_id.unwrap();
    let missing_report = store
        .get_workflow_validation_snapshot(report_id, project, None)
        .unwrap_err();
    assert_eq!(missing_report.error_code(), ErrorCode::NotFoundOrHidden);
    let missing_receipt = store
        .inspect_command_receipt(&request.actor_id, request.envelope.command_id)
        .unwrap_err();
    assert_eq!(missing_receipt.error_code(), ErrorCode::NotFoundOrHidden);
    assert!(report_references(store, report_id).is_empty());
}

fn commit_normalized_report_async(
    store: &UnleashStore,
    mut request: CommitCommandRequest,
    normalized_object: PreparedObjectHandle,
) -> CommitOutcome {
    let (report, catalogue_manifest_jcs) = match request.mutation {
        CommandMutation::RecordWorkflowValidation {
            report,
            catalogue_manifest_jcs,
        } => Some((report, catalogue_manifest_jcs)),
        _ => None,
    }
    .unwrap();
    request.mutation = CommandMutation::RecordWorkflowValidationWithNormalizedObject {
        report,
        catalogue_manifest_jcs,
        normalized_object,
    };
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(store.commit_command_async(request))
        .unwrap()
}

fn normalized_validation_fixture(
    store: &UnleashStore,
) -> (WorkflowValidationProjection, CommitCommandRequest, Vec<u8>) {
    // Le banc fournit une définition locale et ses octets JCS déterministes.
    let text = include_str!("../../../.claude/examples/merge-only-workflow.json");
    retain_draft(store, DRAFT, PROJECT, Revision::INITIAL, 0x6654, text).unwrap();
    let definition: Value = serde_json::from_str(text).unwrap();
    let normalized = canonicalize_to_vec(&definition).unwrap();
    assert_ne!(normalized.as_slice(), text.as_bytes());
    let digest = Sha256Digest::from_bytes(&normalized);
    let manifest = canonicalize_to_vec(&json!({
        "schema_version": 1,
        "profiles": ["unleash.workflow.v1"],
    }))
    .unwrap();
    let sample: Value = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-get-workflow-validation-valid-response.json"
    ))
    .unwrap();
    let mut report: WorkflowValidationProjection =
        serde_json::from_value(sample.get("result").unwrap().clone()).unwrap();
    report.project_id = PROJECT;
    report.draft_id = DRAFT;
    report.draft_revision = Revision::new(1);
    report.draft_digest = Sha256Digest::from_bytes(text.as_bytes());
    report.catalogue_snapshot_ref.digest = Sha256Digest::from_bytes(&manifest);
    report.normalized_digest = Some(digest);
    assert_eq!(report.status, WorkflowValidationStatus::Valid);
    let request = validation_request(store, report.clone(), manifest);
    (report, request, normalized)
}

// T-F006-002 / REQ-COMP-002 / REQ-COMP-007
#[test]
fn t_f006_002_valid_report_retains_exact_normalized_cas_bytes_with_receipt() {
    let dir = local_test_dir("f006-normalized-report").unwrap();
    let interrupt = Arc::new(InterruptValidationCommit::default());
    let mut config = StoreConfig::new(dir.path());
    config.cutpoints = interrupt.clone();
    let store = seeded_with_config(config);

    let (report, request, normalized) = normalized_validation_fixture(&store);
    let report_id = report.validation_report_id;
    let digest = report.normalized_digest.unwrap();
    let command_id = request.envelope.command_id;
    let actor = request.actor_id.clone();

    let preparation = PrepareObjectRequest {
        object_hash: digest,
        byte_length: u64::try_from(normalized.len()).unwrap(),
        media_type: "application/json".to_owned(),
        owner_kind: AggregateKind::WorkflowValidationReport.as_str().to_owned(),
        owner_id: report_id.to_string(),
    };
    let prepared = store.prepare_object(preparation.clone()).unwrap();
    store
        .write_prepared_object_bytes(&prepared, &normalized)
        .unwrap();
    let generation = prepared.object_generation;
    let other_report = uuid::Uuid::from_u128(0x6655);
    let other_pin = store
        .prepare_object(PrepareObjectRequest {
            owner_id: other_report.to_string(),
            ..preparation
        })
        .unwrap();
    assert_eq!(other_pin.object_generation, generation);
    assert_ne!(prepared.pin_id, other_pin.pin_id);

    assert!(matches!(
        store.record_workflow_validation_with_normalized_object(request.clone(), other_pin.clone()),
        Err(StoreError::EvidenceUnavailable(_))
    ));
    assert_validation_uncommitted(&store, &request);
    assert!(report_references(&store, other_report).is_empty());
    assert_eq!(preparation_pin_state(&store, &prepared), "held");
    assert_eq!(preparation_pin_state(&store, &other_pin), "held");

    interrupt.0.store(true, Ordering::Release);
    assert!(matches!(
        store.record_workflow_validation_with_normalized_object(request.clone(), prepared.clone()),
        Err(StoreError::CutpointInjected { cutpoint, .. }) if cutpoint == "C1"
    ));
    assert_validation_uncommitted(&store, &request);
    assert_eq!(preparation_pin_state(&store, &prepared), "held");
    assert_eq!(preparation_pin_state(&store, &other_pin), "held");

    let outcome = commit_normalized_report_async(&store, request.clone(), prepared.clone());
    assert!(matches!(outcome, CommitOutcome::Committed(_)));
    let receipt = outcome.receipt().clone();
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(receipt.aggregate_id, report_id);
    assert_eq!(receipt.new_revision, Revision::new(1));
    assert_eq!(preparation_pin_state(&store, &prepared), "released");
    assert_eq!(preparation_pin_state(&store, &other_pin), "held");

    let store = store.restart_same_lineage().unwrap();
    assert_eq!(
        store
            .record_workflow_validation_with_normalized_object(request, prepared.clone())
            .unwrap(),
        CommitOutcome::IdempotentReplay(receipt.clone())
    );
    let read = store
        .get_workflow_validation_snapshot(report_id, PROJECT, None)
        .unwrap();
    assert_eq!(read.value, report);
    assert_eq!(read.value.normalized_digest, Some(digest));
    let inspected = store.inspect_command_receipt(&actor, command_id).unwrap();
    assert!(matches!(inspected, ReceiptInspectionOutcome::Full(full) if full.receipt == receipt));
    assert_eq!(
        report_references(&store, report_id),
        [(
            digest.to_string(),
            "normalized_digest".to_owned(),
            "live".to_owned()
        )]
    );
    assert_eq!(preparation_pin_state(&store, &prepared), "released");
    assert_eq!(preparation_pin_state(&store, &other_pin), "reconciling");
    assert!(report_references(&store, other_report).is_empty());
    assert_eq!(
        store.object_record(digest).unwrap().object_generation,
        generation
    );
    assert_eq!(
        store.read_verified_object_bytes(digest).unwrap(),
        normalized
    );
    store.shutdown().unwrap();
}

fn save_workflow_draft_text(
    store: &UnleashStore,
    actor: &ActorId,
    command: u128,
    expected: Revision,
    text: &str,
) {
    let outcome = store
        .commit_command(CommitCommandRequest {
            actor_id: actor.clone(),
            envelope: commit_envelope(
                store,
                command,
                "SaveWorkflowDraft",
                PROJECT,
                DRAFT.as_uuid(),
                expected,
                Map::from_iter([("text".to_owned(), json!(text))]),
            ),
            target_aggregate: AggregateKind::WorkflowDraft,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::SaveWorkflowDraft {
                draft_id: DRAFT,
                project_id: PROJECT,
                text_utf8: text.as_bytes().to_vec(),
            },
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        })
        .unwrap();
    assert!(matches!(outcome, CommitOutcome::Committed(_)));
}

// RES-014 / T-F006-007 / REQ-COMP-007 : rejeu NormalizeWorkflowDraft sur WAL disque + réouverture.
#[test]
fn t_res_014_normalize_replay_after_wal_reopen_and_edit() {
    use unleash_store::workflow_simulations::NormalizeWorkflowDraftRequest;
    use unleash_testkit::ManualClock;

    let dir = local_test_dir("res-014-wal-reopen").unwrap();
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let make_config = || {
        let mut cfg = StoreConfig::new(dir.path());
        cfg.clock = clock.clone();
        cfg
    };

    let store = seeded_with_config(make_config());
    let actor = ActorId::new(OWNER).unwrap();
    let authority = store.active_authority_generation().unwrap();

    // 1. Créer le brouillon (rev 1) puis le normaliser (rev 2).
    let initial_raw = r#"{ "b": 2, "a": 1 }"#;
    let create_outcome = retain_draft(
        &store,
        DRAFT,
        PROJECT,
        Revision::INITIAL,
        0x7401,
        initial_raw,
    )
    .unwrap();
    assert!(matches!(create_outcome, CommitOutcome::Committed(_)));

    clock.advance_ms(1_000);
    let norm_cmd_id = CommandId::from_u128(0x7402);
    let norm_req = NormalizeWorkflowDraftRequest {
        command_id: norm_cmd_id,
        request_id: RequestId::from_u128(0x7402),
        actor_id: actor.clone(),
        authority_generation: authority,
        draft_id: DRAFT.to_string(),
        expected_revision: Revision::new(1),
    };
    let normalized = store.normalize_workflow_draft(norm_req.clone()).unwrap();
    assert!(!normalized.replayed && normalized.changed);
    assert_eq!(normalized.normalized_text, r#"{"a":1,"b":2}"#);
    assert_eq!(normalized.draft.revision, Revision::new(2));
    let norm_receipt = normalized.receipt.clone();
    let norm_updated_at = normalized.draft.updated_at_ms;

    // 2. Éditer le brouillon (rev 3) avec un contenu différent de même taille en octets.
    clock.advance_ms(2_000);
    let edited_same_len = r#"{"a":9,"b":2}"#;
    assert_eq!(edited_same_len.len(), normalized.normalized_text.len());
    save_workflow_draft_text(&store, &actor, 0x7403, Revision::new(2), edited_same_len);

    // 3. Fermer puis réouvrir le Store sur le même répertoire WAL sur disque.
    store.shutdown().unwrap();
    let store = UnleashStore::open(make_config()).unwrap();

    let mut replay_after_edit = norm_req.clone();
    replay_after_edit.request_id = RequestId::from_u128(0x7404);
    assert!(matches!(
        store.normalize_workflow_draft(replay_after_edit),
        Err(StoreError::EvidenceUnavailable(_))
    ));
    let snap = store
        .get_workflow_draft_snapshot(DRAFT, PROJECT, None)
        .unwrap();
    assert_eq!(snap.value.revision, Revision::new(3));
    assert_eq!(snap.value.text, edited_same_len);
    let inspected = store.inspect_command_receipt(&actor, norm_cmd_id).unwrap();
    assert!(
        matches!(inspected, ReceiptInspectionOutcome::Full(full) if full.receipt == norm_receipt)
    );

    // 4. Édition uniquement cosmétique (espaces) -> rev 4, puis fermeture + réouverture WAL.
    clock.advance_ms(3_000);
    let cosmetic_text = r#"  {  "b" : 2 , "a" : 1 }  "#;
    save_workflow_draft_text(&store, &actor, 0x7405, Revision::new(3), cosmetic_text);
    store.shutdown().unwrap();
    let store = UnleashStore::open(make_config()).unwrap();

    let mut replay_cosmetic = norm_req;
    replay_cosmetic.request_id = RequestId::from_u128(0x7406);
    let replayed = store.normalize_workflow_draft(replay_cosmetic).unwrap();
    assert!(replayed.replayed);
    assert_eq!(replayed.normalized_text, normalized.normalized_text);
    assert_eq!(replayed.normalized_hash, normalized.normalized_hash);
    assert_eq!(replayed.draft.text_utf8, normalized.normalized_text);
    assert_eq!(replayed.draft.text_hash, normalized.normalized_hash);
    assert_eq!(replayed.draft.revision, Revision::new(2));
    assert_eq!(replayed.draft.updated_at_ms, norm_updated_at);
    assert_eq!(replayed.receipt, norm_receipt);

    let snap_after = store
        .get_workflow_draft_snapshot(DRAFT, PROJECT, None)
        .unwrap();
    assert_eq!(snap_after.value.revision, Revision::new(4));
    assert_eq!(snap_after.value.text, cosmetic_text);
    store.shutdown().unwrap();
}

fn cont_012_intent_request(
    authority: unleash_domain::AuthorityGeneration,
    actor: &ActorId,
    command: u128,
    text: &str,
) -> unleash_store::workflow_simulations::DraftWorkflowFromIntentRequest {
    unleash_store::workflow_simulations::DraftWorkflowFromIntentRequest {
        command_id: CommandId::from_u128(command),
        request_id: RequestId::from_u128(command),
        actor_id: actor.clone(),
        authority_generation: authority,
        draft_id: DRAFT.to_string(),
        project_id: PROJECT,
        intent_text: "Préparer la clôture mensuelle".to_owned(),
        initial_text_utf8: text.to_owned(),
        assumptions: vec!["Exécution chaque lundi".to_owned()],
        open_questions: vec!["Destinataire final ?".to_owned()],
    }
}

fn assert_cont_012_replay(
    store: &UnleashStore,
    base: &unleash_store::workflow_simulations::DraftWorkflowFromIntentRequest,
    first: &unleash_store::workflow_simulations::WorkflowDraftCommit,
    request_seed: u128,
    expected_current_rev: u64,
    expected_current_text: &str,
) {
    let mut req = base.clone();
    req.request_id = RequestId::from_u128(request_seed);
    let replay = store.draft_workflow_from_intent(req).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.receipt, first.receipt);
    assert_eq!(replay.draft.revision, Revision::new(1));
    assert_eq!(replay.draft, first.draft);
    assert_eq!(replay.assumptions, first.assumptions);
    assert_eq!(replay.open_questions, first.open_questions);
    let snap = store
        .get_workflow_draft_snapshot(DRAFT, PROJECT, None)
        .unwrap();
    assert_eq!(snap.value.revision, Revision::new(expected_current_rev));
    assert_eq!(snap.value.text, expected_current_text);
}

// CONT-012 / REQ-PERSIST-004 / REQ-COMP-010 : rejeu création sur disque après éditions,
// redémarrages à froid du writer et appels concurrents (42 reprises séquentielles + 4 concurrentes).
#[test]
fn t_cont_012_creation_replay_across_disk_restart_and_edits() {
    use std::sync::Barrier;
    use unleash_store::workflow_simulations::NormalizeWorkflowDraftRequest;
    use unleash_testkit::ManualClock;

    let dir = local_test_dir("cont-012-disk-restart").unwrap();
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let make_config = || {
        let mut cfg = StoreConfig::new(dir.path());
        cfg.clock = clock.clone();
        cfg
    };

    let store = seeded_with_config(make_config());
    let actor = ActorId::new(OWNER).unwrap();
    let authority = store.active_authority_generation().unwrap();
    let initial_text = "{ \"nom\": \"Clôture été\", \"version\": 1 }";
    let base = cont_012_intent_request(authority, &actor, 0x8120, initial_text);
    let first = store.draft_workflow_from_intent(base.clone()).unwrap();
    assert!(!first.replayed);
    assert_eq!(first.receipt.new_revision, Revision::new(1));
    assert_eq!(first.draft.updated_at_ms, first.draft.created_at_ms);

    clock.advance_ms(1_500);
    let norm_req = NormalizeWorkflowDraftRequest {
        command_id: CommandId::from_u128(0x8121),
        request_id: RequestId::from_u128(0x8121),
        actor_id: actor.clone(),
        authority_generation: authority,
        draft_id: DRAFT.to_string(),
        expected_revision: Revision::new(1),
    };
    let norm = store.normalize_workflow_draft(norm_req.clone()).unwrap();
    assert_eq!(norm.draft.revision, Revision::new(2));
    store.shutdown().unwrap();

    let store = UnleashStore::open(make_config()).unwrap();
    let revisions = [
        (
            3_u64,
            0x8122_u128,
            "{\"nom\":\"Clôture été\",\"version\":2}",
        ),
        (
            4_u64,
            0x8123_u128,
            "{\"nom\":\"Clôture été\",\"version\":9}",
        ),
        (5_u64, 0x8124_u128, initial_text),
    ];
    let mut seed = 0x8200_u128;
    for (rev, cmd, text) in revisions {
        clock.advance_ms(2_000);
        save_workflow_draft_text(&store, &actor, cmd, Revision::new(rev - 1), text);
        for _ in 0..14 {
            seed += 1;
            assert_cont_012_replay(&store, &base, &first, seed, rev, text);
        }
        if rev == 3 {
            let mut norm_replay = norm_req.clone();
            norm_replay.request_id = RequestId::from_u128(0x8125);
            assert!(matches!(
                store.normalize_workflow_draft(norm_replay),
                Err(StoreError::EvidenceUnavailable(_))
            ));
        }
    }
    store.shutdown().unwrap();

    let store = Arc::new(UnleashStore::open(make_config()).unwrap());
    let mut conflict = base.clone();
    conflict.request_id = RequestId::from_u128(0x8126);
    conflict.initial_text_utf8 = "{\"nom\":\"altéré\"}".to_owned();
    assert!(matches!(
        store.draft_workflow_from_intent(conflict),
        Err(StoreError::IdempotencyConflict { command_id }) if command_id == base.command_id
    ));

    let barrier = Arc::new(Barrier::new(4));
    std::thread::scope(|scope| {
        for idx in 0..4_u128 {
            let s = Arc::clone(&store);
            let b = Arc::clone(&barrier);
            let req = &base;
            let orig = &first;
            scope.spawn(move || {
                b.wait();
                assert_cont_012_replay(&s, req, orig, 0x8300 + idx, 5, initial_text);
            });
        }
    });
    Arc::into_inner(store).unwrap().shutdown().unwrap();
}

// CONT-012 / REQ-PERSIST-004 / REQ-REC-010 : rejeu création après purge des événements puis
// expiration/tombstone du reçu de commande (redémarrages à froid du writer inclus).
#[test]
fn t_cont_012_creation_replay_across_history_and_retention_purge() {
    use std::time::Duration;
    use unleash_domain::TimestampMs;
    use unleash_store::RetentionPurgeRequest;
    use unleash_testkit::ManualClock;

    let dir = local_test_dir("cont-012-purge").unwrap();
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let make_config = || {
        let mut cfg = StoreConfig::new(dir.path());
        cfg.clock = clock.clone();
        cfg
    };

    let store = seeded_with_config(make_config());
    let actor = ActorId::new(OWNER).unwrap();
    let authority = store.active_authority_generation().unwrap();
    let base = cont_012_intent_request(authority, &actor, 0x8140, "{ \"k\": 1 }");
    let first = store.draft_workflow_from_intent(base.clone()).unwrap();
    clock.advance_ms(1_000);
    let updated = "{\"k\":2,\"etat\":\"courant\"}";
    save_workflow_draft_text(&store, &actor, 0x8141, Revision::new(1), updated);

    // 1. Purge historique (events >= 7 j tombstonés, reçu encore complet).
    clock.advance(Duration::from_secs(8 * 86_400));
    let purge_stats = store
        .purge_history(TimestampMs::new(clock.utc_ms()))
        .unwrap();
    assert!(purge_stats.wal_truncated && purge_stats.affected_rows >= 1);
    let ev_state: String = store
        .read_snapshot({
            let rid = first.receipt.receipt_id.to_string();
            move |conn, _| {
                conn.query_row(
                    "SELECT payload_state FROM events WHERE causation_receipt_id = ?1 LIMIT 1",
                    [rid],
                    |r| r.get(0),
                )
                .map_err(StoreError::from_rusqlite)
            }
        })
        .unwrap();
    assert_eq!(ev_state, "tombstone");
    store.shutdown().unwrap();

    let store = UnleashStore::open(make_config()).unwrap();
    assert_cont_012_replay(&store, &base, &first, 0x8142, 2, updated);

    // 2. Purge de rétention Q-12 (reçu expiré -> tombstone, aucun doublon ni lecture rev 2).
    clock.advance(Duration::from_secs(400 * 86_400));
    let retention = store
        .execute_retention_purge(RetentionPurgeRequest {
            scope_kind: "user".to_owned(),
            scope_id: "default".to_owned(),
            requested_by_actor: OWNER.to_owned(),
            reason: "cont-012 retention purge proof".to_owned(),
            older_than_override_ms: None,
            is_automatic_sweep: false,
        })
        .unwrap();
    assert!(retention.receipts_tombstoned_count >= 1);
    store.shutdown().unwrap();

    let store = UnleashStore::open(make_config()).unwrap();
    let mut expired = base.clone();
    expired.request_id = RequestId::from_u128(0x8143);
    assert!(matches!(
        store.draft_workflow_from_intent(expired),
        Err(StoreError::IdempotencyWindowExpired { command_id, receipt_id })
            if command_id == base.command_id && receipt_id == first.receipt.receipt_id
    ));
    let snap = store
        .get_workflow_draft_snapshot(DRAFT, PROJECT, None)
        .unwrap();
    assert_eq!(snap.value.revision, Revision::new(2));
    assert_eq!(snap.value.text, updated);
    store.shutdown().unwrap();
}
