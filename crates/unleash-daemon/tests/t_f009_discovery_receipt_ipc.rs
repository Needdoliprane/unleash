//! Déclaration d’intention de travail et rejeu durable (T-F009-005).

use std::os::unix::fs::PermissionsExt;

use serde_json::{Value, json};
use unleash_client::{ClientConfig, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{CommandId, ProjectId, RequestId, Revision};
use unleash_protocol::{ClientKind, CommandEnvelope, ProtocolVersion, ReceiptState};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

#[allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "La fixture exige le démarrage du daemon et de son client socket"
)]
async fn start(config: DaemonConfig) -> (DaemonHandle, UnleashClient) {
    let DaemonStartOutcome::Started(daemon) = UnleashDaemon::start(config).await.unwrap() else {
        panic!("daemon attendu démarré");
    };
    let client = UnleashClient::connect(ClientConfig::new(
        daemon.socket_path().to_owned(),
        ClientKind::Cli,
        "test",
    ))
    .await
    .unwrap();
    (daemon, client)
}

#[allow(
    clippy::unwrap_used,
    reason = "Les charges utiles de la fixture sont des objets JSON construits localement"
)]
fn command(
    client: &UnleashClient,
    project: ProjectId,
    id: u128,
    aggregate_id: Uuid,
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
        aggregate_id,
        expected_revision: Revision::INITIAL,
        command_type: command_type.to_owned(),
        payload: serde_json::from_value(payload).unwrap(),
    }
}

// T-F009-005 / AC-F009-005 / REQ-KNOW-005
#[tokio::test]
async fn t_f009_005_replays_one_durable_work_intent() -> Result<(), Box<dyn std::error::Error>> {
    let data = local_test_dir("f009-intent-data")?;
    let rendezvous = local_test_dir("f009-intent-rdv")?;
    std::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))?;
    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let (daemon, mut client) = start(config.clone()).await;
    let project = ProjectId::from_u128(0xf009_1010);
    let create = command(
        &client,
        project,
        0xf009_1020,
        project.as_uuid(),
        "CreateProject",
        json!({"name": "F009 déclaration", "weight": 1}),
    );
    assert_eq!(
        client.send_command(&create).await?.state,
        ReceiptState::Completed
    );

    let objective = "Documenter une procédure locale";
    let constraints = ["Sur le projet courant", "Sans dépôt associé"];
    let mut intent = command(
        &client,
        project,
        0xf009_1030,
        Uuid::from_u128(0xf009_1031),
        "DeclareWorkIntent",
        json!({
            "category": "technical_resource",
            "objective": objective,
            "mission_id": null,
            "constraints": constraints,
            "deadline_at": "2030-01-01T00:00:00Z"
        }),
    );
    let receipt = client.send_command(&intent).await?;
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(receipt.aggregate_id, intent.aggregate_id);
    assert_eq!(receipt.new_revision, Revision::new(1));

    drop(client);
    daemon.shutdown_graceful("F009 déclaration engagée").await?;
    drop(daemon);
    let (daemon, mut client) = start(config).await;
    intent.request_id = RequestId::from_u128(0xf009_1032);
    assert_eq!(client.send_command(&intent).await?, receipt);
    drop(client);
    daemon.shutdown_graceful("F009 déclaration rejouée").await?;
    drop(daemon);

    let store = unleash_store::StoreConfig::new(data.path());
    let db = rusqlite::Connection::open_with_flags(
        store.db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let retained: String = db.query_row(
        "SELECT json_object('project_id',i.project_id,'mission_id',i.mission_id,
             'category',i.category,'objective',i.objective,'constraints',json(i.constraints_json),
             'deadline_at_ms',i.deadline_at_ms,'revision',i.revision,'state',r.state,
             'event_sequence',e.sequence,'event_count',(
                 SELECT COUNT(*) FROM events WHERE aggregate_id=i.intent_id
                    AND event_type='WorkIntentDeclared'))
         FROM work_intents i JOIN command_receipts r ON r.receipt_id=i.command_receipt_id
         JOIN events e ON e.causation_receipt_id=r.receipt_id AND e.event_type='WorkIntentDeclared'
             AND e.aggregate_id=i.intent_id AND e.aggregate_revision=i.revision
             AND e.project_id=i.project_id
         WHERE i.intent_id=?1 AND r.receipt_id=?2 AND r.command_id=?3",
        rusqlite::params![
            intent.aggregate_id.to_string(),
            receipt.receipt_id.to_string(),
            intent.command_id.to_string(),
        ],
        |row| row.get(0),
    )?;
    assert_eq!(
        serde_json::from_str::<Value>(&retained)?,
        json!({
            "project_id": project, "mission_id": null, "category": "technical_resource",
            "objective": objective, "constraints": constraints, "deadline_at_ms": 1_893_456_000_000_i64,
            "revision": 1, "state": "completed", "event_sequence": receipt.event_cursor.sequence,
            "event_count": 1,
        })
    );
    Ok(())
}
