// SPDX-License-Identifier: Apache-2.0
//! T-F006-010 : conservation d’un brouillon texte par le parcours IPC public.
//! T-F006-007 : relecture du rapport de validation et du digest normalisé retenu.
//! T-F006-002/007 : validation d’un brouillon invalide avec réutilisation du catalogue.
//! T-F006-004 : typage d’une garde liée à un catalogue projet publié.
//! T-F006-009 vérifie la publication de la version exacte issue du rapport réel.

#[expect(
    clippy::unwrap_used,
    reason = "Les fixtures Store partagées exigent leurs données de préparation"
)]
#[path = "../../unleash-store/tests/support/workflow_run.rs"]
mod workflow_run;

use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use serde_json::{Map, Value, json};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{
    ActorId, AgentLevel, CommandId, DraftId, MissionId, ProjectId, RequestId, Revision, RunId,
    Sequence, Sha256Digest,
};
use unleash_platform::{current_boot_identity, effective_uid};
use unleash_protocol::workflow_validation::{
    WorkflowDiagnosticSeverity, WorkflowValidationBounds, WorkflowValidationProfile,
    WorkflowValidationStatus,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, CreateRunSource, ErrorCode, EventCausation,
    EventCausationKind, EventCursor, ProtocolVersion, QueryEnvelope, QueryResponse, ReasonCode,
    ReceiptState, Sensitivity, WorkflowValidationProjection, canonical_sha256, canonicalize_to_vec,
};
use unleash_store::{
    AggregateKind, CallerAuthority, CallerRole, CommandMutation, CommitCommandRequest,
    EventAppendSpec, PrepareObjectRequest, ReadEventsOutcome, StoreConfig, UnleashStore,
    WorkflowValidationRegistryScope,
};
use unleash_testkit::local_test_dir;

const DRAFT_TEXT: &str = "{\r\n  \"nom\": \"été\",\r\n  \"nom\": \"deux\"\r\n}\r\n";
const DRAFT_HASH: &str = "sha256:14d14d88e93a53254026a0c0adfaf3db12ef7cb681b1b6c8711b4316755b21e6";

#[allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "La fixture doit échouer si le daemon ou le client ne démarre pas"
)]
async fn start(config: DaemonConfig) -> (DaemonHandle, UnleashClient) {
    let DaemonStartOutcome::Started(daemon) = UnleashDaemon::start(config).await.unwrap() else {
        panic!("daemon attendu démarré");
    };
    let client = UnleashClient::connect(ClientConfig::new(
        daemon.socket_path().to_owned(),
        ClientKind::Cli,
        "0.1.0",
    ))
    .await
    .unwrap();
    (daemon, client)
}

/// Attend l'effet observable d'un `CreateProject` reçu `Accepted` : le projet lisible par une
/// requête, dans un délai borné, avant toute commande qui le concerne.
async fn wait_for_readable_project(
    client: &mut UnleashClient,
    project: ProjectId,
    request: u128,
) -> bool {
    let query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(request),
        query_type: "GetProject".to_owned(),
        project_id: Some(project),
        payload: Map::new(),
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while client.query(&query).await.is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .is_ok()
}

#[allow(
    clippy::unwrap_used,
    reason = "La création des projets est un prérequis de la fixture"
)]
async fn create_project(client: &mut UnleashClient, project: ProjectId, id: u128) {
    let command = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: Some(project),
        aggregate_id: project.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: "CreateProject".to_owned(),
        payload: serde_json::from_value(json!({"name": format!("F006-{id}"), "weight": 1}))
            .unwrap(),
    };
    let receipt = client.send_command(&command).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert!(
        wait_for_readable_project(client, project, id + 0x100).await,
        "le projet devient lisible"
    );
}

#[tokio::test]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "Les assertions vérifient les valeurs et les champs de la fixture IPC"
)]
async fn t_f006_010_manual_draft_preserves_utf8_and_project_across_restart() {
    let rdv = local_test_dir("f006-draft-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("f006-draft-data").unwrap();
    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let (daemon, mut client) = start(config.clone()).await;
    let authority = client.hello().authority_generation;
    let epoch = client.hello().daemon_epoch;
    let project = ProjectId::from_u128(0x6610);
    let other_project = ProjectId::from_u128(0x6611);
    create_project(&mut client, project, 0x6620).await;
    create_project(&mut client, other_project, 0x6621).await;

    let mut create: CommandEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-create-workflow-text-draft.json"
    ))
    .unwrap();
    create.authority_generation = authority;
    create.project_id = Some(project);
    create.payload = serde_json::from_value(json!({
        "source": {"kind": "text", "text": DRAFT_TEXT}
    }))
    .unwrap();
    let receipt = client.send_command(&create).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(receipt.aggregate_id, create.aggregate_id);
    assert_eq!(receipt.new_revision, Revision::new(1));

    let mut query: QueryEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-get-workflow-draft-query.json"
    ))
    .unwrap();
    query.project_id = Some(project);
    assert_eq!(
        query.payload.get("draft_id"),
        Some(&json!(create.aggregate_id))
    );
    let before = client.query(&query).await.unwrap();
    let mut expected: Value = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-get-workflow-text-draft-response.json"
    ))
    .unwrap();
    expected["result"]["project_id"] = json!(project);
    expected["result"]["draft_id"] = json!(create.aggregate_id);
    expected["result"]["revision"] = json!(receipt.new_revision);
    expected["result"]["text"] = json!(DRAFT_TEXT);
    expected["result"]["text_hash"] = json!(DRAFT_HASH);
    assert_eq!(before.result, expected["result"]);
    assert_eq!(
        before.result["text"].as_str().unwrap().as_bytes(),
        DRAFT_TEXT.as_bytes()
    );
    let before_cursor = before.watermark.unwrap();
    assert_eq!(before_cursor.stream_id, receipt.event_cursor.stream_id);
    assert!(before_cursor.sequence >= receipt.event_cursor.sequence);

    drop(client);
    daemon.shutdown_graceful("F006 restart").await.unwrap();
    drop(daemon);
    let (daemon, mut client) = start(config).await;
    assert_eq!(client.hello().authority_generation, authority);
    assert!(client.hello().daemon_epoch > epoch);
    query.request_id = RequestId::from_u128(0x6622);
    let after = client.query(&query).await.unwrap();
    assert_eq!(after.result, before.result);
    let after_cursor = after.watermark.unwrap();
    assert_eq!(after_cursor.stream_id, before_cursor.stream_id);
    assert!(after_cursor.sequence >= before_cursor.sequence);

    // L’acteur possède accès aux deux projets ; seul le projet du brouillon change.
    query.project_id = Some(other_project);
    query.request_id = RequestId::from_u128(0x6623);
    let error = client.query(&query).await.unwrap_err();
    assert!(matches!(
        error,
        ClientError::Remote(ref e)
            if e.code == ErrorCode::NotFoundOrHidden
    ));
    query.project_id = Some(project);
    query.request_id = RequestId::from_u128(0x6624);
    assert_eq!(client.query(&query).await.unwrap().result, before.result);
    drop(client);
    daemon.shutdown_graceful("F006 done").await.unwrap();
}

// T-F006-010 / REQ-COMP-010 : une source absente ne crée aucun brouillon.
#[tokio::test]
#[allow(
    clippy::unwrap_used,
    reason = "Le test vérifie les refus IPC d’une fixture isolée"
)]
async fn t_f006_010_missing_workflow_version_refuses_draft_creation() {
    let rendezvous = local_test_dir("f006-missing-version-rdv").unwrap();
    tokio::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))
        .await
        .unwrap();
    let data = local_test_dir("f006-missing-version-data").unwrap();
    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let (daemon, mut client) = start(config).await;
    let project = ProjectId::from_u128(0x6640);
    create_project(&mut client, project, 0x6641).await;

    let mut create: CommandEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-create-workflow-text-draft.json"
    ))
    .unwrap();
    create.request_id = RequestId::from_u128(0x6642);
    create.command_id = CommandId::from_u128(0x6643);
    create.authority_generation = client.hello().authority_generation;
    create.project_id = Some(project);
    create.aggregate_id = uuid::Uuid::from_u128(0x6644);
    create.expected_revision = Revision::INITIAL;
    create.payload = serde_json::from_value(json!({
        "source": {
            "kind": "workflow_version",
            "id": "workflow.merge-only",
            "version": 1,
            "digest": "sha256:5e0309449c265a65e65653567f52a97dc32ed9851dc79eb85a0ed7ebcc03ae79"
        }
    }))
    .unwrap();
    let error = client.send_command(&create).await.unwrap_err();
    assert!(
        matches!(
            error,
            ClientError::Remote(ref e) if e.code == ErrorCode::NotFoundOrHidden
        ),
        "CreateWorkflowDraft attend NotFoundOrHidden pour la source absente, reçu {error:?}"
    );

    let mut query: QueryEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-get-workflow-draft-query.json"
    ))
    .unwrap();
    query.request_id = RequestId::from_u128(0x6645);
    query.project_id = Some(project);
    query.payload = serde_json::from_value(json!({"draft_id": create.aggregate_id})).unwrap();
    let error = client.query(&query).await.unwrap_err();
    assert!(
        matches!(
            error,
            ClientError::Remote(ref e) if e.code == ErrorCode::NotFoundOrHidden
        ),
        "GetWorkflowDraft attend NotFoundOrHidden après le refus, reçu {error:?}"
    );

    drop(client);
    daemon
        .shutdown_graceful("F006 missing version refused")
        .await
        .unwrap();
}

const VALIDATION_TEXT: &str = include_str!("../../../.claude/examples/merge-only-workflow.json");

#[expect(
    clippy::unwrap_used,
    reason = "La création du brouillon texte est un prérequis de la validation"
)]
async fn create_validation_text_draft(
    client: &mut UnleashClient,
    project: ProjectId,
    text: &str,
) -> CommandReceipt {
    let mut create: CommandEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-create-workflow-text-draft.json"
    ))
    .unwrap();
    create.authority_generation = client.hello().authority_generation;
    create.project_id = Some(project);
    create.payload =
        serde_json::from_value(json!({"source": {"kind": "text", "text": text}})).unwrap();
    let receipt = client.send_command(&create).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(receipt.aggregate_id, create.aggregate_id);
    assert_eq!(receipt.new_revision, Revision::new(1));
    receipt
}

#[expect(
    clippy::unwrap_used,
    reason = "La fixture de relecture engage le brouillon avant la fermeture du daemon"
)]
async fn prepare_validation_draft(
    config: DaemonConfig,
    project: ProjectId,
    other_project: ProjectId,
) -> DraftId {
    let (daemon, mut client) = start(config).await;
    create_project(&mut client, project, 0x6701).await;
    create_project(&mut client, other_project, 0x6702).await;
    let receipt = create_validation_text_draft(&mut client, project, VALIDATION_TEXT).await;
    drop(client);
    daemon
        .shutdown_graceful("F006 draft retained")
        .await
        .unwrap();
    DraftId::from_uuid(receipt.aggregate_id)
}

#[expect(
    clippy::unwrap_used,
    reason = "La fixture retient le résultat valide de l’exemple wire et son contenu exact"
)]
fn normalized_validation_fixture(
    project: ProjectId,
    draft_id: DraftId,
) -> (WorkflowValidationProjection, Vec<u8>, Vec<u8>) {
    // Le banc fournit les octets JCS et le manifeste du rapport.
    let definition: Value = serde_json::from_str(VALIDATION_TEXT).unwrap();
    let normalized = canonicalize_to_vec(&definition).unwrap();
    let normalized_digest = Sha256Digest::from_bytes(&normalized);
    let manifest = canonicalize_to_vec(&json!({
        "schema_version": 1,
        "profiles": ["unleash.workflow.v1"],
    }))
    .unwrap();
    let example: QueryResponse = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-get-workflow-validation-valid-response.json"
    ))
    .unwrap();
    let mut report: WorkflowValidationProjection = serde_json::from_value(example.result).unwrap();
    report.project_id = project;
    report.draft_id = draft_id;
    report.draft_revision = Revision::new(1);
    report.draft_digest = Sha256Digest::from_bytes(VALIDATION_TEXT.as_bytes());
    report.catalogue_snapshot_ref.digest = Sha256Digest::from_bytes(&manifest);
    report.normalized_digest = Some(normalized_digest);
    assert_ne!(report.draft_digest, normalized_digest);
    (report, normalized, manifest)
}

#[expect(
    clippy::unwrap_used,
    reason = "La fixture SQLite reprend l’identité locale du daemon de test"
)]
fn validation_store_config(data_root: &Path) -> StoreConfig {
    let mut config = StoreConfig::new(data_root);
    config.owner_uid = effective_uid();
    current_boot_identity()
        .unwrap()
        .as_str()
        .clone_into(&mut config.boot_identity);
    config
}

#[expect(
    clippy::unwrap_used,
    reason = "Le banc engage un rapport et vérifie le CAS avant toute relecture IPC"
)]
fn commit_normalized_validation_fixture(
    data_root: &Path,
    project: ProjectId,
    draft_id: DraftId,
) -> (Value, CommandReceipt) {
    let store = UnleashStore::open(validation_store_config(data_root)).unwrap();

    let (report, normalized, manifest) = normalized_validation_fixture(project, draft_id);
    let normalized_digest = report.normalized_digest.unwrap();
    let expected = serde_json::to_value(&report).unwrap();
    let report_id = report.validation_report_id;
    let result_ref = format!("workflow-validation:{report_id}");
    let report_kind = AggregateKind::WorkflowValidationReport;
    let prepared = store
        .prepare_object(PrepareObjectRequest {
            object_hash: normalized_digest,
            byte_length: u64::try_from(normalized.len()).unwrap(),
            media_type: "application/json".to_owned(),
            owner_kind: report_kind.as_str().to_owned(),
            owner_id: report_id.to_string(),
        })
        .unwrap();
    store
        .write_prepared_object_bytes(&prepared, &normalized)
        .unwrap();

    let mut validate: CommandEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-validate-workflow-draft.json"
    ))
    .unwrap();
    validate.authority_generation = store.active_authority_generation().unwrap();
    validate.project_id = Some(project);
    validate.payload = serde_json::from_value(json!({
        "draft_id": draft_id,
        "draft_revision": report.draft_revision,
        "catalogue_snapshot_ref": null,
    }))
    .unwrap();
    let event = EventAppendSpec {
        event_type: "WorkflowValidationFixtureCommitted".to_owned(),
        aggregate_type: report_kind,
        aggregate_id: report_id,
        aggregate_revision: Revision::new(1),
        project_id: Some(project),
        correlation_id: validate.request_id.as_uuid(),
        causation_kind: EventCausationKind::Command,
        causation_id: None,
        payload: Map::new(),
        sensitivity: Sensitivity::Project,
        outbox_destinations: Vec::new(),
    };
    let request = CommitCommandRequest {
        actor_id: ActorId::new(format!("uid:{}", effective_uid())).unwrap(),
        envelope: validate,
        target_aggregate: report_kind,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: Some(result_ref.clone()),
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::RecordWorkflowValidation {
            report: Box::new(report),
            catalogue_manifest_jcs: manifest,
        },
        events: vec![event],
        capacity_reservations: Vec::new(),
        budget_reservations: Vec::new(),
    };
    let receipt = store
        .record_workflow_validation_with_normalized_object(request, prepared)
        .unwrap()
        .receipt()
        .clone();
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(receipt.aggregate_id, report_id);
    assert_eq!(receipt.new_revision, Revision::new(1));
    assert_eq!(receipt.result_ref, Some(result_ref));
    assert_eq!(
        store.read_verified_object_bytes(normalized_digest).unwrap(),
        normalized
    );
    store.shutdown().unwrap();
    (expected, receipt)
}

#[tokio::test]
async fn t_f006_007_reads_retained_normalized_report_after_restart() {
    let rendezvous = local_test_dir("f006-validation-read-rdv").unwrap();
    tokio::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))
        .await
        .unwrap();
    let data = local_test_dir("f006-validation-read-data").unwrap();
    let data_root = data.path().to_path_buf();
    let config = DaemonConfig {
        data_root: Some(data_root.clone()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let project = ProjectId::from_u128(0x6703);
    let other_project = ProjectId::from_u128(0x6704);
    let draft_id = prepare_validation_draft(config.clone(), project, other_project).await;
    let (expected, receipt) = tokio::task::spawn_blocking(move || {
        commit_normalized_validation_fixture(&data_root, project, draft_id)
    })
    .await
    .unwrap();

    let mut query: QueryEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-get-workflow-validation-query.json"
    ))
    .unwrap();
    query.project_id = Some(project);
    assert_eq!(
        query.payload.get("validation_report_id"),
        Some(&json!(receipt.aggregate_id))
    );
    let (daemon, mut client) = start(config.clone()).await;
    let epoch = client.hello().daemon_epoch;
    let before = client.query(&query).await;
    drop(client);
    daemon
        .shutdown_graceful("F006 validation restart")
        .await
        .unwrap();
    drop(daemon);
    let before = before.unwrap();
    assert_eq!(before.result, expected);
    let before_cursor = before.watermark.unwrap();
    assert_eq!(before_cursor.stream_id, receipt.event_cursor.stream_id);
    assert!(before_cursor.sequence >= receipt.event_cursor.sequence);

    let (daemon, mut client) = start(config).await;
    let restarted_epoch = client.hello().daemon_epoch;
    query.request_id = RequestId::from_u128(0x6705);
    let after = client.query(&query).await;
    // Le principal de la fixture a accès aux deux projets. Seul le projet de la requête change.
    query.project_id = Some(other_project);
    query.request_id = RequestId::from_u128(0x6706);
    let hidden = client.query(&query).await;
    drop(client);
    daemon
        .shutdown_graceful("F006 validation read")
        .await
        .unwrap();

    assert!(restarted_epoch > epoch);
    let after = after.unwrap();
    assert_eq!(after.result, expected);
    let after_cursor = after.watermark.unwrap();
    assert_eq!(after_cursor.stream_id, before_cursor.stream_id);
    assert!(after_cursor.sequence >= before_cursor.sequence);
    assert!(
        matches!(
            &hidden,
            Err(ClientError::Remote(error)) if error.code == ErrorCode::NotFoundOrHidden
        ),
        "Le rapport doit rester caché dans le second projet autorisé, reçu {hidden:?}"
    );
}

fn validation_report_query(
    project: ProjectId,
    report_id: uuid::Uuid,
    request: u128,
) -> QueryEnvelope {
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(request),
        query_type: "GetWorkflowValidation".to_owned(),
        project_id: Some(project),
        payload: Map::from_iter([("validation_report_id".to_owned(), json!(report_id))]),
    }
}

#[expect(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "Le témoin attend l’engagement et la lecture du rapport du brouillon"
)]
async fn validate_and_read_report(
    client: &mut UnleashClient,
    validate: &CommandEnvelope,
    query: &QueryEnvelope,
) -> QueryResponse {
    let receipt = client
        .send_command(validate)
        .await
        .expect("ValidateWorkflowDraft doit engager le rapport du brouillon");
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(receipt.command_id, validate.command_id);
    assert_eq!(receipt.aggregate_id, validate.aggregate_id);
    assert_eq!(receipt.new_revision, Revision::new(1));
    assert_eq!(
        receipt.result_ref,
        Some(format!("workflow-validation:{}", validate.aggregate_id))
    );

    let response = client.query(query).await.unwrap();
    let cursor = response.watermark.unwrap();
    assert_eq!(cursor.stream_id, receipt.event_cursor.stream_id);
    assert!(cursor.sequence >= receipt.event_cursor.sequence);
    response
}

#[tokio::test]
async fn t_f006_007_validation_persists_invalid_draft_and_reuses_exact_catalogue() {
    const INVALID_TEXT: &str = "{\n  \"schema_version\": \"unleash.workflow.v1\"";
    let syntax_error = serde_json::from_str::<Value>(INVALID_TEXT).unwrap_err();
    assert!(syntax_error.is_eof());

    let rendezvous = local_test_dir("f006-validate-rdv").unwrap();
    tokio::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))
        .await
        .unwrap();
    let data = local_test_dir("f006-validate-data").unwrap();
    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let (daemon, mut client) = start(config.clone()).await;
    let authority = client.hello().authority_generation;
    let epoch = client.hello().daemon_epoch;
    let project = ProjectId::from_u128(0x6710);
    create_project(&mut client, project, 0x6711).await;

    let created = create_validation_text_draft(&mut client, project, INVALID_TEXT).await;
    let draft_id = DraftId::from_uuid(created.aggregate_id);

    let mut validate: CommandEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-validate-workflow-draft.json"
    ))
    .unwrap();
    validate.authority_generation = authority;
    validate.project_id = Some(project);
    validate.payload = serde_json::from_value(json!({
        "draft_id": draft_id,
        "draft_revision": created.new_revision,
        "catalogue_snapshot_ref": null,
    }))
    .unwrap();

    let mut query = validation_report_query(project, validate.aggregate_id, 0x6712);
    let before = validate_and_read_report(&mut client, &validate, &query).await;
    let before_cursor = before.watermark.unwrap();
    let report: WorkflowValidationProjection =
        serde_json::from_value(before.result.clone()).unwrap();
    assert_eq!(report.validation_report_id, validate.aggregate_id);
    assert_eq!(report.project_id, project);
    assert_eq!(report.draft_id, draft_id);
    assert_eq!(report.draft_revision, created.new_revision);
    assert_eq!(
        report.draft_digest,
        Sha256Digest::from_bytes(INVALID_TEXT.as_bytes())
    );
    assert_eq!(report.status, WorkflowValidationStatus::Invalid);
    assert!(report.normalized_digest.is_none());
    assert!(!report.diagnostics_truncated);
    assert!(report.diagnostics.iter().any(|diagnostic| {
        diagnostic.code == "InvalidSyntax"
            && diagnostic.severity == WorkflowDiagnosticSeverity::Error
            && diagnostic.pointer.is_empty()
    }));
    assert_eq!(report.catalogue_snapshot_ref.schema_version, 1);

    drop(client);
    daemon
        .shutdown_graceful("F006 invalid validation restart")
        .await
        .unwrap();
    drop(daemon);
    let (daemon, mut client) = start(config).await;
    assert_eq!(client.hello().authority_generation, authority);
    assert!(client.hello().daemon_epoch > epoch);
    query.request_id = RequestId::from_u128(0x6713);
    let after = client.query(&query).await.unwrap();
    assert_eq!(after.result, before.result);
    let after_cursor = after.watermark.unwrap();
    assert_eq!(after_cursor.stream_id, before_cursor.stream_id);
    assert!(after_cursor.sequence >= before_cursor.sequence);
    let retained: WorkflowValidationProjection = serde_json::from_value(after.result).unwrap();

    validate.request_id = RequestId::from_u128(0x6714);
    validate.command_id = CommandId::from_u128(0x6715);
    validate.aggregate_id = uuid::Uuid::from_u128(0x6716);
    validate.payload = serde_json::from_value(json!({
        "draft_id": draft_id,
        "draft_revision": created.new_revision,
        "catalogue_snapshot_ref": retained.catalogue_snapshot_ref,
    }))
    .unwrap();

    let query = validation_report_query(project, validate.aggregate_id, 0x6717);
    let response = validate_and_read_report(&mut client, &validate, &query).await;
    let repeated_report: WorkflowValidationProjection =
        serde_json::from_value(response.result).unwrap();
    assert_eq!(
        repeated_report,
        WorkflowValidationProjection {
            validation_report_id: validate.aggregate_id,
            ..retained
        }
    );

    drop(client);
    daemon
        .shutdown_graceful("F006 invalid validation retained")
        .await
        .unwrap();
}

#[expect(
    clippy::unwrap_used,
    reason = "Le témoin doit identifier le rapport engagé pour les octets de chaque révision"
)]
async fn validate_manual_draft_revision(
    client: &mut UnleashClient,
    draft: &CommandEnvelope,
    revision: Revision,
    text: &str,
    id: u128,
) -> (QueryEnvelope, Value) {
    let validate = CommandEnvelope {
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        aggregate_id: uuid::Uuid::from_u128(id),
        expected_revision: Revision::INITIAL,
        command_type: "ValidateWorkflowDraft".to_owned(),
        payload: serde_json::from_value(json!({
            "draft_id": draft.aggregate_id,
            "draft_revision": revision,
            "catalogue_snapshot_ref": null,
        }))
        .unwrap(),
        ..draft.clone()
    };
    let project = draft.project_id.unwrap();
    let query = validation_report_query(project, validate.aggregate_id, id + 1);
    let response = validate_and_read_report(client, &validate, &query).await;
    let report: WorkflowValidationProjection =
        serde_json::from_value(response.result.clone()).unwrap();
    assert_eq!(report.validation_report_id, validate.aggregate_id);
    assert_eq!(report.project_id, project);
    assert_eq!(report.draft_id.as_uuid(), draft.aggregate_id);
    assert_eq!(report.draft_revision, revision);
    assert_eq!(
        report.draft_digest,
        Sha256Digest::from_bytes(text.as_bytes())
    );
    assert_eq!(report.status, WorkflowValidationStatus::Invalid);
    assert!(report.normalized_digest.is_none());
    assert!(report.diagnostics.iter().any(|diagnostic| {
        diagnostic.code == "InvalidSyntax"
            && diagnostic.severity == WorkflowDiagnosticSeverity::Error
            && diagnostic.pointer.is_empty()
    }));
    (query, response.result)
}

#[expect(
    clippy::unwrap_used,
    reason = "La révision lue doit correspondre aux octets engagés par le reçu"
)]
async fn read_saved_manual_draft(
    client: &mut UnleashClient,
    query: &QueryEnvelope,
    receipt: &CommandReceipt,
    text: &str,
) -> EventCursor {
    let snapshot = client.query(query).await.unwrap();
    assert_eq!(
        snapshot.result,
        json!({
            "project_id": query.project_id,
            "draft_id": receipt.aggregate_id,
            "revision": receipt.new_revision,
            "text": text,
            "text_hash": Sha256Digest::from_bytes(text.as_bytes()),
        })
    );
    let read_text = snapshot.result.get("text").and_then(Value::as_str).unwrap();
    assert_eq!(read_text.as_bytes(), text.as_bytes());
    let cursor = snapshot.watermark.unwrap();
    assert_eq!(cursor.stream_id, receipt.event_cursor.stream_id);
    assert!(cursor.sequence >= receipt.event_cursor.sequence);
    cursor
}

#[tokio::test]
async fn t_f006_010_save_preserves_manual_draft_after_restart() {
    const INITIAL_TEXT: &str = "{\r\n  \"nom\": \"été\"";
    const SAVED_TEXT: &str = " {\r\n    \"nom\" : \"ébauche révisée\",\r\n  ";
    let rendezvous = local_test_dir("f006-save-rdv").unwrap();
    std::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("f006-save-data").unwrap();
    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let (daemon, mut client) = start(config.clone()).await;
    let epoch = client.hello().daemon_epoch;
    let project = ProjectId::from_u128(0x67e0);
    create_project(&mut client, project, 0x67e1).await;
    let draft = create_validation_text_draft(&mut client, project, INITIAL_TEXT).await;
    let save = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x67e2),
        command_id: CommandId::from_u128(0x67e2),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: Some(project),
        aggregate_id: draft.aggregate_id,
        expected_revision: draft.new_revision,
        command_type: "SaveWorkflowDraft".to_owned(),
        payload: Map::from_iter([("text".to_owned(), json!(SAVED_TEXT))]),
    };
    let (mut first_query, first_report) =
        validate_manual_draft_revision(&mut client, &save, Revision::new(1), INITIAL_TEXT, 0x67e4)
            .await;

    let saved = client
        .send_command(&save)
        .await
        .expect("SaveWorkflowDraft doit engager la révision suivante du brouillon");
    assert_eq!(saved.state, ReceiptState::Completed);
    assert_eq!(saved.command_id, save.command_id);
    assert_eq!(saved.aggregate_id, draft.aggregate_id);
    assert_eq!(saved.new_revision, Revision::new(2));

    let mut draft_query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x67e6),
        query_type: "GetWorkflowDraft".to_owned(),
        project_id: Some(project),
        payload: Map::from_iter([("draft_id".to_owned(), json!(draft.aggregate_id))]),
    };
    let before_cursor =
        read_saved_manual_draft(&mut client, &draft_query, &saved, SAVED_TEXT).await;

    let stale = CommandEnvelope {
        request_id: RequestId::from_u128(0x67e7),
        command_id: CommandId::from_u128(0x67e7),
        payload: Map::from_iter([("text".to_owned(), json!("Texte concurrent"))]),
        ..save.clone()
    };
    let error = client.send_command(&stale).await.unwrap_err();
    assert!(
        matches!(&error, ClientError::Remote(ipc) if ipc.code == ErrorCode::RevisionConflict),
        "Une sauvegarde depuis la révision 1 doit être refusée, reçu {error:?}"
    );
    draft_query.request_id = RequestId::from_u128(0x67e8);
    let _ = read_saved_manual_draft(&mut client, &draft_query, &saved, SAVED_TEXT).await;
    first_query.request_id = RequestId::from_u128(0x67e9);
    assert_eq!(
        client.query(&first_query).await.unwrap().result,
        first_report
    );
    let (second_query, second_report) =
        validate_manual_draft_revision(&mut client, &save, Revision::new(2), SAVED_TEXT, 0x67ea)
            .await;

    drop(client);
    daemon
        .shutdown_graceful("F006 saved draft restart")
        .await
        .unwrap();
    drop(daemon);
    let (daemon, mut client) = start(config).await;
    assert_eq!(
        client.hello().authority_generation,
        save.authority_generation
    );
    assert!(client.hello().daemon_epoch > epoch);
    draft_query.request_id = RequestId::from_u128(0x67ec);
    let after_cursor = read_saved_manual_draft(&mut client, &draft_query, &saved, SAVED_TEXT).await;
    assert_eq!(after_cursor.stream_id, before_cursor.stream_id);
    assert!(after_cursor.sequence >= before_cursor.sequence);
    assert_eq!(client.send_command(&save).await.unwrap(), saved);
    draft_query.request_id = RequestId::from_u128(0x67ed);
    let _ = read_saved_manual_draft(&mut client, &draft_query, &saved, SAVED_TEXT).await;
    for (mut query, report, request_id) in [
        (first_query, first_report, 0x67ee),
        (second_query, second_report, 0x67ef),
    ] {
        query.request_id = RequestId::from_u128(request_id);
        assert_eq!(client.query(&query).await.unwrap().result, report);
    }
    drop(client);
    daemon
        .shutdown_graceful("F006 saved draft retained")
        .await
        .unwrap();
}

#[tokio::test]
async fn t_f006_validation_reports_unavailable_semantic_pass() {
    let rendezvous = local_test_dir("f006-semantic-rdv").unwrap();
    tokio::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))
        .await
        .unwrap();
    let data = local_test_dir("f006-semantic-data").unwrap();
    let (daemon, mut client) = start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    })
    .await;
    let project = ProjectId::from_u128(0x6720);
    create_project(&mut client, project, 0x6721).await;
    assert!(serde_json::from_str::<Value>(VALIDATION_TEXT).is_ok());
    let draft = create_validation_text_draft(&mut client, project, VALIDATION_TEXT).await;

    let mut validate: CommandEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-validate-workflow-draft.json"
    ))
    .unwrap();
    validate.project_id = Some(project);
    validate.authority_generation = client.hello().authority_generation;
    validate.payload = serde_json::from_value(json!({
        "draft_id": draft.aggregate_id,
        "draft_revision": draft.new_revision,
        "catalogue_snapshot_ref": null,
    }))
    .unwrap();
    let refused = client.send_command(&validate).await;
    let query = validation_report_query(project, validate.aggregate_id, 0x6722);
    let report = client.query(&query).await;

    drop(client);
    daemon
        .shutdown_graceful("F006 semantic validation unavailable")
        .await
        .unwrap();
    assert!(
        matches!(
            &report,
            Err(ClientError::Remote(error)) if error.code == ErrorCode::NotFoundOrHidden
        ),
        "Le refus doit laisser l’UUID de rapport absent, reçu {report:?}"
    );
    assert!(
        matches!(
            &refused,
            Err(ClientError::Remote(error))
                if error.code == ErrorCode::CapabilityDenied
                    && error.reason_code == Some(ReasonCode::CapabilityUnavailable)
        ),
        "Le JSON bien formé doit recevoir CapabilityDenied/CAPABILITY_UNAVAILABLE, reçu {refused:?}"
    );
}

#[expect(
    clippy::unwrap_used,
    reason = "Le rôle et son skill exact doivent être publiés dans le projet de la fixture"
)]
fn prepare_published_validation_catalogue(
    config: StoreConfig,
) -> (ProjectId, [(&'static str, Sha256Digest); 2]) {
    let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
    let (fixture, command, _) = workflow_run::prepare(config, actor, AgentLevel::N, |_, _, _| {});
    let project = command.project_id.unwrap();
    let entries = fixture
        .store
        .read_workflow_validation_registry_entries(project)
        .unwrap();
    let expected = [
        ("role", "role.fixture", "role-v1"),
        ("skill", "skill.fixture", "skill-v1"),
    ]
    .map(|(kind, id, revision)| {
        let entry = entries
            .iter()
            .find(|entry| {
                entry.entry_kind == kind
                    && entry.scope == WorkflowValidationRegistryScope::Project(project)
                    && entry.entry_id.as_str() == id
                    && entry.version == 1
                    && entry.registry_version_id.as_str() == revision
            })
            .unwrap();
        (revision, entry.content_hash)
    });
    fixture.store.shutdown().unwrap();
    (project, expected)
}

fn manifest_contains_version(manifest: &Value, revision: &str, digest: &str) -> bool {
    match manifest {
        Value::Object(entry) => {
            let has_value = |expected| entry.values().any(|value| value.as_str() == Some(expected));
            (has_value(revision) && has_value(digest))
                || entry
                    .values()
                    .any(|child| manifest_contains_version(child, revision, digest))
        }
        Value::Array(entries) => entries
            .iter()
            .any(|entry| manifest_contains_version(entry, revision, digest)),
        _ => false,
    }
}

#[tokio::test]
async fn t_f006_validation_compiles_against_published_catalogue() {
    let rendezvous = local_test_dir("f006-compiler-rdv").unwrap();
    tokio::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))
        .await
        .unwrap();
    let data = local_test_dir("f006-compiler-data").unwrap();
    let store_config = validation_store_config(data.path());
    let publication_config = store_config.clone();
    let (project, expected_versions) = tokio::task::spawn_blocking(move || {
        prepare_published_validation_catalogue(publication_config)
    })
    .await
    .unwrap();

    let mut definition: Value = serde_json::from_str(VALIDATION_TEXT).unwrap();
    let develop = definition.pointer("/body/steps/0").unwrap().clone();
    *definition.get_mut("body").unwrap() = develop;
    *definition.get_mut("bindings").unwrap() = json!({
        "developer": {"mode": "fixed", "role": {"id": "role.fixture", "version": 1}}
    });
    *definition.pointer_mut("/completion/success_when").unwrap() =
        json!({"op": "eq", "path": "/results/develop/status", "value": 1});
    let draft_text = serde_json::to_string(&definition).unwrap();

    let (daemon, mut client) = start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    })
    .await;
    let draft = create_validation_text_draft(&mut client, project, &draft_text).await;
    let mut validate: CommandEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-validate-workflow-draft.json"
    ))
    .unwrap();
    validate.authority_generation = client.hello().authority_generation;
    validate.project_id = Some(project);
    validate.payload = serde_json::from_value(json!({
        "draft_id": draft.aggregate_id,
        "draft_revision": draft.new_revision,
        "catalogue_snapshot_ref": null,
    }))
    .unwrap();
    let query = validation_report_query(project, validate.aggregate_id, 0x6730);
    let response = validate_and_read_report(&mut client, &validate, &query).await;
    let report: WorkflowValidationProjection = serde_json::from_value(response.result).unwrap();

    assert_eq!(report.validation_report_id, validate.aggregate_id);
    assert_eq!(report.project_id, project);
    assert_eq!(report.draft_id, DraftId::from_uuid(draft.aggregate_id));
    assert_eq!(report.draft_revision, draft.new_revision);
    assert_eq!(
        report.draft_digest,
        Sha256Digest::from_bytes(draft_text.as_bytes())
    );
    assert_eq!(report.status, WorkflowValidationStatus::Invalid);
    assert!(report.normalized_digest.is_none());
    assert!(
        report.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "IncompatibleOutput"
                && diagnostic.severity == WorkflowDiagnosticSeverity::Error
                && diagnostic.pointer == "/completion/success_when/path"
        }),
        "Le compilateur doit refuser la comparaison du statut textuel à un entier, reçu {report:?}"
    );

    drop(client);
    daemon
        .shutdown_graceful("F006 compiler catalogue retained")
        .await
        .unwrap();
    drop(daemon);
    let reference = report.catalogue_snapshot_ref;
    let manifest_bytes = tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(store_config).unwrap();
        let retained = store
            .get_workflow_validation_snapshot(report.validation_report_id, project, None)
            .unwrap()
            .value;
        assert_eq!(retained, report);
        let manifest = store
            .read_workflow_validation_catalogue_manifest(project, reference, None)
            .unwrap();
        store.shutdown().unwrap();
        manifest
    })
    .await
    .unwrap();
    assert_eq!(Sha256Digest::from_bytes(&manifest_bytes), reference.digest);
    let manifest: Value = serde_json::from_slice(&manifest_bytes).unwrap();
    for (revision, digest) in expected_versions {
        assert!(
            manifest_contains_version(&manifest, revision, &digest.as_prefixed_str()),
            "Couple durable {revision} / {digest} absent du manifeste {manifest}"
        );
    }
}

// T-F006-003 / REQ-COMP-003 / REQ-COMP-010 : diagnostic local de la révision sauvegardée.
#[tokio::test]
async fn t_f006_003_validation_persists_unknown_node_after_save() {
    const DAEMON_TIMEOUT: Duration = Duration::from_secs(15);

    let rendezvous = local_test_dir("f006-unknown-node-rdv").unwrap();
    tokio::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))
        .await
        .unwrap();
    let data = local_test_dir("f006-unknown-node-data").unwrap();
    let publication = validation_store_config(data.path());
    let (project, _) =
        tokio::task::spawn_blocking(move || prepare_published_validation_catalogue(publication))
            .await
            .unwrap();

    let mut definition = canonical_workflow_fixture();
    *definition
        .pointer_mut("/bindings/developer/role/version")
        .unwrap() = json!(1);
    *definition.pointer_mut("/completion/success_when").unwrap() =
        json!({"op": "eq", "path": "/results/develop/status", "value": "succeeded"});
    let original_text = serde_json::to_string(&definition).unwrap();
    *definition
        .pointer_mut("/completion/success_when/path")
        .unwrap() = json!("/results/missing-step/status");
    let saved_text = serde_json::to_string(&definition).unwrap();
    let saved_digest = Sha256Digest::from_bytes(saved_text.as_bytes());

    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let start_daemon = || tokio::time::timeout(DAEMON_TIMEOUT, start(config.clone()));
    let (daemon, mut client) = start_daemon().await.unwrap();
    let lineage = client.hello().authority_generation;
    let draft = create_validation_text_draft(&mut client, project, &original_text).await;
    let save = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x6731),
        command_id: CommandId::from_u128(0x6731),
        authority_generation: lineage,
        actor_ref: None,
        project_id: Some(project),
        aggregate_id: draft.aggregate_id,
        expected_revision: draft.new_revision,
        command_type: "SaveWorkflowDraft".to_owned(),
        payload: Map::from_iter([("text".to_owned(), json!(&saved_text))]),
    };
    let saved = client.send_command(&save).await.unwrap();
    assert_eq!(saved.state, ReceiptState::Completed);
    assert_eq!(saved.new_revision, Revision::new(2));

    let validate = CommandEnvelope {
        request_id: RequestId::from_u128(0x6732),
        command_id: CommandId::from_u128(0x6732),
        aggregate_id: uuid::Uuid::from_u128(0x6732),
        expected_revision: Revision::INITIAL,
        command_type: "ValidateWorkflowDraft".to_owned(),
        payload: Map::from_iter([
            ("draft_id".to_owned(), json!(draft.aggregate_id)),
            ("draft_revision".to_owned(), json!(saved.new_revision)),
            ("catalogue_snapshot_ref".to_owned(), Value::Null),
        ]),
        ..save
    };
    let mut query = validation_report_query(project, validate.aggregate_id, 0x6733);
    let response = validate_and_read_report(&mut client, &validate, &query).await;
    let cursor = response.watermark.unwrap();
    let report: WorkflowValidationProjection = serde_json::from_value(response.result).unwrap();
    assert_eq!(report.validation_report_id, validate.aggregate_id);
    assert_eq!(report.project_id, project);
    assert_eq!(report.draft_id.as_uuid(), draft.aggregate_id);
    assert_eq!(report.draft_revision, saved.new_revision);
    assert_eq!(report.draft_digest, saved_digest);
    assert_eq!(report.status, WorkflowValidationStatus::Invalid);
    assert!(report.normalized_digest.is_none());
    assert!(!report.diagnostics_truncated);
    assert_eq!(report.diagnostics.len(), 1);
    let diagnostic = report.diagnostics.first().unwrap();
    assert_eq!(diagnostic.code, "UnknownNode");
    assert_eq!(diagnostic.severity, WorkflowDiagnosticSeverity::Error);
    assert_eq!(diagnostic.pointer, "/completion/success_when/path");
    let related = diagnostic.related_node_ids.as_deref().unwrap();
    assert_eq!(related, ["missing-step".to_owned()].as_slice());

    drop(client);
    tokio::time::timeout(DAEMON_TIMEOUT, daemon.shutdown_graceful("restart F006"))
        .await
        .unwrap()
        .unwrap();
    drop(daemon);
    let (daemon, mut client) = start_daemon().await.unwrap();
    assert_eq!(client.hello().authority_generation, lineage);
    query.request_id = RequestId::from_u128(0x6734);
    let response = client.query(&query).await.unwrap();
    let reopened: WorkflowValidationProjection = serde_json::from_value(response.result).unwrap();
    assert_eq!(reopened, report);
    let reopened_cursor = response.watermark.unwrap();
    assert_eq!(reopened_cursor.stream_id, cursor.stream_id);
    assert!(reopened_cursor.sequence >= cursor.sequence);
    drop(client);
    tokio::time::timeout(DAEMON_TIMEOUT, daemon.shutdown_graceful("stop F006"))
        .await
        .unwrap()
        .unwrap();
}

#[expect(
    clippy::unwrap_used,
    reason = "Le profil et la règle de la fixture doivent être canoniques"
)]
fn local_contract_fixture(input: &Value, output: &Value) -> (Value, Value) {
    let rule = json!({
        "id": "output-shape",
        "validator": "json_schema",
        "phase": "completion",
        "severity": "required",
        "on_unknown": "block",
        "parameters": {"target": "output"},
    });
    let sha256 = |value: &Value| canonical_sha256(value).unwrap().hex();
    let profile = json!({
        "schema_version": "unleash.contract-profile.v1",
        "profile_id": "contract.fixture",
        "version": 2,
        "canonicalization": "RFC8785",
        "input_schema_sha256": sha256(input),
        "output_schema_sha256": sha256(output),
        "required_rules": [{"id": "output-shape", "sha256": sha256(&rule)}],
        "allowed_extension_validators": [],
        "execution_versions": {
            "compiler": {"id": "workflow-compiler", "version": 1},
            "evaluator": {"id": "contract-evaluator", "version": 1},
            "validator_catalog": {"id": "validator-catalog", "version": 2},
        },
    });
    let contract = json!({"contract_id": "contract.fixture", "version": 2, "rules": [rule]});
    (contract, profile)
}

fn local_role_fixture(project: ProjectId, principal: &str) -> Value {
    let scope = json!({"kind": "project", "owner_id": project});
    let skill_ref = json!({"id": "skill.fixture", "version": 2, "scope": scope});
    let contract_ref = json!({"id": "contract.fixture", "version": 2, "scope": scope});
    json!({
        "schema_version": "unleash.role.v1",
        "role_id": "role.fixture",
        "version": 2,
        "name": "Validation locale",
        "level": "N",
        "scope": scope,
        "objective": "Décrire une tâche locale sans outil requis",
        "responsibilities": ["Produire une sortie structurée"],
        "entry_skill": skill_ref,
        "skills": [skill_ref],
        "contracts": [contract_ref],
        "model_policy": {
            "policy_ref": {"id": "model-policy.fixture", "version": 1},
            "required_capabilities": [],
            "fallback_allowed": false
        },
        "requested_capabilities": [],
        "permission_constraints": {
            "max_scope_kind": "project",
            "allow_cross_repository": false,
            "allow_delegation": false
        },
        "context_policy": {
            "allowed_sources": ["mission"],
            "max_input_tokens": 4096,
            "include_private_reasoning": false
        },
        "scope_policy": {
            "assignment_required": true,
            "paths_mode": "explicit",
            "worktree_required": false
        },
        "provenance": {
            "author": principal,
            "discovery_receipt_id": "role-v2-discovery",
            "derived_from": []
        },
    })
}

#[expect(
    clippy::unwrap_used,
    reason = "Le catalogue nominal doit contenir les versions exactes publiées"
)]
fn prepare_zero_capability_catalogue(
    config: StoreConfig,
) -> (ProjectId, [(&'static str, Sha256Digest); 3]) {
    let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
    let principal = actor.to_string();
    let (fixture, command, _) = workflow_run::prepare(config, actor, AgentLevel::N, |_, _, _| {});
    let project = command.project_id.unwrap();
    let owner = project.to_string();
    let scope = json!({"kind": "project", "owner_id": project});
    let role = local_role_fixture(project, &principal);
    let input_schema = json!({
        "type": "object",
        "required": ["change_request", "base_snapshot"],
        "properties": {
            "change_request": {"type": "string"},
            "base_snapshot": {"type": "string"}
        },
    });
    let output_schema = json!({
        "type": "object",
        "required": ["ok"],
        "properties": {"ok": {"type": "boolean"}},
    });
    let (contract, profile) = local_contract_fixture(&input_schema, &output_schema);
    let skill = json!({
        "schema_version": "unleash.skill.v1",
        "skill_id": "skill.fixture",
        "version": 2,
        "name": "Forme de sortie locale",
        "description": "Fixture de résultat structuré",
        "scope": scope,
        "instructions": "Produire le booléen demandé par le contrat",
        "input_schema": input_schema,
        "output_schema": output_schema,
        "contract": contract,
        "requested_capabilities": [],
        "tools": [],
        "resources": [],
        "acl": {"read_scopes": ["project"], "requested_grants": []},
        "provenance": {
            "author": principal,
            "source_uri": null,
            "license": "Apache-2.0",
            "discovery_receipt_id": "skill-v2-discovery",
            "derived_from": []
        },
        "evaluation_policy": {"required_checks": ["schema"], "judge_policy": "none"},
    });
    let versions = [
        ("role", "role.fixture", "role-v2", role),
        ("skill", "skill.fixture", "skill-v2", skill),
        ("contract", "contract.fixture", "contract-v2", profile),
    ]
    .map(|(kind, id, revision, document)| {
        let digest = workflow_run::publish_scoped_fixture_version(
            &fixture,
            &principal,
            kind,
            ("project", &owner),
            id,
            (revision, 2),
            &document,
        );
        (revision, digest)
    });
    fixture.store.shutdown().unwrap();
    (project, versions)
}

const VALIDATED_WORKFLOW_ID: &str = "workflow.fixture-published-draft";
const VALIDATED_WORKFLOW_VERSION: u32 = 1;
const PUBLISHED_VERSION_DRAFT: DraftId = DraftId::from_u128(0x6741);

fn published_version_source(digest: Sha256Digest) -> CreateRunSource {
    CreateRunSource::WorkflowVersion {
        id: VALIDATED_WORKFLOW_ID.to_owned(),
        version: VALIDATED_WORKFLOW_VERSION,
        digest,
    }
}

#[expect(
    clippy::unwrap_used,
    reason = "Le témoin construit la publication à partir de son rapport"
)]
fn publication_command(
    client: &UnleashClient,
    report: &WorkflowValidationProjection,
    expected_previous_version: u32,
) -> CommandEnvelope {
    let digest = report.normalized_digest.unwrap();
    let mut publish: CommandEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-publish-workflow-version.json"
    ))
    .unwrap();
    publish.authority_generation = client.hello().authority_generation;
    publish.project_id = Some(report.project_id);
    publish.aggregate_id = report.draft_id.as_uuid();
    publish.expected_revision = report.draft_revision;
    publish.payload = serde_json::from_value(json!({
        "draft_id": report.draft_id,
        "draft_revision": report.draft_revision,
        "validation_report_id": report.validation_report_id,
        "normalized_digest": digest,
        "workflow_id": VALIDATED_WORKFLOW_ID,
        "expected_previous_version": expected_previous_version,
    }))
    .unwrap();
    publish
}

#[expect(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "Le témoin exige un reçu de publication issu du rapport engagé"
)]
async fn publish_validated_workflow(
    client: &mut UnleashClient,
    report: &WorkflowValidationProjection,
) -> CommandReceipt {
    let publish = publication_command(client, report, 0);
    let receipt = client
        .send_command(&publish)
        .await
        .expect("Publier le rapport engagé par ValidateWorkflowDraft");
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(receipt.command_id, publish.command_id);
    assert_eq!(receipt.aggregate_id, publish.aggregate_id);
    let inspected = client
        .get_command_receipt(RequestId::from_u128(0x6742), publish.command_id)
        .await
        .unwrap();
    assert_eq!(inspected.receipt, receipt);
    assert_eq!(inspected.authority_generation, publish.authority_generation);
    receipt
}

#[expect(
    clippy::panic,
    clippy::unwrap_used,
    reason = "Le curseur du reçu doit désigner son événement durable de publication"
)]
fn assert_publication_event(
    store: &UnleashStore,
    project: ProjectId,
    receipt: &CommandReceipt,
    version: u32,
    digest: Sha256Digest,
) -> uuid::Uuid {
    let cursor = receipt.event_cursor;
    let before = Sequence::new(cursor.sequence.as_u64().checked_sub(1).unwrap());
    let publication = store
        .read_events(cursor.stream_id, before, 1, None)
        .unwrap();
    let ReadEventsOutcome::Events { events, .. } = publication else {
        panic!("Le flux du reçu de publication doit rester lisible");
    };
    let [event] = events.as_slice() else {
        panic!("Le reçu doit pointer vers un événement durable de publication");
    };
    assert_eq!(event.event_type, "WorkflowVersionPublished");
    assert_eq!(event.sequence, cursor.sequence);
    assert_eq!(event.project_id, Some(project));
    assert_eq!(event.command_id, Some(receipt.command_id));
    assert_eq!(
        event.causation,
        EventCausation::from_command_receipt(receipt.receipt_id)
    );
    assert_eq!(
        event.payload.get("workflow_id"),
        Some(&json!(VALIDATED_WORKFLOW_ID))
    );
    assert_eq!(event.payload.get("version"), Some(&json!(version)));
    assert_eq!(event.payload.get("normalized_digest"), Some(&json!(digest)));
    assert_eq!(
        receipt.result_ref,
        Some(format!("workflow-version:{}", event.aggregate_id))
    );
    event.aggregate_id
}

#[expect(
    clippy::unwrap_used,
    reason = "Le Store rouvert doit exposer la version publiée exacte"
)]
fn assert_retained_publication(
    store: &UnleashStore,
    report: &WorkflowValidationProjection,
    receipt: &CommandReceipt,
    normalized: &[u8],
) {
    // La dérivation après réouverture exige encore la version publiée exacte.
    let digest = report.normalized_digest.unwrap();
    let source = published_version_source(digest);
    let mut derive: CommandEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-create-workflow-version-draft.json"
    ))
    .unwrap();
    derive.authority_generation = store.active_authority_generation().unwrap();
    derive.project_id = Some(report.project_id);
    derive.aggregate_id = PUBLISHED_VERSION_DRAFT.as_uuid();
    derive.payload = serde_json::from_value(json!({"source": source})).unwrap();
    let caller = CallerAuthority {
        actor_id: ActorId::new(format!("uid:{}", effective_uid())).unwrap(),
        role: CallerRole::HumanOperator,
    };
    let projects = HashSet::from([report.project_id]);
    let outcome = store
        .create_workflow_draft_from_version(derive, caller, Some(&projects))
        .unwrap();
    assert_eq!(outcome.receipt().state, ReceiptState::Completed);

    let snapshot = store
        .get_derived_workflow_draft_snapshot(
            PUBLISHED_VERSION_DRAFT,
            report.project_id,
            Some(&projects),
        )
        .unwrap();
    assert_eq!(snapshot.value.source, source);
    assert_eq!(snapshot.value.draft.project_id, report.project_id);
    assert_eq!(snapshot.value.draft.draft_id, PUBLISHED_VERSION_DRAFT);
    assert_eq!(snapshot.value.draft.revision, Revision::new(1));
    assert_eq!(snapshot.value.draft.text_hash, digest);
    assert_eq!(snapshot.value.draft.text.as_bytes(), normalized);

    let published_key = assert_publication_event(
        store,
        report.project_id,
        receipt,
        VALIDATED_WORKFLOW_VERSION,
        digest,
    );
    let source_version_key: String = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT workflow_version_id FROM workflow_version_drafts
                 WHERE draft_id = ?1 AND project_id = ?2",
                [
                    PUBLISHED_VERSION_DRAFT.to_string(),
                    report.project_id.to_string(),
                ],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(source_version_key, published_key.to_string());
}

#[expect(
    clippy::unwrap_used,
    reason = "Le rapport et ses octets doivent rester lisibles après réouverture du Store"
)]
fn reopen_and_read_validated_workflow(
    config: StoreConfig,
    report: &WorkflowValidationProjection,
    publication: &CommandReceipt,
) -> (Vec<u8>, Vec<u8>) {
    let store = UnleashStore::open(config).unwrap();
    let retained = store
        .get_workflow_validation_snapshot(report.validation_report_id, report.project_id, None)
        .unwrap()
        .value;
    assert_eq!(&retained, report);
    let normalized = store
        .read_verified_object_bytes(retained.normalized_digest.unwrap())
        .unwrap();
    let manifest = store
        .read_workflow_validation_catalogue_manifest(
            retained.project_id,
            retained.catalogue_snapshot_ref,
            None,
        )
        .unwrap();
    assert_retained_publication(&store, report, publication, &normalized);
    store.shutdown().unwrap();
    (normalized, manifest)
}

#[expect(
    clippy::unwrap_used,
    reason = "Le témoin réutilise la première tâche du workflow de référence"
)]
fn canonical_workflow_fixture() -> Value {
    let mut definition: Value = serde_json::from_str(VALIDATION_TEXT).unwrap();
    *definition.get_mut("workflow_id").unwrap() = json!(VALIDATED_WORKFLOW_ID);
    let develop = definition.pointer("/body/steps/0").unwrap().clone();
    *definition.get_mut("body").unwrap() = develop;
    *definition.get_mut("bindings").unwrap() = json!({
        "developer": {"mode": "fixed", "role": {"id": "role.fixture", "version": 2}}
    });
    *definition.pointer_mut("/completion/success_when").unwrap() = json!({
        "op": "eq", "path": "/results/develop/outputs/ok", "value": true
    });
    definition
}

#[tokio::test]
async fn t_f006_007_validation_persists_valid_report_and_normalized_object() {
    let rendezvous = local_test_dir("f006-valid-rdv").unwrap();
    tokio::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))
        .await
        .unwrap();
    let data = local_test_dir("f006-valid-data").unwrap();
    let store_config = validation_store_config(data.path());
    let publication_config = store_config.clone();
    let (project, expected_versions) =
        tokio::task::spawn_blocking(move || prepare_zero_capability_catalogue(publication_config))
            .await
            .unwrap();

    let definition = canonical_workflow_fixture();
    let draft_text = serde_json::to_string_pretty(&definition).unwrap();
    let draft_digest = Sha256Digest::from_bytes(draft_text.as_bytes());
    let canonical = canonicalize_to_vec(&definition).unwrap();
    let normalized_digest = Sha256Digest::from_bytes(&canonical);
    assert_ne!(draft_digest, normalized_digest);

    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let (daemon, mut client) = start(config.clone()).await;
    let authority = client.hello().authority_generation;
    let epoch = client.hello().daemon_epoch;
    let draft = create_validation_text_draft(&mut client, project, &draft_text).await;
    let mut validate: CommandEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-validate-workflow-draft.json"
    ))
    .unwrap();
    validate.authority_generation = authority;
    validate.project_id = Some(project);
    validate.payload = serde_json::from_value(json!({
        "draft_id": draft.aggregate_id,
        "draft_revision": draft.new_revision,
        "catalogue_snapshot_ref": null,
    }))
    .unwrap();
    let query = validation_report_query(project, validate.aggregate_id, 0x6740);
    let response = validate_and_read_report(&mut client, &validate, &query).await;
    let report: WorkflowValidationProjection = serde_json::from_value(response.result).unwrap();

    assert_eq!(report.validation_report_id, validate.aggregate_id);
    assert_eq!(report.project_id, project);
    assert_eq!(report.draft_id, DraftId::from_uuid(draft.aggregate_id));
    assert_eq!(report.draft_revision, draft.new_revision);
    assert_eq!(report.draft_digest, draft_digest);
    assert_eq!(report.status, WorkflowValidationStatus::Valid);
    assert_eq!(report.workflow_profile, Some(WorkflowValidationProfile::V1));
    assert_eq!(
        report.bounds,
        Some(WorkflowValidationBounds {
            activation_upper_bound: 2,
            max_step_activations: 100,
            max_agent_executions: 5,
            max_concurrent_action_executions: 0,
        })
    );
    assert_eq!(report.required_capabilities, Some(Vec::<String>::new()));
    assert!(report.diagnostics.is_empty());
    assert!(!report.diagnostics_truncated);
    assert_eq!(report.normalized_digest, Some(normalized_digest));

    let publication = publish_validated_workflow(&mut client, &report).await;
    drop(client);
    daemon
        .shutdown_graceful("F006 valid workflow retained")
        .await
        .unwrap();
    drop(daemon);
    let reference = report.catalogue_snapshot_ref;
    let original_report = report.clone();
    let (normalized, manifest_bytes) = tokio::task::spawn_blocking(move || {
        reopen_and_read_validated_workflow(store_config, &original_report, &publication)
    })
    .await
    .unwrap();
    assert_eq!(normalized, canonical);
    assert_eq!(Sha256Digest::from_bytes(&manifest_bytes), reference.digest);
    let manifest: Value = serde_json::from_slice(&manifest_bytes).unwrap();
    for (revision, digest) in expected_versions {
        assert!(
            manifest_contains_version(&manifest, revision, &digest.as_prefixed_str()),
            "Couple durable {revision} / {digest} absent du manifeste {manifest}"
        );
    }

    let (daemon, mut client) = start(config).await;
    assert_eq!(client.hello().authority_generation, authority);
    assert!(client.hello().daemon_epoch > epoch);
    assert_revalidation_reuses_retained_catalogue(&mut client, validate, &report).await;
    drop(client);
    daemon
        .shutdown_graceful("F006 catalogue réutilisé")
        .await
        .unwrap();
}

#[expect(
    clippy::unwrap_used,
    reason = "Le témoin exige deux rapports lisibles après réutilisation du catalogue"
)]
async fn assert_revalidation_reuses_retained_catalogue(
    client: &mut UnleashClient,
    mut validate: CommandEnvelope,
    report: &WorkflowValidationProjection,
) {
    validate.request_id = RequestId::from_u128(0x6743);
    validate.command_id = CommandId::from_u128(0x6744);
    validate.aggregate_id = uuid::Uuid::from_u128(0x6745);
    validate.payload = serde_json::from_value(json!({
        "draft_id": report.draft_id,
        "draft_revision": report.draft_revision,
        "catalogue_snapshot_ref": report.catalogue_snapshot_ref,
    }))
    .unwrap();

    let query = validation_report_query(report.project_id, validate.aggregate_id, 0x6746);
    let response = validate_and_read_report(client, &validate, &query).await;
    let repeated: WorkflowValidationProjection = serde_json::from_value(response.result).unwrap();
    assert_eq!(
        repeated,
        WorkflowValidationProjection {
            validation_report_id: validate.aggregate_id,
            ..report.clone()
        }
    );

    let original_query =
        validation_report_query(report.project_id, report.validation_report_id, 0x6747);
    let original = client.query(&original_query).await.unwrap();
    let retained: WorkflowValidationProjection = serde_json::from_value(original.result).unwrap();
    assert_eq!(&retained, report);
}

const PUBLICATION_RACE_RUN: RunId = RunId::from_u128(0x67a1);

struct PublicationCandidate {
    command: CommandEnvelope,
    report: WorkflowValidationProjection,
    digest: Sha256Digest,
    canonical: Vec<u8>,
}

#[expect(
    clippy::unwrap_used,
    reason = "Les commandes du témoin utilisent des payloads objets construits localement"
)]
fn publication_race_command(
    client: &UnleashClient,
    project: ProjectId,
    id: u128,
    command_type: &str,
    payload: Value,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: Some(project),
        aggregate_id: uuid::Uuid::from_u128(id),
        expected_revision: Revision::INITIAL,
        command_type: command_type.to_owned(),
        payload: serde_json::from_value(payload).unwrap(),
    }
}

#[expect(
    clippy::unwrap_used,
    reason = "Chaque candidate doit partir d'un texte et d'un rapport distincts"
)]
async fn prepare_publication_candidate(
    client: &mut UnleashClient,
    project: ProjectId,
    definition: &Value,
    id: u128,
    expected_previous_version: u32,
) -> PublicationCandidate {
    let text = serde_json::to_string_pretty(definition).unwrap();
    let canonical = canonicalize_to_vec(definition).unwrap();
    let digest = Sha256Digest::from_bytes(&canonical);
    let create = publication_race_command(
        client,
        project,
        id,
        "CreateWorkflowDraft",
        json!({"source": {"kind": "text", "text": text}}),
    );
    assert_ne!(Sha256Digest::from_bytes(text.as_bytes()), digest);
    let draft = client.send_command(&create).await.unwrap();
    assert_eq!(draft.state, ReceiptState::Completed);
    assert_eq!(draft.aggregate_id, create.aggregate_id);
    assert_eq!(draft.new_revision, Revision::new(1));

    let validate = publication_race_command(
        client,
        project,
        id + 1,
        "ValidateWorkflowDraft",
        json!({
            "draft_id": draft.aggregate_id,
            "draft_revision": draft.new_revision,
            "catalogue_snapshot_ref": null,
        }),
    );
    let query = validation_report_query(project, validate.aggregate_id, id + 2);
    let response = validate_and_read_report(client, &validate, &query).await;
    let report: WorkflowValidationProjection = serde_json::from_value(response.result).unwrap();
    assert_eq!(report.project_id, project);
    assert_eq!(report.validation_report_id, validate.aggregate_id);
    assert_eq!(report.draft_id.as_uuid(), create.aggregate_id);
    assert_eq!(report.draft_revision, draft.new_revision);
    assert_eq!(
        report.draft_digest,
        Sha256Digest::from_bytes(text.as_bytes())
    );
    assert_eq!(report.status, WorkflowValidationStatus::Valid);
    assert_eq!(report.normalized_digest, Some(digest));
    let mut command = publication_command(client, &report, expected_previous_version);
    command.request_id = RequestId::from_u128(id + 3);
    command.command_id = CommandId::from_u128(id + 3);
    PublicationCandidate {
        command,
        report,
        digest,
        canonical,
    }
}

#[expect(
    clippy::unwrap_used,
    reason = "Le reçu de la fixture doit identifier sa version publiée"
)]
fn publication_key(receipt: &CommandReceipt) -> &str {
    receipt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("workflow-version:")
        .unwrap()
}

#[expect(
    clippy::unwrap_used,
    reason = "GetRun doit relire le run local de la course"
)]
async fn read_publication_race_run(
    client: &mut UnleashClient,
    project: ProjectId,
    request: u128,
) -> QueryResponse {
    let query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(request),
        query_type: "GetRun".to_owned(),
        project_id: Some(project),
        payload: Map::from_iter([("run_id".to_owned(), json!(PUBLICATION_RACE_RUN))]),
    };
    let response = client.query(&query).await.unwrap();
    assert!(response.watermark.is_some());
    response
}

#[expect(
    clippy::unwrap_used,
    reason = "Le run v1 doit être préparé et avoir sa première tâche prête avant la course"
)]
async fn start_run_on_first_publication(
    client: &mut UnleashClient,
    project: ProjectId,
    source: Sha256Digest,
    publication: &CommandReceipt,
) -> Value {
    let mission = MissionId::from_u128(0x67a0);
    let assign = publication_race_command(
        client,
        project,
        0x67a0,
        "AssignMission",
        json!({
            "completion_policy": "mechanical",
            "scopes": {"implementation": {"kind": "project", "revision": 1}},
        }),
    );
    let assigned = client.send_command(&assign).await.unwrap();
    assert_eq!(assigned.new_revision, Revision::new(1));
    let scope: Sha256Digest = assigned
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("mission-scope:")
        .unwrap()
        .parse()
        .unwrap();
    let create = publication_race_command(
        client,
        project,
        0x67a1,
        "CreateRun",
        json!({
            "mission_id": mission,
            "source": published_version_source(source),
            "purpose": "operational",
            "predecessor_run_id": null,
            "selection_reason": "Retenir v1 pendant la publication concurrente de v2",
            "scope_ref": scope,
        }),
    );
    let created = client.send_command(&create).await.unwrap();
    assert_eq!(created.state, ReceiptState::Completed);
    assert_eq!(created.new_revision, Revision::new(1));
    assert_eq!(
        created.result_ref,
        Some(format!("workflow-run:{PUBLICATION_RACE_RUN}"))
    );

    let start = CommandEnvelope {
        request_id: RequestId::from_u128(0x67a2),
        command_id: CommandId::from_u128(0x67a2),
        command_type: "StartRun".to_owned(),
        expected_revision: created.new_revision,
        payload: Map::new(),
        ..create
    };
    let started = client.send_command(&start).await.unwrap();
    assert_eq!(started.state, ReceiptState::Completed);
    assert_eq!(started.new_revision, Revision::new(2));
    let run = read_publication_race_run(client, project, 0x67a3)
        .await
        .result;
    assert_eq!(run.get("run_id"), Some(&json!(PUBLICATION_RACE_RUN)));
    assert_eq!(run.get("project_id"), Some(&json!(project)));
    assert_eq!(run.get("state"), Some(&json!("running")));
    assert_eq!(
        run.get("workflow_version_id"),
        Some(&json!(publication_key(publication)))
    );
    assert_eq!(run.get("definition_hash"), Some(&json!(source)));
    run
}

#[expect(
    clippy::unwrap_used,
    reason = "Le refus conserve le rapport et sa référence CAS de validation"
)]
fn assert_losing_validation_retained(
    store: &UnleashStore,
    project: ProjectId,
    losing: &PublicationCandidate,
) {
    let report_id = losing.report.validation_report_id;
    let report = store
        .get_workflow_validation_snapshot(report_id, project, None)
        .unwrap()
        .value;
    assert_eq!(report, losing.report);
    assert_eq!(
        store.read_verified_object_bytes(losing.digest).unwrap(),
        losing.canonical
    );
    let facts: (i64, i64, i64, i64) = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT
                    (SELECT COUNT(*) FROM workflow_publication_versions
                       WHERE validation_report_id = ?1),
                    (SELECT COUNT(*) FROM workflow_versions
                       WHERE publication_project_id = ?2 AND content_hash = ?3),
                    (SELECT COUNT(*) FROM object_references
                       WHERE owner_kind = 'workflow_version' AND object_hash = ?3),
                    (SELECT COUNT(*) FROM object_references
                       WHERE owner_kind = 'workflow_validation_report' AND owner_id = ?1
                         AND source_field = 'normalized_digest' AND object_hash = ?3
                         AND state = 'live')",
                [
                    report_id.to_string(),
                    project.to_string(),
                    losing.digest.to_string(),
                ],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?)
        })
        .unwrap();
    let (allocations, versions, publication_refs, validation_refs) = facts;
    assert_eq!((allocations, versions, publication_refs), (0, 0, 0));
    assert_eq!(validation_refs, 1);
}

#[expect(
    clippy::unwrap_used,
    reason = "La fixture rouverte doit conserver les deux versions exactes et leurs effets"
)]
fn assert_publication_race_retained(
    config: StoreConfig,
    previous: (&PublicationCandidate, &CommandReceipt),
    winning: (&PublicationCandidate, &CommandReceipt),
    losing: &PublicationCandidate,
) {
    let store = UnleashStore::open(config).unwrap();
    let project = winning.0.command.project_id.unwrap();
    let project_key = project.to_string();
    let versions: Vec<(String, u32, String, String, bool)> = store
        .read_snapshot(|db, _| {
            let mut query = db.prepare(
                "SELECT v.workflow_version_id, p.version, p.validation_report_id, v.content_hash,
                        EXISTS (SELECT 1 FROM object_references r
                                WHERE r.owner_kind = 'workflow_version'
                                  AND r.owner_id = v.workflow_version_id
                                  AND r.source_field = 'content_hash'
                                  AND r.object_hash = v.content_hash AND r.state = 'live')
                 FROM workflow_publication_versions p
                 JOIN workflow_versions v USING (workflow_version_id)
                 WHERE v.publication_project_id = ?1 AND p.workflow_id = ?2 ORDER BY p.version",
            )?;
            let rows = query.query_map([project_key.as_str(), VALIDATED_WORKFLOW_ID], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .unwrap();
    let expected = |entry: (&PublicationCandidate, &CommandReceipt), version| {
        (
            publication_key(entry.1).to_owned(),
            version,
            entry.0.report.validation_report_id.to_string(),
            entry.0.digest.to_string(),
            true,
        )
    };
    assert_eq!(versions, [expected(previous, 1), expected(winning, 2)]);
    for (entry, version) in [(previous, 1), (winning, 2)] {
        assert_eq!(
            store.read_verified_object_bytes(entry.0.digest).unwrap(),
            entry.0.canonical
        );
        let _ = assert_publication_event(&store, project, entry.1, version, entry.0.digest);
    }

    let effects: (i64, i64, i64, i64, i64, i64) = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT
                    (SELECT COUNT(*) FROM command_receipts WHERE command_id = ?1),
                    (SELECT COUNT(*) FROM events WHERE command_id = ?1 OR correlation_id = ?1),
                    (SELECT COUNT(*) FROM events WHERE command_id = ?2
                       AND event_type = 'WorkflowVersionPublished'),
                    (SELECT COUNT(*) FROM tasks WHERE run_id = ?3 AND state = 'ready'),
                    (SELECT COUNT(*) FROM invocations WHERE run_id = ?3),
                    (SELECT COUNT(*) FROM actions WHERE run_id = ?3)",
                [
                    losing.command.command_id.to_string(),
                    winning.1.command_id.to_string(),
                    PUBLICATION_RACE_RUN.to_string(),
                ],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )?)
        })
        .unwrap();
    let (losing_receipts, losing_events, winning_events, ready_tasks, invocations, actions) =
        effects;
    assert_eq!((losing_receipts, losing_events), (0, 0));
    assert_eq!(winning_events, 1);
    assert_eq!((ready_tasks, invocations, actions), (1, 0, 0));
    assert_losing_validation_retained(&store, project, losing);
    store.shutdown().unwrap();
}

#[expect(
    clippy::panic,
    reason = "La course doit aboutir à un seul reçu de publication"
)]
async fn submit_concurrent_publications(
    first: &mut UnleashClient,
    second: &mut UnleashClient,
    left: PublicationCandidate,
    right: PublicationCandidate,
) -> (PublicationCandidate, PublicationCandidate, CommandReceipt) {
    assert_ne!(left.digest, right.digest);
    assert_ne!(
        left.report.validation_report_id,
        right.report.validation_report_id
    );
    assert_ne!(left.command.aggregate_id, right.command.aggregate_id);
    assert_ne!(left.command.command_id, right.command.command_id);

    let (winner, loser, v2, refusal) = match tokio::join!(
        first.send_command(&left.command),
        second.send_command(&right.command),
    ) {
        (Ok(receipt), Err(error)) => (left, right, receipt, error),
        (Err(error), Ok(receipt)) => (right, left, receipt, error),
        actual => panic!("Un seul engagement de v2 attendu, reçu {actual:?}"),
    };
    assert_eq!(v2.state, ReceiptState::Completed);
    assert_eq!(v2.command_id, winner.command.command_id);
    assert_eq!(v2.aggregate_id, winner.command.aggregate_id);
    assert!(
        matches!(
            &refusal,
            ClientError::Remote(error)
                if error.code == ErrorCode::RevisionConflict
                    && error.reason_code == Some(ReasonCode::PublicationConflict)
        ),
        "La publication perdante doit recevoir PublicationConflict, reçu {refusal:?}"
    );
    let absent = first
        .get_command_receipt(RequestId::from_u128(0x67a4), loser.command.command_id)
        .await;
    assert!(
        matches!(
            &absent,
            Err(ClientError::Remote(error)) if error.code == ErrorCode::NotFoundOrHidden
        ),
        "Aucun reçu perdant attendu, reçu {absent:?}"
    );
    (winner, loser, v2)
}

type PublicationRows = (
    (Option<String>, u32, String, String, i64),
    (String, u32, String),
    (String, String, Option<String>),
);

#[expect(
    clippy::unwrap_used,
    reason = "Le rejeu doit conserver les mêmes lignes de publication et rendre le même reçu"
)]
async fn replay_and_read_publication(
    client: &mut UnleashClient,
    db_path: &Path,
    winner: &PublicationCandidate,
    receipt: &CommandReceipt,
) -> PublicationRows {
    let read_rows = || {
        let db_path = db_path.to_owned();
        let key = publication_key(receipt).to_owned();
        let project = winner.report.project_id.to_string();
        tokio::task::spawn_blocking(move || {
            let db = rusqlite::Connection::open_with_flags(
                db_path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .unwrap();
            db.query_row(
                "SELECT v.registry_version_id, v.schema_version, v.visibility,
                        v.content_hash, v.created_at_ms, p.workflow_id, p.version,
                        p.validation_report_id,
                        r.reference_id, r.state, r.tombstone_reason
                 FROM workflow_versions v
                 JOIN workflow_publication_versions p USING (workflow_version_id)
                 JOIN object_references r ON r.owner_kind = 'workflow_version'
                   AND r.owner_id = v.workflow_version_id AND r.source_field = 'content_hash'
                   AND r.object_hash = v.content_hash
                 WHERE v.workflow_version_id = ?1 AND v.publication_project_id = ?2
                   AND v.visibility = 'published' AND r.state = 'live'",
                [key, project],
                |row| {
                    let version = (
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    );
                    let allocation = (row.get(5)?, row.get(6)?, row.get(7)?);
                    let reference = (row.get(8)?, row.get(9)?, row.get(10)?);
                    Ok((version, allocation, reference))
                },
            )
            .unwrap()
        })
    };

    let before = read_rows().await.unwrap();
    assert_eq!(
        &client.send_command(&winner.command).await.unwrap(),
        receipt
    );
    assert_eq!(read_rows().await.unwrap(), before);
    before
}

#[tokio::test]
async fn t_f006_009_concurrent_publication_preserves_the_running_version() {
    let rendezvous = local_test_dir("f006-race-rdv").unwrap();
    tokio::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))
        .await
        .unwrap();
    let data = local_test_dir("f006-race-data").unwrap();
    let store_config = validation_store_config(data.path());
    let seed = store_config.clone();
    let (project, _) = tokio::task::spawn_blocking(move || prepare_zero_capability_catalogue(seed))
        .await
        .unwrap();
    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let (daemon, mut first) = start(config.clone()).await;
    let epoch = first.hello().daemon_epoch;
    let mut definition = canonical_workflow_fixture();
    let previous = prepare_publication_candidate(&mut first, project, &definition, 0x67b0, 0).await;
    let v1 = first.send_command(&previous.command).await.unwrap();
    assert_eq!(v1.state, ReceiptState::Completed);
    let running = start_run_on_first_publication(&mut first, project, previous.digest, &v1).await;

    let mut second = UnleashClient::connect(ClientConfig::new(
        daemon.socket_path().to_owned(),
        ClientKind::Cli,
        "0.1.0",
    ))
    .await
    .unwrap();
    *definition.get_mut("version").unwrap() = json!(2);
    *definition
        .pointer_mut("/body/inputs/change_request")
        .unwrap() = json!("Candidate v2 A");
    let left = prepare_publication_candidate(&mut first, project, &definition, 0x67c0, 1).await;
    *definition
        .pointer_mut("/body/inputs/change_request")
        .unwrap() = json!("Candidate v2 B");
    let right = prepare_publication_candidate(&mut second, project, &definition, 0x67d0, 1).await;
    let (winner, loser, v2) =
        submit_concurrent_publications(&mut first, &mut second, left, right).await;
    let after = read_publication_race_run(&mut first, project, 0x67a5).await;
    let cursor = after.watermark.unwrap();
    assert_eq!(cursor.stream_id, v2.event_cursor.stream_id);
    assert!(cursor.sequence >= v2.event_cursor.sequence);
    assert_eq!(after.result, running);
    let published =
        replay_and_read_publication(&mut first, &store_config.db_path, &winner, &v2).await;

    drop(first);
    drop(second);
    daemon
        .shutdown_graceful("F006 publication race")
        .await
        .unwrap();
    drop(daemon);
    let (daemon, mut reopened) = start(config).await;
    assert!(reopened.hello().daemon_epoch > epoch);
    let after_restart = read_publication_race_run(&mut reopened, project, 0x67a6).await;
    assert_eq!(after_restart.result, running);
    assert_eq!(
        replay_and_read_publication(&mut reopened, &store_config.db_path, &winner, &v2).await,
        published
    );
    drop(reopened);
    daemon
        .shutdown_graceful("F006 publication retained")
        .await
        .unwrap();
    drop(daemon);

    tokio::task::spawn_blocking(move || {
        assert_publication_race_retained(store_config, (&previous, &v1), (&winner, &v2), &loser);
    })
    .await
    .unwrap();
}

#[path = "support/workflow_validation_diagnostics.rs"]
mod validation_diagnostics;
