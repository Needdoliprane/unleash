// SPDX-License-Identifier: Apache-2.0
//! Déclaration d’intention et observation du registre projet (T-F009-005).

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{ActorId, CommandId, ProjectId, RequestId, Revision, Sha256Digest};
use unleash_protocol::{
    ClientKind, ClientUploadSegment, CommandEnvelope, CommandReceipt, ErrorCode, ProtocolVersion,
    QueryEnvelope, ReasonCode, ReceiptState, RetryClass, canonicalize_to_vec,
};
use unleash_store::{
    AggregateKind, CallerAuthority, CallerRole, CommandMutation, CommitCommandRequest,
    CommitOutcome, StoreConfig, StoreError, SubjectKind, SubjectStatus, UnleashStore,
    WriteCriticality,
};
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

fn discovery_config(data: &Path, rendezvous: &Path) -> std::io::Result<DaemonConfig> {
    std::fs::set_permissions(rendezvous, std::fs::Permissions::from_mode(0o700))?;
    Ok(DaemonConfig {
        data_root: Some(data.to_path_buf()),
        rendezvous_dir: Some(rendezvous.to_path_buf()),
        ..DaemonConfig::default()
    })
}

async fn declare_registry_intent(
    client: &mut UnleashClient,
    project: ProjectId,
) -> Result<CommandReceipt, Box<dyn std::error::Error>> {
    let create = command(
        client,
        project,
        0xf009_2020,
        project.as_uuid(),
        "CreateProject",
        json!({"name": "F009 registre projet", "weight": 1}),
    );
    assert_eq!(
        client.send_command(&create).await?.state,
        ReceiptState::Completed
    );

    let declare = command(
        client,
        project,
        0xf009_2030,
        Uuid::from_u128(0xf009_2031),
        "DeclareWorkIntent",
        json!({
            "category": "technical_resource",
            "objective": "Documenter une procédure locale",
            "mission_id": null,
            "constraints": [],
            "deadline_at": null
        }),
    );
    let intent = client.send_command(&declare).await?;
    assert_eq!(intent.state, ReceiptState::Completed);
    assert_eq!(intent.aggregate_id, declare.aggregate_id);
    assert_eq!(intent.new_revision, Revision::new(1));
    Ok(intent)
}

fn discover_project_registry(
    client: &UnleashClient,
    project: ProjectId,
    intent: &CommandReceipt,
) -> (CommandEnvelope, Value) {
    let scope = json!({
        "project_id": project,
        "repo_ids": [],
        "source_binding_ids": [],
        "registry_scopes": ["project"]
    });
    let discover = command(
        client,
        project,
        0xf009_2040,
        Uuid::from_u128(0xf009_2041),
        "DiscoverResources",
        json!({
            "intent_id": intent.aggregate_id,
            "intent_revision": intent.new_revision,
            "resource_kinds": ["technical_resource"],
            "query": "procédure locale documentée",
            "scope": scope,
            "consumer_context_ref": null,
            "include_unmerged": false,
            "required_freshness": "current",
            "limit": 20
        }),
    );
    (discover, scope)
}

// T-F009-005 / AC-F009-005 / REQ-KNOW-005
#[tokio::test]
async fn t_f009_005_records_the_visited_empty_project_registry()
-> Result<(), Box<dyn std::error::Error>> {
    let data = local_test_dir("f009-query-data")?;
    let rendezvous = local_test_dir("f009-query-rdv")?;
    let (daemon, mut client) = start(discovery_config(data.path(), rendezvous.path())?).await;
    let project = ProjectId::from_u128(0xf009_2010);
    let intent = declare_registry_intent(&mut client, project).await?;
    let (discover, scope) = discover_project_registry(&client, project, &intent);
    let receipt = client.send_command(&discover).await?;
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(receipt.command_id, discover.command_id);
    assert_eq!(receipt.aggregate_id, discover.aggregate_id);
    assert_eq!(receipt.new_revision, Revision::new(1));
    let result_ref = format!("discovery-query:{}", discover.aggregate_id);
    assert_eq!(receipt.result_ref.as_deref(), Some(result_ref.as_str()));

    drop(client);
    daemon.shutdown_graceful("F009 recherche engagée").await?;
    drop(daemon);
    let db = rusqlite::Connection::open_with_flags(
        StoreConfig::new(data.path()).db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    assert_recorded_empty_project_registry(&db, project, &intent, &receipt, &scope)
}

fn assert_recorded_empty_project_registry(
    db: &rusqlite::Connection,
    project: ProjectId,
    intent: &CommandReceipt,
    receipt: &CommandReceipt,
    scope: &Value,
) -> Result<(), Box<dyn std::error::Error>> {
    let (page_json, observed_at_ms, entries, queries): (String, i64, i64, i64) = db.query_row(
        "SELECT q.page_json, q.observed_at_ms,
                (SELECT COUNT(*) FROM registry_entries
                  WHERE entry_kind='technical_resource' AND scope_kind='project'
                    AND scope_owner_key=q.project_id),
                (SELECT COUNT(*) FROM discovery_queries)
         FROM discovery_queries q
         JOIN work_intents i ON i.intent_id=q.intent_id AND i.project_id=q.project_id
             AND i.revision=q.intent_revision AND i.owner_principal_id=q.owner_principal_id
             AND i.authority_generation=q.authority_generation
         JOIN command_receipts r ON r.receipt_id=q.command_receipt_id AND r.command_id=q.command_id
             AND r.authority_generation=q.authority_generation
         JOIN principals p ON p.principal_id=q.owner_principal_id AND p.actor_id=r.actor_id
         JOIN projects s ON s.project_id=q.project_id AND s.revision=q.project_revision
         WHERE q.query_id=?1 AND q.project_id=?2 AND i.intent_id=?3 AND i.command_receipt_id=?4
             AND q.intent_revision=?5 AND r.receipt_id=?6 AND r.command_id=?7 AND r.state='completed'
             AND q.mission_id IS NULL AND q.mission_revision IS NULL",
        rusqlite::params![
            receipt.aggregate_id.to_string(),
            project.to_string(),
            intent.aggregate_id.to_string(),
            intent.receipt_id.to_string(),
            i64::try_from(intent.new_revision.as_u64())?,
            receipt.receipt_id.to_string(),
            receipt.command_id.to_string(),
        ],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    assert_eq!(entries, 0, "le registre projet visité est réellement vide");
    assert_eq!(queries, 1, "une seule recherche durable est attendue");
    assert_eq!(observed_at_ms, receipt.accepted_at.timestamp_millis());
    let page: Value = serde_json::from_str(&page_json)?;
    let observed_at = page
        .pointer("/coverage/registry_observations/0/observed_at")
        .and_then(Value::as_str)
        .ok_or("la couverture doit dater la visite du registre")?;
    assert_eq!(
        chrono::DateTime::parse_from_rfc3339(observed_at)?.timestamp_millis(),
        observed_at_ms
    );
    assert_eq!(
        page.get("coverage"),
        Some(&json!({
            "status": "complete",
            "scope": scope,
            "limitations": [],
            "registry_observations": [{
                "entry_kind": "technical_resource",
                "scope_kind": "project",
                "scope_owner_key": project,
                "observed_at": observed_at,
            }]
        }))
    );
    assert_eq!(page.get("results"), Some(&json!([])));
    assert_eq!(page.get("next_cursor"), Some(&Value::Null));
    Ok(())
}

// REQ-KNOW-005 : un registre renseigné sans projection disponible ne produit aucune recherche.
#[tokio::test]
async fn t_f009_005_refuses_a_populated_project_registry_without_recording_a_search()
-> Result<(), Box<dyn std::error::Error>> {
    let data = local_test_dir("f009-query-populated")?;
    let rendezvous = local_test_dir("f009-query-populated-rdv")?;
    let config = discovery_config(data.path(), rendezvous.path())?;
    let project = ProjectId::from_u128(0xf009_3010);
    let (daemon, mut client) = start(config.clone()).await;
    let intent = declare_registry_intent(&mut client, project).await?;
    drop(client);
    daemon
        .shutdown_graceful("F009 registre à renseigner")
        .await?;
    drop(daemon);

    populate_project_registry(data.path(), project).await?;

    let (daemon, mut client) = start(config).await;
    let (discover, _) = discover_project_registry(&client, project, &intent);
    let outcome = client.send_command(&discover).await;
    assert!(
        matches!(
            &outcome,
            Err(ClientError::Remote(error))
                if error.code == ErrorCode::CapabilityDenied
                    && error.reason_code == Some(ReasonCode::CapabilityUnavailable)
                    && error.command_id == Some(discover.command_id)
        ),
        "refus de capacité attendu pour la recherche, obtenu {outcome:?}"
    );
    drop(client);
    daemon.shutdown_graceful("F009 recherche refusée").await?;
    drop(daemon);

    let db_path = StoreConfig::new(data.path()).db_path;
    let command_id = discover.command_id;
    let counts: (i64, i64, i64, i64) = tokio::task::spawn_blocking(move || {
        let db = rusqlite::Connection::open_with_flags(
            db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        db.query_row(
            "SELECT
                (SELECT COUNT(*) FROM registry_entries WHERE scope_owner_key=?1
                  AND scope_kind='project' AND entry_kind='technical_resource'),
                (SELECT COUNT(*) FROM discovery_queries WHERE project_id=?1),
                (SELECT COUNT(*) FROM command_receipts WHERE command_id=?2),
                (SELECT COUNT(*) FROM events WHERE event_type='DiscoveryQueryRecorded'
                  AND command_id=?2)",
            rusqlite::params![project.to_string(), command_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
    })
    .await??;
    assert_eq!(counts, (1, 0, 0, 0), "registre, page, reçu et événement");
    Ok(())
}

async fn populate_project_registry(
    data: &Path,
    project: ProjectId,
) -> Result<(), Box<dyn std::error::Error>> {
    let config = StoreConfig::new(data);
    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(config)?;
        let inserted = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "INSERT INTO registry_entries
                 (entry_kind, scope_kind, scope_owner_key, entry_id, state, revision)
                 VALUES ('technical_resource', 'project', ?1, 'fixture-tech-f009', 'active', 1)",
                [project.to_string()],
            )?;
            Ok(())
        });
        store.shutdown()?;
        inserted
    })
    .await??;
    Ok(())
}

// T-F009-005 / AC-F009-005 / REQ-KNOW-005 / REQ-KNOW-012.
// interfaces.md, « DiscoverResources » : un curseur bien formé dont la collecte n'est plus servie
// rend `ContractViolation/DISCOVERY_CURSOR_EXPIRED` avec `retry_class=after_refresh`, avant
// engagement ; la reprise passe par une nouvelle première page.
#[tokio::test]
async fn t_f009_005_refuses_an_expired_discovery_cursor_before_committing()
-> Result<(), Box<dyn std::error::Error>> {
    let data = local_test_dir("f009-query-cursor")?;
    let rendezvous = local_test_dir("f009-query-cursor-rdv")?;
    let project = ProjectId::from_u128(0xf009_3510);
    let (daemon, mut client) = start(discovery_config(data.path(), rendezvous.path())?).await;
    let intent = declare_registry_intent(&mut client, project).await?;
    let (mut discover, _) = discover_project_registry(&client, project, &intent);
    discover.request_id = RequestId::from_u128(0xf009_3541);
    discover.command_id = CommandId::from_u128(0xf009_3541);
    discover.aggregate_id = Uuid::from_u128(0xf009_3542);
    discover
        .payload
        .insert("opaque_cursor".to_owned(), json!("collecte-terminee_1"));
    let outcome = client.send_command(&discover).await;
    assert!(
        matches!(
            &outcome,
            Err(ClientError::Remote(error))
                if error.code == ErrorCode::ContractViolation
                    && error
                        .reason_code
                        .as_ref()
                        .is_some_and(|reason| reason.as_str() == "DISCOVERY_CURSOR_EXPIRED")
                    && error.retry_class == RetryClass::AfterRefresh
                    && error.command_id == Some(discover.command_id)
        ),
        "curseur de découverte périmé attendu, obtenu {outcome:?}"
    );

    // La reprise autorisée est une nouvelle première page, sans curseur.
    let (first_page, _) = discover_project_registry(&client, project, &intent);
    let resumed = client.send_command(&first_page).await?;
    assert_eq!(resumed.state, ReceiptState::Completed);
    drop(client);
    daemon.shutdown_graceful("F009 curseur périmé").await?;
    drop(daemon);

    let db_path = StoreConfig::new(data.path()).db_path;
    let refused_command = discover.command_id;
    let counts: (i64, i64, i64, i64) = tokio::task::spawn_blocking(move || {
        let db = rusqlite::Connection::open_with_flags(
            db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        db.query_row(
            "SELECT
                (SELECT COUNT(*) FROM discovery_queries WHERE command_id=?1),
                (SELECT COUNT(*) FROM command_receipts WHERE command_id=?1),
                (SELECT COUNT(*) FROM events WHERE event_type='DiscoveryQueryRecorded'
                  AND command_id=?1),
                (SELECT COUNT(*) FROM discovery_queries WHERE project_id=?2)",
            rusqlite::params![refused_command.to_string(), project.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
    })
    .await??;
    assert_eq!(
        counts,
        (0, 0, 0, 1),
        "page, reçu et événement du curseur refusé ; seule la première page est engagée"
    );
    Ok(())
}

fn receipt_history_query(
    project: ProjectId,
    request_id: u128,
    receipt_id: &str,
    cursor: Option<&str>,
) -> QueryEnvelope {
    let mut payload = serde_json::Map::new();
    payload.insert("receipt_id".to_owned(), json!(receipt_id));
    if let Some(cursor) = cursor {
        payload.insert("opaque_cursor".to_owned(), json!(cursor));
    }
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(request_id),
        query_type: "GetDiscoveryReceipt".to_owned(),
        project_id: Some(project),
        payload,
    }
}

// T-F009-005 / AC-F009-005 / REQ-KNOW-005.
// interfaces.md, « Lecture bornée GetDiscoveryReceipt » : la projection tient sur une seule page
// et n'émet aucun curseur. Un curseur bien formé dont la collecte n'est plus servie rend
// `ResyncRequired/CURSOR_EXPIRED` avec `retry_class=after_refresh`, un curseur mal formé rend
// `InvalidArgument`, et l'autorisation du reçu précède ce diagnostic.
#[tokio::test]
async fn t_f009_005_refuses_an_expired_receipt_history_cursor()
-> Result<(), Box<dyn std::error::Error>> {
    let data = local_test_dir("f009-receipt-cursor")?;
    let rendezvous = local_test_dir("f009-receipt-cursor-rdv")?;
    let project = ProjectId::from_u128(0xf009_8510);
    let (daemon, mut client) = start(discovery_config(data.path(), rendezvous.path())?).await;
    let intent = declare_registry_intent(&mut client, project).await?;
    let (discover, scope) = discover_project_registry(&client, project, &intent);
    let search = client.send_command(&discover).await?;
    let (query_id, catalog_revision) =
        read_empty_registry_page(&mut client, project, &intent, &search, &scope).await?;
    let decision = creation_decision(&client, project, &intent, query_id, catalog_revision);
    let recorded = client.send_command(&decision).await?;
    let receipt_id = recorded
        .result_ref
        .as_deref()
        .ok_or("UUID du reçu de découverte attendu")?;

    // La projection tient sur une seule page : elle ne sert aucun curseur de suite.
    let first_page = client
        .query(&receipt_history_query(
            project,
            0xf009_8551,
            receipt_id,
            None,
        ))
        .await?;
    assert_eq!(
        first_page.result.pointer("/history/next_cursor"),
        Some(&Value::Null)
    );
    assert!(
        first_page.result.get("receipt").is_some()
            || first_page.result.get("receipt_artifact").is_some(),
        "la première page rend le reçu ou sa référence"
    );

    let expired = client
        .query(&receipt_history_query(
            project,
            0xf009_8552,
            receipt_id,
            Some("collecte-terminee_1"),
        ))
        .await;
    assert!(
        matches!(
            &expired,
            Err(ClientError::Remote(error))
                if error.code == ErrorCode::ResyncRequired
                    && error.reason_code == Some(ReasonCode::CursorExpired)
                    && error.retry_class == RetryClass::AfterRefresh
        ),
        "collecte d'historique périmée attendue, obtenue {expired:?}"
    );

    let malformed = client
        .query(&receipt_history_query(
            project,
            0xf009_8553,
            receipt_id,
            Some("curseur invalide"),
        ))
        .await;
    assert!(
        matches!(
            &malformed,
            Err(ClientError::Remote(error)) if error.code == ErrorCode::InvalidArgument
        ),
        "curseur mal formé attendu en InvalidArgument, obtenu {malformed:?}"
    );

    // Un reçu inconnu reste masqué : son existence ne se déduit pas du diagnostic du curseur.
    let unknown = Uuid::from_u128(0xf009_8554).to_string();
    let hidden = client
        .query(&receipt_history_query(
            project,
            0xf009_8555,
            &unknown,
            Some("collecte-terminee_1"),
        ))
        .await;
    assert!(
        matches!(
            &hidden,
            Err(ClientError::Remote(error)) if error.code == ErrorCode::NotFoundOrHidden
        ),
        "reçu inconnu attendu en NotFoundOrHidden, obtenu {hidden:?}"
    );

    // La reprise imposée est une nouvelle première page, sans curseur.
    let resumed = client
        .query(&receipt_history_query(
            project,
            0xf009_8556,
            receipt_id,
            None,
        ))
        .await?;
    assert_eq!(resumed.result, first_page.result);
    drop(client);
    daemon
        .shutdown_graceful("F009 curseur d'historique périmé")
        .await?;
    drop(daemon);
    Ok(())
}

// T-F009-005 / AC-F009-005 / REQ-KNOW-005
#[tokio::test]
async fn t_f009_005_reads_the_committed_discovery_page_after_restart()
-> Result<(), Box<dyn std::error::Error>> {
    let data = local_test_dir("f009-page-read-data")?;
    let rendezvous = local_test_dir("f009-page-read-rdv")?;
    let config = discovery_config(data.path(), rendezvous.path())?;
    let project = ProjectId::from_u128(0xf009_4010);
    let (daemon, mut client) = start(config.clone()).await;
    let intent = declare_registry_intent(&mut client, project).await?;
    let (discover, _) = discover_project_registry(&client, project, &intent);
    let receipt = client.send_command(&discover).await?;
    assert_eq!(receipt.state, ReceiptState::Completed);
    let result_ref = receipt
        .result_ref
        .as_deref()
        .ok_or("le reçu doit référencer la page engagée")?;

    drop(client);
    daemon.shutdown_graceful("F009 page engagée").await?;
    drop(daemon);

    let db_path = StoreConfig::new(data.path()).db_path;
    let query_id = receipt.aggregate_id;
    let command_id = receipt.command_id;
    let receipt_id = receipt.receipt_id;
    let expected_page = tokio::task::spawn_blocking(move || -> Result<Value, StoreError> {
        let db = rusqlite::Connection::open_with_flags(
            db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let page_json: String = db.query_row(
            "SELECT page_json FROM discovery_queries
             WHERE project_id=?1 AND query_id=?2 AND command_id=?3 AND command_receipt_id=?4",
            rusqlite::params![
                project.to_string(),
                query_id.to_string(),
                command_id.to_string(),
                receipt_id.to_string(),
            ],
            |row| row.get(0),
        )?;
        serde_json::from_str(&page_json).map_err(StoreError::from)
    })
    .await??;

    let (daemon, mut client) = start(config).await;
    let query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xf009_4050),
        query_type: "GetCommandReceipt".to_owned(),
        project_id: Some(project),
        payload: serde_json::Map::from_iter([
            ("command_id".to_owned(), json!(command_id)),
            ("result_ref".to_owned(), json!(result_ref)),
        ]),
    };
    let projection = client.query(&query).await;
    let mut invalid = query.clone();
    invalid.request_id = RequestId::from_u128(0xf009_4051);
    invalid
        .payload
        .insert("result_ref".to_owned(), json!("discovery-query:invalide"));
    let malformed = client.query(&invalid).await;
    drop(client);
    daemon.shutdown_graceful("F009 page relue").await?;
    drop(daemon);

    let projection = projection?;
    assert_eq!(projection.request_id, query.request_id);
    assert_eq!(projection.result, expected_page);
    let watermark = projection.watermark.ok_or("watermark de page attendu")?;
    assert_eq!(watermark.stream_id, receipt.event_cursor.stream_id);
    assert!(watermark.sequence >= receipt.event_cursor.sequence);
    assert!(matches!(
        malformed,
        Err(ClientError::Remote(error)) if error.code == ErrorCode::InvalidArgument
    ));
    Ok(())
}

// T-F009-008 / T-F009-009 / REQ-KNOW-008 / REQ-KNOW-009
#[tokio::test]
async fn t_f009_009_records_and_replays_a_creation_decision()
-> Result<(), Box<dyn std::error::Error>> {
    let data = local_test_dir("f009-decision-data")?;
    let rendezvous = local_test_dir("f009-decision-rdv")?;
    let config = discovery_config(data.path(), rendezvous.path())?;
    let project = ProjectId::from_u128(0xf009_5010);
    let (daemon, mut client) = start(config.clone()).await;
    let intent = declare_registry_intent(&mut client, project).await?;
    let (discover, scope) = discover_project_registry(&client, project, &intent);
    let search = client.send_command(&discover).await?;
    assert_eq!(search.state, ReceiptState::Completed);
    assert_eq!(search.command_id, discover.command_id);
    assert_eq!(search.aggregate_id, discover.aggregate_id);
    let (query_id, catalog_revision) =
        read_empty_registry_page(&mut client, project, &intent, &search, &scope).await?;

    let other_project = ProjectId::from_u128(0xf009_5070);
    let unrelated = command(
        &client,
        other_project,
        0xf009_5071,
        other_project.as_uuid(),
        "CreateProject",
        json!({"name": "Autre projet F009", "weight": 1}),
    );
    let later = client.send_command(&unrelated).await?;
    assert_eq!(later.state, ReceiptState::Completed);
    assert!(later.event_cursor.sequence > search.event_cursor.sequence);

    let mut decision = creation_decision(&client, project, &intent, query_id, catalog_revision);
    let recorded = client.send_command(&decision).await;
    drop(client);
    daemon.shutdown_graceful("F009 décision soumise").await?;
    drop(daemon);

    let receipt = recorded?;
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(receipt.command_id, decision.command_id);
    assert_eq!(receipt.aggregate_id, decision.aggregate_id);
    assert_eq!(receipt.new_revision, Revision::new(1));
    let discovery_receipt_id: Uuid = receipt
        .result_ref
        .as_deref()
        .ok_or("UUID du reçu de découverte attendu")?
        .parse()?;
    assert!(!discovery_receipt_id.is_nil());
    assert_ne!(discovery_receipt_id, receipt.receipt_id.as_uuid());

    let (daemon, mut client) = start(config).await;
    decision.request_id = RequestId::from_u128(0xf009_5062);
    let replay = client.send_command(&decision).await;
    drop(client);
    daemon.shutdown_graceful("F009 décision rejouée").await?;
    drop(daemon);
    assert_eq!(replay?, receipt);
    assert_retained_decision(
        data.path(),
        project,
        &intent,
        &search,
        &receipt,
        discovery_receipt_id,
        catalog_revision,
    )
}

// T-F009-005 / REQ-KNOW-004/005/008/011.
// interfaces.md, « Lecture bornée GetDiscoveryReceipt ».
#[tokio::test]
async fn t_f009_005_reads_retained_discovery_receipt_in_blocks()
-> Result<(), Box<dyn std::error::Error>> {
    let data = local_test_dir("f009-receipt-blocks")?;
    let rendezvous = local_test_dir("f009-receipt-blocks-rdv")?;
    let config = discovery_config(data.path(), rendezvous.path())?;
    let project = ProjectId::from_u128(0xf009_8010);
    let (daemon, mut client) = start(config.clone()).await;
    let frame_limit = usize::try_from(client.hello().max_frame_bytes)?;
    let intent = declare_registry_intent(&mut client, project).await?;
    let (discover, scope) = discover_project_registry(&client, project, &intent);
    let search = client.send_command(&discover).await?;
    assert_eq!(search.state, ReceiptState::Completed);
    let (query_id, catalog_revision) =
        read_empty_registry_page(&mut client, project, &intent, &search, &scope).await?;
    let mut decision = creation_decision(&client, project, &intent, query_id, catalog_revision);
    fill_discovery_decision_frame(&mut decision, frame_limit)?;
    let recorded = client.send_command(&decision).await?;
    assert_eq!(recorded.state, ReceiptState::Completed);
    assert_eq!(recorded.aggregate_id, decision.aggregate_id);
    let receipt_id: Uuid = recorded
        .result_ref
        .as_deref()
        .ok_or("UUID F009 attendu")?
        .parse()?;
    assert!(!receipt_id.is_nil());
    assert_ne!(receipt_id, recorded.receipt_id.as_uuid());
    drop(decision);
    drop(client);
    daemon
        .shutdown_graceful("F009 reçu à relire par blocs")
        .await?;
    drop(daemon);

    let (retained, digest) = retained_discovery_artifact(data.path(), receipt_id)?;
    let artifact_size = retained.len();
    assert!(
        artifact_size > frame_limit,
        "le reçu conservé de {artifact_size} octets doit dépasser la trame de {frame_limit} octets"
    );

    let (daemon, mut client) = start(config).await;
    let get = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xf009_8050),
        query_type: "GetDiscoveryReceipt".to_owned(),
        project_id: Some(project),
        payload: serde_json::Map::from_iter([
            ("receipt_id".to_owned(), json!(receipt_id)),
            ("page_size".to_owned(), json!(1)),
        ]),
    };
    let projection = client.query(&get).await.map_err(|error| {
        format!(
            "GetDiscoveryReceipt du reçu de {artifact_size} octets (trame de {frame_limit} octets) a échoué ({error})"
        )
    })?;
    assert_eq!(projection.request_id, get.request_id);
    let watermark = projection.watermark.ok_or("watermark de lecture attendu")?;
    assert_eq!(watermark.stream_id, recorded.event_cursor.stream_id);
    assert!(watermark.sequence >= recorded.event_cursor.sequence);
    assert!(serde_json::to_vec(&projection)?.len() <= frame_limit);
    let result = projection.result;
    assert_eq!(result.get("project_id"), Some(&json!(project)));
    assert!(result.get("receipt").is_none());
    let artifact = result
        .get("receipt_artifact")
        .ok_or("référence F009 attendue")?;
    assert_eq!(
        artifact,
        &json!({
            "kind": "discovery_receipt",
            "receipt_id": receipt_id,
            "schema_version": "unleash.discovery.v1",
            "digest": digest.as_prefixed_str(),
            "size_bytes": artifact_size,
            "media_type": "application/json",
        })
    );
    assert!(matches!(
        result.get("current_freshness").and_then(Value::as_str),
        Some("valid" | "stale" | "unknown")
    ));
    assert_eq!(result.get("use_state"), Some(&json!("unused")));
    let history = result.get("history").ok_or("historique borné attendu")?;
    assert_eq!(history.get("items"), Some(&json!([])));
    assert_eq!(history.get("next_cursor"), Some(&Value::Null));
    let bytes = read_discovery_artifact(&mut client, project, artifact, &retained).await?;
    assert_eq!(bytes.len(), artifact_size);
    assert_eq!(Sha256Digest::from_bytes(&bytes), digest);
    assert!(
        bytes == retained,
        "les octets relus diffèrent du fichier conservé"
    );
    assert_canonical_discovery_receipt(&bytes, receipt_id, query_id)?;
    drop(client);
    daemon
        .shutdown_graceful("F009 artefact intégral relu")
        .await?;
    Ok(())
}

// T-F009-005 / REQ-KNOW-004. Les deux lectures utilisent le même Store.
#[tokio::test]
async fn t_f009_005_hides_next_receipt_block_after_project_suspension()
-> Result<(), Box<dyn std::error::Error>> {
    let data = local_test_dir("f009-receipt-scope")?;
    let rendezvous = local_test_dir("f009-receipt-scope-rdv")?;
    let config = discovery_config(data.path(), rendezvous.path())?;
    let project = ProjectId::from_u128(0xf009_9010);
    let (daemon, mut client) = start(config).await;
    let intent = declare_registry_intent(&mut client, project).await?;
    let (discover, scope) = discover_project_registry(&client, project, &intent);
    let search = client.send_command(&discover).await?;
    assert_eq!(search.state, ReceiptState::Completed);
    let (query_id, catalog_revision) =
        read_empty_registry_page(&mut client, project, &intent, &search, &scope).await?;
    let decision = creation_decision(&client, project, &intent, query_id, catalog_revision);
    let recorded = client.send_command(&decision).await?;
    assert_eq!(recorded.state, ReceiptState::Completed);
    assert_eq!(recorded.aggregate_id, decision.aggregate_id);
    let receipt_id: Uuid = recorded
        .result_ref
        .as_deref()
        .ok_or("UUID F009 attendu")?
        .parse()?;
    drop(client);
    daemon
        .shutdown_graceful("F009 reçu créé avant restriction")
        .await?;
    drop(daemon);

    let store_config = StoreConfig::new(data.path());
    let operator = ActorId::new("fixture:f009-receipt-scope-operator")?;
    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(store_config)?;
        let result = assert_receipt_hidden_after_suspension(
            &store,
            project,
            intent.aggregate_id,
            receipt_id,
            operator,
        );
        store.shutdown()?;
        result
    })
    .await??;
    Ok(())
}

fn assert_receipt_hidden_after_suspension(
    store: &UnleashStore,
    project: ProjectId,
    intent_id: Uuid,
    receipt_id: Uuid,
    operator: ActorId,
) -> Result<(), StoreError> {
    let (actor, caller) = discovery_scope_actors(store, project, intent_id, operator)?;
    let artifact = store
        .get_discovery_receipt_snapshot(&actor, project, &receipt_id.to_string())?
        .value
        .artifact;
    let first = store
        .read_discovery_receipt_block_snapshot(&actor, project, artifact, 0, 1)?
        .value;
    assert_eq!(first.bytes.as_slice(), b"{");
    let next_offset = first
        .next_offset_bytes
        .ok_or_else(|| StoreError::InvariantViolation("Offset suivant attendu".to_owned()))?;
    assert_eq!(next_offset, 1);

    let outcome = change_actor_scope(
        store,
        &caller,
        actor.as_str(),
        Some(project),
        0xf009_9070,
        ActorScopeTransition::Suspend,
    )?;
    let CommitOutcome::Committed(suspension) = outcome else {
        return Err(StoreError::InvariantViolation(
            "Nouveau reçu de suspension attendu".to_owned(),
        ));
    };
    assert_eq!(suspension.state, ReceiptState::Completed);
    let state = store
        .get_subject_suspension(
            SubjectKind::Actor,
            actor.as_str(),
            "project",
            &project.to_string(),
        )?
        .ok_or_else(|| {
            StoreError::InvariantViolation("Suspension du projet introuvable".to_owned())
        })?;
    assert_eq!(state.status, SubjectStatus::Suspended);
    assert_eq!(state.revision, suspension.new_revision);
    assert_eq!(state.acted_by_actor, caller.actor_id.as_str());

    let second =
        store.read_discovery_receipt_block_snapshot(&actor, project, artifact, next_offset, 1);
    assert!(
        matches!(&second, Err(StoreError::NotFound(_))),
        "le bloc suivant doit être masqué, résultat {second:?}"
    );
    Ok(())
}

fn assert_canonical_discovery_receipt(
    bytes: &[u8],
    receipt_id: Uuid,
    query_id: Uuid,
) -> Result<(), Box<dyn std::error::Error>> {
    let receipt: Value = serde_json::from_slice(bytes)?;
    assert!(
        canonicalize_to_vec(&receipt)?.as_slice() == bytes,
        "préimage RFC 8785 attendue"
    );
    assert_eq!(receipt.get("receipt_id"), Some(&json!(receipt_id)));
    assert_eq!(receipt.get("query_ids"), Some(&json!([query_id])));
    Ok(())
}

fn fill_discovery_decision_frame(
    decision: &mut CommandEnvelope,
    frame_limit: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    const PREFIX: &str = "Reçu synthétique. ";
    const PATTERN: &str = "Registre technique du projet vide. ";
    *decision
        .payload
        .get_mut("justification")
        .ok_or("motif attendu")? = Value::String(String::new());
    // La justification reste dans la trame de commande. Le reçu ajoute ses métadonnées.
    let fixed_size = serde_json::to_vec(decision)?.len() + PREFIX.len();
    let tail_size = frame_limit
        .checked_sub(fixed_size)
        .ok_or("trame de commande trop petite")?;
    let mut justification = PATTERN.repeat(tail_size.div_ceil(PATTERN.len()));
    justification.truncate(tail_size);
    justification.insert_str(0, PREFIX);
    *decision
        .payload
        .get_mut("justification")
        .ok_or("motif attendu")? = Value::String(justification);
    assert_eq!(serde_json::to_vec(decision)?.len(), frame_limit);
    Ok(())
}

fn retained_discovery_artifact(
    data: &Path,
    receipt_id: Uuid,
) -> Result<(Vec<u8>, Sha256Digest), Box<dyn std::error::Error>> {
    let config = StoreConfig::new(data);
    let db = rusqlite::Connection::open_with_flags(
        config.db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let (hash, path, length): (String, String, i64) = db.query_row(
        "SELECT r.content_hash, o.relative_path, o.byte_length
         FROM discovery_receipts r JOIN discovery_receipt_details d USING (discovery_receipt_id)
         JOIN object_records o ON o.object_hash=r.content_hash
              AND o.object_generation=d.object_generation AND o.state='live'
              AND o.media_type='application/json'
         JOIN object_references f ON f.object_hash=o.object_hash AND f.state='live'
              AND f.owner_kind='discovery_receipt' AND f.owner_id=r.discovery_receipt_id
              AND f.source_field='content_hash'
         WHERE r.discovery_receipt_id=?1",
        [receipt_id.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let bytes = std::fs::read(config.artifacts_dir.join(path))?;
    let digest = Sha256Digest::from_bytes(&bytes);
    assert_eq!(bytes.len(), usize::try_from(length)?);
    assert_eq!(digest.as_prefixed_str(), hash);
    Ok((bytes, digest))
}

async fn read_discovery_artifact(
    client: &mut UnleashClient,
    project: ProjectId,
    reference: &Value,
    retained: &[u8],
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let marker = retained
        .windows(2)
        .position(|pair| pair == "é".as_bytes())
        .ok_or("caractère UTF-8 à couper entre deux blocs")?;
    let cut = marker + 1;
    let mut reconstructed = Vec::with_capacity(retained.len());
    loop {
        let offset = reconstructed.len();
        let limit = match offset {
            0 => 1,
            offset if offset < cut => cut - offset,
            _ => 1_048_576,
        };
        let (block, next) =
            read_discovery_artifact_block(client, project, reference, retained, offset, limit)
                .await?;
        reconstructed.extend(block);
        if next.is_none() {
            break;
        }
    }
    let (end, next) =
        read_discovery_artifact_block(client, project, reference, retained, retained.len(), 1)
            .await?;
    assert!(end.is_empty());
    assert_eq!(next, None);
    Ok(reconstructed)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiscoveryArtifactBlock {
    project_id: ProjectId,
    artifact_ref: Value,
    offset_bytes: usize,
    data_base64: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    next_offset_bytes: Option<usize>,
}

async fn read_discovery_artifact_block(
    client: &mut UnleashClient,
    project: ProjectId,
    reference: &Value,
    retained: &[u8],
    offset: usize,
    limit: usize,
) -> Result<(Vec<u8>, Option<usize>), Box<dyn std::error::Error>> {
    let offset_bytes = u64::try_from(offset)?;
    let request = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xf009_8100 + u128::from(offset_bytes)),
        query_type: "ReadArtifact".to_owned(),
        project_id: Some(project),
        payload: serde_json::Map::from_iter([
            ("artifact_ref".to_owned(), reference.clone()),
            ("offset_bytes".to_owned(), json!(offset_bytes)),
            ("limit_bytes".to_owned(), json!(limit)),
        ]),
    };
    let response = client.query(&request).await?;
    assert_eq!(response.request_id, request.request_id);
    assert!(response.watermark.is_some());
    assert!(
        serde_json::to_vec(&response)?.len() <= usize::try_from(client.hello().max_frame_bytes)?
    );
    let block: DiscoveryArtifactBlock = serde_json::from_value(response.result)?;
    assert_eq!(block.project_id, project);
    assert_eq!(&block.artifact_ref, reference);
    assert_eq!(block.offset_bytes, offset);
    assert!(
        block
            .next_offset_bytes
            .is_none_or(|next| offset < next && next < retained.len())
    );
    let end = block.next_offset_bytes.unwrap_or(retained.len());
    let expected = retained
        .get(offset..end)
        .ok_or("plage du bloc hors de l'artefact")?;
    assert!(expected.len() <= limit);
    // Réutilise le décodeur base64 strict du protocole avec la preuve des octets conservés.
    let decoded = ClientUploadSegment {
        command_id: CommandId::from_u128(0xf009_8051),
        segment_index: 0,
        total_segments: 1,
        byte_offset: 0,
        byte_length: u32::try_from(expected.len())?,
        data_base64: block.data_base64,
        sha256: Sha256Digest::from_bytes(expected),
    }
    .decode_and_validate()?;
    assert!(
        decoded.as_slice() == expected,
        "bloc différent à l'offset {offset}"
    );
    assert_eq!(
        block.next_offset_bytes,
        (end < retained.len()).then_some(offset + decoded.len())
    );
    Ok((decoded, block.next_offset_bytes))
}

// T-F009-009 / REQ-KNOW-009
#[tokio::test]
async fn t_f009_009_refuses_a_decision_after_project_catalog_advances()
-> Result<(), Box<dyn std::error::Error>> {
    let data = local_test_dir("f009-decision-stale")?;
    let rendezvous = local_test_dir("f009-decision-stale-rdv")?;
    let config = discovery_config(data.path(), rendezvous.path())?;
    let project = ProjectId::from_u128(0xf009_7010);
    let (daemon, mut client) = start(config.clone()).await;
    let intent = declare_registry_intent(&mut client, project).await?;
    let (discover, scope) = discover_project_registry(&client, project, &intent);
    let search = client.send_command(&discover).await?;
    assert_eq!(search.state, ReceiptState::Completed);
    let (query_id, catalog_revision) =
        read_empty_registry_page(&mut client, project, &intent, &search, &scope).await?;
    drop(client);
    daemon
        .shutdown_graceful("F009 preuve initiale engagée")
        .await?;
    drop(daemon);

    populate_project_registry(data.path(), project).await?;
    let (daemon, mut client) = start(config).await;
    let decision = creation_decision(&client, project, &intent, query_id, catalog_revision);
    let outcome = client.send_command(&decision).await;
    assert!(
        matches!(
            &outcome,
            Err(ClientError::Remote(error))
                if error.code == ErrorCode::ContractViolation
                    && error.reason_code == Some(ReasonCode::ReceiptStale)
                    && error.command_id == Some(decision.command_id)
        ),
        "RECEIPT_STALE attendu après changement du catalogue, obtenu {outcome:?}"
    );
    drop(client);
    daemon
        .shutdown_graceful("F009 décision périmée refusée")
        .await?;
    drop(daemon);

    let db = rusqlite::Connection::open_with_flags(
        StoreConfig::new(data.path()).db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let effects: i64 = db.query_row(
        "SELECT
            (SELECT COUNT(*) FROM discovery_receipts) +
            (SELECT COUNT(*) FROM discovery_receipt_details) +
            (SELECT COUNT(*) FROM command_receipts WHERE command_id=?1) +
            (SELECT COUNT(*) FROM events WHERE event_type='DiscoveryReceiptRecorded') +
            (SELECT COUNT(*) FROM object_references WHERE owner_kind='discovery_receipt') +
            (SELECT COUNT(*) FROM object_pins WHERE owner_kind='discovery_receipt')",
        [decision.command_id.to_string()],
        |row| row.get(0),
    )?;
    assert_eq!(effects, 0, "aucun effet de décision ni préparation CAS");
    Ok(())
}

fn creation_decision(
    client: &UnleashClient,
    project: ProjectId,
    intent: &CommandReceipt,
    query_id: Uuid,
    catalog_revision: u64,
) -> CommandEnvelope {
    command(
        client,
        project,
        0xf009_5060,
        Uuid::from_u128(0xf009_5061),
        "RecordDiscoveryDecision",
        json!({
            "intent_id": intent.aggregate_id,
            "intent_revision": intent.new_revision,
            "query_ids": [query_id],
            "purpose": "pre_creation",
            "decision": "create",
            "strategy": "new",
            "candidate_ids": [],
            "justification": "Aucune ressource pertinente dans le registre du projet.",
            "target_resource_id": null,
            "target_version_ref": null,
            "supersedes_receipt_id": null,
            "creation_use_id": null,
            "expected_catalog_revision": catalog_revision,
        }),
    )
}

fn assert_retained_decision(
    data: &Path,
    project: ProjectId,
    intent: &CommandReceipt,
    search: &CommandReceipt,
    receipt: &CommandReceipt,
    discovery_receipt_id: Uuid,
    catalog_revision: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    let config = StoreConfig::new(data);
    let db = rusqlite::Connection::open_with_flags(
        config.db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let (digest, relative_path, size, principal, scope_revision, base_count, detail_count, event_count) =
        db.query_row(
            "SELECT b.content_hash, o.relative_path, o.byte_length,
                    p.principal_id, q.project_revision,
                    (SELECT COUNT(*) FROM discovery_receipts),
                    (SELECT COUNT(*) FROM discovery_receipt_details),
                    (SELECT COUNT(*) FROM events WHERE event_type='DiscoveryReceiptRecorded')
             FROM discovery_receipt_details d
             JOIN discovery_receipts b ON b.discovery_receipt_id=d.discovery_receipt_id
                  AND b.decision='create'
             JOIN discovery_queries q ON q.query_id=d.query_id AND q.project_id=d.project_id
             JOIN principals p ON p.principal_id=d.owner_principal_id
             JOIN command_receipts r ON r.receipt_id=d.command_receipt_id
                  AND r.authority_generation=b.authority_generation AND r.actor_id=p.actor_id
                  AND r.aggregate_id=d.decision_id AND r.state='completed'
             JOIN events e ON e.sequence=r.last_event_seq AND e.stream_id=?4
                  AND e.event_type='DiscoveryReceiptRecorded' AND e.aggregate_id=d.decision_id
                  AND e.project_id=d.project_id AND e.causation_kind='command'
                  AND e.causation_id=r.receipt_id AND e.causation_receipt_id=r.receipt_id
                  AND e.command_id=r.command_id AND e.actor_id=r.actor_id
             JOIN object_records o ON o.object_hash=b.content_hash
                  AND o.object_generation=d.object_generation AND o.state='live'
                  AND o.media_type='application/json'
             JOIN object_references f ON f.object_hash=o.object_hash AND f.state='live'
                  AND f.owner_kind='discovery_receipt' AND f.owner_id=b.discovery_receipt_id
                  AND f.source_field='content_hash'
             WHERE b.discovery_receipt_id=?1 AND r.receipt_id=?2 AND r.command_id=?3 AND e.sequence=?5
               AND d.project_id=?6 AND q.query_id=?7",
            rusqlite::params![
                discovery_receipt_id.to_string(),
                receipt.receipt_id.to_string(),
                receipt.command_id.to_string(),
                receipt.event_cursor.stream_id.to_string(),
                i64::try_from(receipt.event_cursor.sequence.as_u64())?,
                project.to_string(),
                search.aggregate_id.to_string(),
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, i64>(7)?,
                ))
            },
        )?;
    assert_eq!((base_count, detail_count, event_count), (1, 1, 1));
    let bytes = std::fs::read(config.artifacts_dir.join(relative_path))?;
    assert_eq!(bytes.len(), usize::try_from(size)?);
    assert_eq!(Sha256Digest::from_bytes(&bytes).as_prefixed_str(), digest);
    let artifact: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(unleash_protocol::canonicalize_to_vec(&artifact)?, bytes);
    assert_eq!(
        artifact.get("receipt_id"),
        Some(&json!(discovery_receipt_id))
    );
    assert_eq!(artifact.get("intent_id"), Some(&json!(intent.aggregate_id)));
    assert_eq!(
        artifact.get("query_ids"),
        Some(&json!([search.aggregate_id]))
    );
    assert_eq!(
        artifact.get("catalog_revision"),
        Some(&json!(catalog_revision))
    );
    assert_eq!(artifact.get("source_refs"), Some(&json!([])));
    assert_eq!(
        artifact.get("origin"),
        Some(&json!({
            "origin_kind": "control_plane",
            "principal_id": principal,
            "control_principal_id": principal,
            "cause": { "kind": "command_receipt", "id": receipt.receipt_id },
        })),
    );
    assert_decision_validation_basis(&artifact, intent, search, project, scope_revision)
}

fn assert_decision_validation_basis(
    artifact: &Value,
    intent: &CommandReceipt,
    search: &CommandReceipt,
    project: ProjectId,
    scope_revision: i64,
) -> Result<(), Box<dyn std::error::Error>> {
    let basis = artifact
        .get("validation_basis")
        .ok_or("base de validation attendue")?;
    assert_eq!(
        basis.get("intent_revision"),
        Some(&json!(intent.new_revision))
    );
    assert_eq!(basis.get("scope_ref"), Some(&json!(project)));
    assert_eq!(basis.get("scope_revision"), Some(&json!(scope_revision)));
    assert_eq!(basis.get("event_cursor"), Some(&json!(search.event_cursor)));
    assert_eq!(
        basis.get("policy_version_ref"),
        Some(&json!("discovery-policy:project-registry-pre-creation@1")),
    );
    assert_eq!(
        basis.get("validator_version"),
        Some(&json!(
            "discovery-validator:project-registry-pre-creation@1"
        )),
    );
    assert_eq!(basis.get("max_age_ms"), Some(&json!(300_000)));
    let valid_until = basis
        .get("valid_until")
        .and_then(Value::as_str)
        .ok_or("échéance de la preuve attendue")?;
    assert_eq!(
        chrono::DateTime::parse_from_rfc3339(valid_until)?.timestamp_millis(),
        search.accepted_at.timestamp_millis() + 300_000,
    );
    Ok(())
}

async fn read_empty_registry_page(
    client: &mut UnleashClient,
    project: ProjectId,
    intent: &CommandReceipt,
    search: &CommandReceipt,
    scope: &Value,
) -> Result<(Uuid, u64), Box<dyn std::error::Error>> {
    let result_ref = format!("discovery-query:{}", search.aggregate_id);
    assert_eq!(search.result_ref.as_deref(), Some(result_ref.as_str()));
    let query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xf009_5050),
        query_type: "GetCommandReceipt".to_owned(),
        project_id: Some(project),
        payload: serde_json::Map::from_iter([
            ("command_id".to_owned(), json!(search.command_id)),
            ("result_ref".to_owned(), json!(result_ref)),
        ]),
    };
    let response = client.query(&query).await?;
    assert_eq!(response.request_id, query.request_id);
    let watermark = response.watermark.ok_or("watermark de page attendu")?;
    assert_eq!(watermark.stream_id, search.event_cursor.stream_id);
    assert!(watermark.sequence >= search.event_cursor.sequence);

    let page = response.result;
    assert_eq!(page.get("project_id"), Some(&json!(project)));
    assert_eq!(page.get("intent_id"), Some(&json!(intent.aggregate_id)));
    assert_eq!(
        page.get("intent_revision"),
        Some(&json!(intent.new_revision))
    );
    assert_eq!(page.get("command_id"), Some(&json!(search.command_id)));
    assert_eq!(page.get("result_ref"), Some(&json!(result_ref)));
    assert_eq!(page.get("results"), Some(&json!([])));
    assert_eq!(page.get("next_cursor"), Some(&Value::Null));
    let observed_at = page
        .pointer("/coverage/registry_observations/0/observed_at")
        .and_then(Value::as_str)
        .ok_or("visite datée du registre projet attendue")?;
    assert_eq!(
        chrono::DateTime::parse_from_rfc3339(observed_at)?.timestamp_millis(),
        search.accepted_at.timestamp_millis(),
    );
    assert_eq!(
        page.get("coverage"),
        Some(&json!({
            "status": "complete",
            "scope": scope,
            "limitations": [],
            "registry_observations": [{
                "entry_kind": "technical_resource",
                "scope_kind": "project",
                "scope_owner_key": project,
                "observed_at": observed_at,
            }],
        })),
    );

    let query_id: Uuid = serde_json::from_value(
        page.get("query_id")
            .cloned()
            .ok_or("identifiant de recherche attendu")?,
    )?;
    assert_eq!(query_id, search.aggregate_id);
    let catalog_revision = page
        .get("catalog_revision")
        .and_then(Value::as_u64)
        .ok_or("révision de catalogue attendue")?;
    Ok((query_id, catalog_revision))
}

// T-F009-005 / T-F009-009 / REQ-KNOW-005 / REQ-KNOW-009
#[tokio::test]
async fn t_f009_005_retains_actor_access_observation_for_a_discovery_query()
-> Result<(), Box<dyn std::error::Error>> {
    let data = local_test_dir("f009-access-data")?;
    let rendezvous = local_test_dir("f009-access-rdv")?;
    let config = discovery_config(data.path(), rendezvous.path())?;
    let project = ProjectId::from_u128(0xf009_6010);
    let (daemon, mut client) = start(config.clone()).await;
    let intent = declare_registry_intent(&mut client, project).await?;
    drop(client);
    daemon.shutdown_graceful("F009 intention déclarée").await?;
    drop(daemon);

    let store_config = StoreConfig::new(data.path());
    let db_path = store_config.db_path.clone();
    let intent_id = intent.aggregate_id;
    let operator = ActorId::new("fixture:f009-access-operator")?;
    let expected = tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(store_config)?;
        let observation = restore_discovery_actor_access(&store, project, intent_id, operator);
        store.shutdown()?;
        observation
    })
    .await??;

    let (daemon, mut client) = start(config).await;
    let (discover, scope) = discover_project_registry(&client, project, &intent);
    let search = client.send_command(&discover).await?;
    assert_eq!(search.state, ReceiptState::Completed);
    assert_eq!(search.command_id, discover.command_id);
    assert_eq!(search.aggregate_id, discover.aggregate_id);
    let (query_id, _) =
        read_empty_registry_page(&mut client, project, &intent, &search, &scope).await?;
    drop(client);
    daemon.shutdown_graceful("F009 recherche engagée").await?;
    drop(daemon);

    let db =
        rusqlite::Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let (observation, count): (String, i64) = db.query_row(
        "SELECT actor_suspensions_json,
                (SELECT COUNT(*) FROM discovery_query_access_observations)
         FROM discovery_query_access_observations WHERE query_id=?1",
        [query_id.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(count, 1);
    assert_eq!(observation, serde_json::to_string(&expected)?);
    Ok(())
}

fn restore_discovery_actor_access(
    store: &UnleashStore,
    project: ProjectId,
    intent_id: Uuid,
    operator: ActorId,
) -> Result<Value, StoreError> {
    let (actor, caller) = discovery_scope_actors(store, project, intent_id, operator)?;
    let project_scope =
        restore_actor_scope(store, &caller, actor.as_str(), Some(project), 0xf009_6070)?;
    let global_scope = restore_actor_scope(store, &caller, actor.as_str(), None, 0xf009_6080)?;
    Ok(json!([global_scope, project_scope]))
}

fn discovery_scope_actors(
    store: &UnleashStore,
    project: ProjectId,
    intent_id: Uuid,
    operator: ActorId,
) -> Result<(ActorId, CallerAuthority), StoreError> {
    let subject_id: String = store.read_snapshot(|conn, _| {
        conn.query_row(
            "SELECT p.actor_id FROM work_intents i
             JOIN principals p ON p.principal_id=i.owner_principal_id
             WHERE i.intent_id=?1 AND i.project_id=?2 AND p.state='active'",
            rusqlite::params![intent_id.to_string(), project.to_string()],
            |row| row.get(0),
        )
        .map_err(StoreError::from)
    })?;
    let actor = ActorId::new(subject_id)
        .map_err(|error| StoreError::InvariantViolation(error.to_string()))?;
    assert_ne!(actor, operator);
    store.register_principal(operator.as_str(), "user", operator.as_str())?;
    let caller = CallerAuthority {
        actor_id: operator,
        role: CallerRole::HumanOperator,
    };

    Ok((actor, caller))
}

fn restore_actor_scope(
    store: &UnleashStore,
    caller: &CallerAuthority,
    subject_id: &str,
    project: Option<ProjectId>,
    command_base: u128,
) -> Result<Value, StoreError> {
    let suspended = change_actor_scope(
        store,
        caller,
        subject_id,
        project,
        command_base,
        ActorScopeTransition::Suspend,
    )?;
    let resumed = change_actor_scope(
        store,
        caller,
        subject_id,
        project,
        command_base,
        ActorScopeTransition::Resume(suspended.receipt().new_revision),
    )?;
    let (scope_kind, scope_id) = actor_scope(project);
    let restored = store
        .get_subject_suspension(SubjectKind::Actor, subject_id, scope_kind, &scope_id)?
        .ok_or_else(|| StoreError::InvariantViolation("Sujet rétabli introuvable".to_owned()))?;
    assert_eq!(restored.status, SubjectStatus::Active);
    assert_eq!(restored.revision, resumed.receipt().new_revision);
    assert!(restored.revision > suspended.receipt().new_revision);
    Ok(json!({
        "revision": restored.revision,
        "scope_id": scope_id,
        "scope_kind": scope_kind,
    }))
}

fn actor_scope(project: Option<ProjectId>) -> (&'static str, String) {
    match project {
        Some(project) => ("project", project.to_string()),
        None => ("global", "global".to_owned()),
    }
}

#[derive(Clone, Copy)]
enum ActorScopeTransition {
    Suspend,
    Resume(Revision),
}

fn change_actor_scope(
    store: &UnleashStore,
    caller: &CallerAuthority,
    subject_id: &str,
    project: Option<ProjectId>,
    command_base: u128,
    transition: ActorScopeTransition,
) -> Result<CommitOutcome, StoreError> {
    let (scope_kind, scope_id) = actor_scope(project);
    let (command_type, id, expected_revision, mutation) = match transition {
        ActorScopeTransition::Suspend => (
            "SuspendSubject",
            command_base,
            Revision::INITIAL,
            CommandMutation::SuspendSubject {
                subject_kind: SubjectKind::Actor,
                subject_id: subject_id.to_owned(),
                scope_kind: scope_kind.to_owned(),
                scope_id,
                reason: "Suspension de la fixture F009".to_owned(),
                caller: caller.clone(),
                guard_propagated: false,
            },
        ),
        ActorScopeTransition::Resume(expected_revision) => (
            "ResumeSubject",
            command_base + 1,
            expected_revision,
            CommandMutation::ResumeSubject {
                subject_kind: SubjectKind::Actor,
                subject_id: subject_id.to_owned(),
                scope_kind: scope_kind.to_owned(),
                scope_id,
                reason: "Rétablissement de la fixture F009".to_owned(),
                caller: caller.clone(),
            },
        ),
    };
    let authority_generation = store.active_authority_generation()?;
    let aggregate_id = Uuid::from_u128(command_base + 2);
    store.commit_command(CommitCommandRequest {
        actor_id: caller.actor_id.clone(),
        envelope: CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(id),
            command_id: CommandId::from_u128(id),
            authority_generation,
            actor_ref: Some(caller.actor_id.as_str().to_owned()),
            project_id: project,
            aggregate_id,
            expected_revision,
            command_type: command_type.to_owned(),
            payload: serde_json::Map::new(),
        },
        target_aggregate: AggregateKind::SubjectSuspension,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation,
        events: Vec::new(),
        capacity_reservations: Vec::new(),
        budget_reservations: Vec::new(),
    })
}
