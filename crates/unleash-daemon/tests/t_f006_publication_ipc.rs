//! T-F006-009 : refus de publication par le parcours IPC public.

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use serde_json::{Map, json};
use tempfile::TempDir;
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{CommandId, ProjectId, RequestId, Revision};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, ProtocolVersion, QueryEnvelope,
    ReceiptState,
};
use unleash_testkit::local_test_dir;

#[allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "Le démarrage du daemon et la connexion au socket sont des prérequis du témoin"
)]
async fn start_fixture() -> (TempDir, TempDir, DaemonHandle, UnleashClient) {
    let rendezvous = local_test_dir("f006-publish-rdv").unwrap();
    std::fs::set_permissions(rendezvous.path(), PermissionsExt::from_mode(0o700)).unwrap();
    let data = local_test_dir("f006-publish-data").unwrap();
    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(daemon) = UnleashDaemon::start(config).await.unwrap() else {
        panic!("isolated daemon must start");
    };
    let client = UnleashClient::connect(ClientConfig::new(
        daemon.socket_path().to_owned(),
        ClientKind::Cli,
        "0.1.0",
    ))
    .await
    .unwrap();
    (rendezvous, data, daemon, client)
}

#[allow(
    clippy::unwrap_used,
    reason = "La création d’un projet lisible est un prérequis du témoin"
)]
async fn create_readable_project(
    client: &mut UnleashClient,
    project: ProjectId,
    command_id: CommandId,
) -> CommandReceipt {
    let create = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x6603),
        command_id,
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: Some(project),
        aggregate_id: project.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: "CreateProject".to_owned(),
        payload: serde_json::from_value(json!({"name": "F006 publication", "weight": 1})).unwrap(),
    };
    let receipt = client.send_command(&create).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    let readable = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x6606),
        query_type: "GetProject".to_owned(),
        project_id: Some(project),
        payload: Map::new(),
    };
    assert!(
        tokio::time::timeout(Duration::from_secs(5), async {
            while client.query(&readable).await.is_err() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .is_ok(),
        "le projet devient lisible"
    );
    receipt
}

#[allow(
    clippy::unwrap_used,
    reason = "L’exemple canonique doit former une enveloppe IPC"
)]
fn publish_command(client: &UnleashClient, project: ProjectId) -> CommandEnvelope {
    let mut publish: CommandEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-publish-workflow-version.json"
    ))
    .unwrap();
    publish.authority_generation = client.hello().authority_generation;
    publish.project_id = Some(project);
    publish
}

#[tokio::test]
#[allow(
    clippy::unwrap_used,
    reason = "Le témoin exige le refus et le reçu durable de la première intention"
)]
async fn t_f006_009_publish_rejects_an_existing_command_id_with_different_intent() {
    let (_rendezvous, _data, daemon, mut client) = start_fixture().await;
    let project = ProjectId::from_u128(0x6601);
    let command_id = CommandId::from_u128(0x6602);
    let original = create_readable_project(&mut client, project, command_id).await;

    let mut publish = publish_command(&client, project);
    publish.request_id = RequestId::from_u128(0x6604);
    publish.command_id = command_id;
    let conflict = client.send_command(&publish).await.unwrap_err();
    assert!(
        matches!(
            &conflict,
            ClientError::Remote(error)
                if error.code == ErrorCode::IdempotencyConflict
                    && error.command_id == Some(command_id)
        ),
        "la seconde intention doit être refusée avec son command_id, reçu {conflict:?}"
    );

    let retained = client
        .get_command_receipt(RequestId::from_u128(0x6605), command_id)
        .await
        .unwrap();
    assert_eq!(retained.receipt, original);
    drop(client);
    daemon
        .shutdown_graceful("publication conflict checked")
        .await
        .unwrap();
}

#[tokio::test]
#[allow(
    clippy::unwrap_used,
    reason = "Le projet et le brouillon doivent être lisibles avant l’envoi de la publication"
)]
async fn t_f006_009_publish_rejects_missing_validation_report_in_visible_project() {
    let (_rendezvous, _data, daemon, mut client) = start_fixture().await;
    let project = ProjectId::from_u128(0x6601);
    create_readable_project(&mut client, project, CommandId::from_u128(0x6602)).await;

    let mut draft: CommandEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-create-workflow-text-draft.json"
    ))
    .unwrap();
    draft.authority_generation = client.hello().authority_generation;
    draft.project_id = Some(project);
    draft.payload = serde_json::from_value(json!({
        "source": {
            "kind": "text",
            "text": include_str!("../../../.claude/examples/merge-only-workflow.json")
        }
    }))
    .unwrap();
    let created = client.send_command(&draft).await.unwrap();
    assert_eq!(created.state, ReceiptState::Completed);
    assert_eq!(created.new_revision, Revision::new(1));

    let mut query: QueryEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-get-workflow-draft-query.json"
    ))
    .unwrap();
    query.project_id = Some(project);
    let visible = client.query(&query).await.unwrap();
    assert_eq!(
        visible.result.get("draft_id"),
        Some(&json!(draft.aggregate_id))
    );

    let mut publish = publish_command(&client, project);
    publish.aggregate_id = draft.aggregate_id;
    publish.expected_revision = created.new_revision;
    publish
        .payload
        .insert("draft_id".to_owned(), json!(draft.aggregate_id));
    publish
        .payload
        .insert("draft_revision".to_owned(), json!(created.new_revision));
    let error = client.send_command(&publish).await.unwrap_err();
    assert!(
        matches!(
            &error,
            ClientError::Remote(error)
                if error.code == ErrorCode::NotFoundOrHidden
                    && error.command_id == Some(publish.command_id)
        ),
        "la publication d’un brouillon visible sans rapport doit être refusée, reçu {error:?}"
    );

    drop(client);
    daemon
        .shutdown_graceful("missing validation report checked")
        .await
        .unwrap();
}
