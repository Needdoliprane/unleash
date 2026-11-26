//! T-F006-010 : conservation d’un brouillon texte par le parcours IPC public.
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use serde_json::{Map, Value, json};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{CommandId, ProjectId, RequestId, Revision, Sha256Digest, ValidationReportId};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, ProtocolVersion, QueryEnvelope, ReceiptState,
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
    assert_eq!(receipt.state, ReceiptState::Accepted);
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
    assert!(matches!(
        error,
        ClientError::Remote(ref e) if e.code == ErrorCode::NotFoundOrHidden
    ));

    let mut query: QueryEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-get-workflow-draft-query.json"
    ))
    .unwrap();
    query.request_id = RequestId::from_u128(0x6645);
    query.project_id = Some(project);
    query.payload = serde_json::from_value(json!({"draft_id": create.aggregate_id})).unwrap();
    let error = client.query(&query).await.unwrap_err();
    assert!(matches!(
        error,
        ClientError::Remote(ref e) if e.code == ErrorCode::NotFoundOrHidden
    ));

    drop(client);
    daemon
        .shutdown_graceful("F006 missing version refused")
        .await
        .unwrap();
}

// T-F006-002 / AC-F006-002 / REQ-COMP-002
#[tokio::test]
#[allow(
    clippy::unwrap_used,
    reason = "Le test d’intégration vérifie les reçus et le diagnostic IPC de la fixture"
)]
async fn t_f006_002_duplicate_json_key_is_reported_against_exact_draft() {
    let rendezvous = local_test_dir("f006-duplicate-key-rdv").unwrap();
    std::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("f006-duplicate-key-data").unwrap();
    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let (daemon, mut client) = start(config).await;
    let authority = client.hello().authority_generation;
    let project = ProjectId::from_u128(0x6630);
    create_project(&mut client, project, 0x6631).await;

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
    let draft = client.send_command(&create).await.unwrap();
    assert_eq!(draft.state, ReceiptState::Completed);
    assert_eq!(draft.aggregate_id, create.aggregate_id);
    assert_eq!(draft.new_revision, Revision::new(1));

    let report_id = ValidationReportId::from_u128(0x6632);
    let mut validate: CommandEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-validate-workflow-draft.json"
    ))
    .unwrap();
    validate.authority_generation = authority;
    validate.project_id = Some(project);
    validate.aggregate_id = report_id.as_uuid();
    validate.payload = serde_json::from_value(json!({
        "draft_id": create.aggregate_id,
        "draft_revision": draft.new_revision,
        "catalogue_snapshot_ref": null
    }))
    .unwrap();
    let receipt = client.send_command(&validate).await.unwrap();
    assert_eq!(receipt.command_id, validate.command_id);
    assert_eq!(receipt.aggregate_id, report_id.as_uuid());
    assert!(matches!(
        receipt.state,
        ReceiptState::Accepted | ReceiptState::Completed
    ));

    let completed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let observed = client
                .get_command_receipt(RequestId::from_u128(0x6633), validate.command_id)
                .await;
            match observed {
                Ok(inspection) if inspection.receipt.state == ReceiptState::Accepted => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                result => return result,
            }
        }
    })
    .await
    .unwrap()
    .unwrap()
    .receipt;
    assert_eq!(completed.state, ReceiptState::Completed);
    assert_eq!(completed.command_id, validate.command_id);
    assert_eq!(completed.aggregate_id, report_id.as_uuid());
    let expected_reference = format!("workflow-validation:{}", report_id.as_uuid());
    assert_eq!(
        completed.result_ref.as_deref(),
        Some(expected_reference.as_str())
    );

    let mut query: QueryEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-get-workflow-validation-query.json"
    ))
    .unwrap();
    query.project_id = Some(project);
    query
        .payload
        .insert("validation_report_id".to_owned(), json!(report_id));
    let report = client.query(&query).await.unwrap();
    let watermark = report.watermark.unwrap();
    assert_eq!(watermark.stream_id, completed.event_cursor.stream_id);
    assert!(watermark.sequence >= completed.event_cursor.sequence);
    let result = report.result;
    assert_eq!(result.get("project_id"), Some(&json!(project)));
    assert_eq!(result.get("validation_report_id"), Some(&json!(report_id)));
    assert_eq!(result.get("draft_id"), Some(&json!(create.aggregate_id)));
    assert_eq!(result.get("draft_revision"), Some(&json!(draft.new_revision)));
    assert_eq!(result.get("draft_digest"), Some(&json!(DRAFT_HASH)));
    let catalogue = result
        .get("catalogue_snapshot_ref")
        .and_then(Value::as_object)
        .unwrap();
    assert_eq!(catalogue.len(), 2);
    assert_eq!(catalogue.get("schema_version"), Some(&json!(1)));
    let catalogue_digest = catalogue
        .get("digest")
        .and_then(Value::as_str)
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .unwrap();
    assert!(Sha256Digest::parse_hex(catalogue_digest).is_ok());
    assert_eq!(result.get("status"), Some(&json!("invalid")));
    assert!(result.get("normalized_digest").is_none());
    let diagnostics = result.get("diagnostics").and_then(Value::as_array).unwrap();
    assert!(
        diagnostics.iter().any(|diagnostic| {
            diagnostic.get("code") == Some(&json!("DuplicateKey"))
                && diagnostic.get("severity") == Some(&json!("error"))
                && diagnostic.get("pointer") == Some(&json!("/nom"))
        }),
        "diagnostic DuplicateKey attendu sur /nom : {diagnostics:?}"
    );

    drop(client);
    daemon
        .shutdown_graceful("F006 duplicate key reported")
        .await
        .unwrap();
}
