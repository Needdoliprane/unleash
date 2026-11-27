//! Décision humaine, couverture et reçu durables sans dépôt Git (T-F009-005 et T-F009-008).

use std::os::unix::fs::PermissionsExt;

use serde_json::{Value, json};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{CommandId, ProjectId, RequestId, Revision};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, ProtocolVersion, QueryEnvelope, ReceiptState,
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

#[allow(
    clippy::unwrap_used,
    reason = "Les requêtes de la fixture sont des objets JSON construits localement"
)]
fn query(project: ProjectId, id: u128, query_type: &str, payload: Value) -> QueryEnvelope {
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        query_type: query_type.to_owned(),
        project_id: Some(project),
        payload: serde_json::from_value(payload).unwrap(),
    }
}

#[tokio::test]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    reason = "Le parcours socket compare ensemble recherche, décision et reprise durable"
)]
async fn t_f009_005_008_reloads_human_discovery_receipt_without_git() {
    let data = local_test_dir("f009-discovery-data").unwrap();
    let rendezvous = local_test_dir("f009-discovery-rdv").unwrap();
    std::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let (daemon, mut client) = start(config.clone()).await;
    let epoch = client.hello().daemon_epoch;
    let project = ProjectId::from_u128(0xf009_0010);
    let other_project = ProjectId::from_u128(0xf009_0011);
    for (project_id, command_id) in [(project, 0xf009_0020), (other_project, 0xf009_0021)] {
        let create = command(
            &client,
            project_id,
            command_id,
            project_id.as_uuid(),
            "CreateProject",
            json!({"name": format!("F009-{command_id}"), "weight": 1}),
        );
        let receipt = client.send_command(&create).await.unwrap();
        assert_eq!(receipt.state, ReceiptState::Completed);
        assert_eq!(receipt.new_revision, Revision::new(1));
    }

    let intent = command(
        &client,
        project,
        0xf009_0030,
        Uuid::from_u128(0xf009_0031),
        "DeclareWorkIntent",
        json!({
            "category": "technical_resource",
            "objective": "Créer une procédure locale documentée",
            "mission_id": null,
            "constraints": [],
            "deadline_at": null
        }),
    );
    let intent_receipt = client.send_command(&intent).await.unwrap();
    assert_eq!(intent_receipt.state, ReceiptState::Completed);
    assert_eq!(intent_receipt.aggregate_id, intent.aggregate_id);
    assert_eq!(intent_receipt.new_revision, Revision::new(1));

    let other_intent = command(
        &client,
        other_project,
        0xf009_0032,
        Uuid::from_u128(0xf009_0033),
        "DeclareWorkIntent",
        json!({
            "category": "technical_resource",
            "objective": "Documenter une procédure dans le second projet",
            "mission_id": null,
            "constraints": [],
            "deadline_at": null
        }),
    );
    let other_intent_receipt = client.send_command(&other_intent).await.unwrap();
    assert_eq!(other_intent_receipt.state, ReceiptState::Completed);

    let scope = json!({
        "project_id": project,
        "repo_ids": [],
        "source_binding_ids": [],
        "registry_scopes": ["project"]
    });
    let discover = command(
        &client,
        project,
        0xf009_0040,
        Uuid::from_u128(0xf009_0041),
        "DiscoverResources",
        json!({
            "intent_id": intent_receipt.aggregate_id,
            "intent_revision": intent_receipt.new_revision,
            "resource_kinds": ["technical_resource"],
            "query": "procédure locale documentée",
            "scope": scope,
            "consumer_context_ref": null,
            "include_unmerged": false,
            "required_freshness": "current",
            "limit": 20
        }),
    );
    let discovery_command_receipt = client.send_command(&discover).await.unwrap();
    assert_eq!(discovery_command_receipt.state, ReceiptState::Completed);
    assert_eq!(discovery_command_receipt.aggregate_id, discover.aggregate_id);
    let discovery_ref = discovery_command_receipt.result_ref.as_deref().unwrap();
    let query_id =
        Uuid::parse_str(discovery_ref.strip_prefix("discovery-query:").unwrap()).unwrap();
    assert_eq!(query_id, discover.aggregate_id);
    let projection_query = query(
        project,
        0xf009_0042,
        "GetCommandReceipt",
        json!({"command_id": discover.command_id, "result_ref": discovery_ref}),
    );
    let projection = client.query(&projection_query).await.unwrap();
    assert!(projection.watermark.is_some());
    assert_eq!(projection.result["project_id"], json!(project));
    assert_eq!(projection.result["command_id"], json!(discover.command_id));
    assert_eq!(projection.result["result_ref"], json!(discovery_ref));
    assert_eq!(projection.result["query_id"], json!(query_id));
    assert_eq!(projection.result["intent_id"], json!(intent_receipt.aggregate_id));
    assert_eq!(projection.result["intent_revision"], json!(intent_receipt.new_revision));
    let coverage = &projection.result["coverage"];
    assert_eq!(coverage["status"], "complete");
    assert_eq!(coverage["scope"], scope);
    assert_eq!(coverage["limitations"], json!([]));
    let observations = coverage["registry_observations"].as_array().unwrap();
    assert_eq!(observations.len(), 1);
    let observed_registry = &observations[0];
    assert_eq!(observed_registry["scope_kind"], "project");
    assert_eq!(observed_registry["scope_owner_key"], json!(project));
    assert_eq!(observed_registry["entry_kind"], "technical_resource");
    assert!(observed_registry["observed_at"].is_string());
    assert_eq!(projection.result["results"], json!([]));
    assert!(projection.result["warnings"].is_array());
    assert!(projection.result["next_cursor"].is_null());
    let wrong_project = query(
        other_project,
        0xf009_0044,
        "GetCommandReceipt",
        json!({"command_id": discover.command_id, "result_ref": discovery_ref}),
    );
    let error = client.query(&wrong_project).await.unwrap_err();
    assert!(
        matches!(error, ClientError::Remote(ref error) if error.code == ErrorCode::NotFoundOrHidden)
    );
    let coverage_ref = projection.result["coverage_ref"].as_str().unwrap();
    assert!(!coverage_ref.is_empty());
    let catalog_revision = projection.result["catalog_revision"].as_u64().unwrap();

    let mut decision = command(
        &client,
        project,
        0xf009_0050,
        Uuid::from_u128(0xf009_0051),
        "RecordDiscoveryDecision",
        json!({
            "intent_id": intent_receipt.aggregate_id,
            "intent_revision": intent_receipt.new_revision,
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
            "expected_catalog_revision": catalog_revision
        }),
    );
    let mut cross_project_payload = decision.payload.clone();
    cross_project_payload.insert(
        "intent_id".into(),
        json!(other_intent_receipt.aggregate_id),
    );
    cross_project_payload.insert(
        "intent_revision".into(),
        json!(other_intent_receipt.new_revision),
    );
    let cross_project_decision = CommandEnvelope {
        request_id: RequestId::from_u128(0xf009_0053),
        command_id: CommandId::from_u128(0xf009_0053),
        project_id: Some(other_project),
        aggregate_id: Uuid::from_u128(0xf009_0054),
        payload: cross_project_payload,
        ..decision.clone()
    };
    let error = client.send_command(&cross_project_decision).await.unwrap_err();
    assert!(
        matches!(error, ClientError::Remote(ref error) if error.code == ErrorCode::NotFoundOrHidden)
    );

    let decision_receipt = client.send_command(&decision).await.unwrap();
    assert_eq!(decision_receipt.state, ReceiptState::Completed);
    let discovery_receipt_id =
        Uuid::parse_str(decision_receipt.result_ref.as_deref().unwrap()).unwrap();
    assert_ne!(discovery_receipt_id, Uuid::nil());
    assert_ne!(discovery_receipt_id, decision_receipt.receipt_id.as_uuid());
    let mut read = query(
        project,
        0xf009_0060,
        "GetDiscoveryReceipt",
        json!({"receipt_id": discovery_receipt_id, "page_size": 50}),
    );
    let before = client.query(&read).await.unwrap();
    let before_cursor = before.watermark.unwrap();
    let historical = &before.result["receipt"];
    assert_eq!(before.result["project_id"], json!(project));
    assert_eq!(historical["receipt_id"], json!(discovery_receipt_id));
    assert_eq!(historical["intent_id"], json!(intent_receipt.aggregate_id));
    assert_eq!(
        historical["validation_basis"]["intent_revision"],
        json!(intent_receipt.new_revision)
    );
    assert_eq!(historical["query_ids"], json!([query_id]));
    assert_eq!(historical["catalog_revision"], json!(catalog_revision));
    assert_eq!(historical["coverage_ref"], json!(coverage_ref));
    assert_eq!(historical["decision"], "create");
    assert_eq!(historical["strategy"], "new");
    assert!(historical["source_refs"]
        .as_array()
        .unwrap()
        .iter()
        .all(|source| source["source_kind"] != "git_snapshot"));
    assert_eq!(historical["origin"]["origin_kind"], "control_plane");
    assert!(
        historical["origin"]["principal_id"]
            .as_str()
            .is_some_and(|principal| !principal.is_empty())
    );
    assert_eq!(
        historical["origin"]["principal_id"],
        historical["origin"]["control_principal_id"]
    );
    assert_eq!(historical["origin"]["cause"]["kind"], "command_receipt");
    assert_eq!(historical["origin"]["cause"]["id"], json!(decision_receipt.receipt_id));
    assert!(historical["origin"].get("invocation_id").is_none());

    drop(client);
    daemon.shutdown_graceful("F009 reprise").await.unwrap();
    drop(daemon);
    let (daemon, mut client) = start(config).await;
    assert!(client.hello().daemon_epoch > epoch);
    let mut reread_projection = projection_query.clone();
    reread_projection.request_id = RequestId::from_u128(0xf009_0043);
    let persisted_projection = client.query(&reread_projection).await.unwrap();
    assert!(persisted_projection.watermark.is_some());
    assert_eq!(persisted_projection.result, projection.result);
    decision.request_id = RequestId::from_u128(0xf009_0052);
    assert_eq!(client.send_command(&decision).await.unwrap(), decision_receipt);
    read.request_id = RequestId::from_u128(0xf009_0061);
    let after = client.query(&read).await.unwrap();
    assert_eq!(after.result["receipt"], *historical);
    let after_cursor = after.watermark.unwrap();
    assert_eq!(after_cursor.stream_id, before_cursor.stream_id);
    assert!(after_cursor.sequence >= before_cursor.sequence);
    read.project_id = Some(other_project);
    read.request_id = RequestId::from_u128(0xf009_0062);
    let error = client.query(&read).await.unwrap_err();
    assert!(
        matches!(error, ClientError::Remote(ref error) if error.code == ErrorCode::NotFoundOrHidden)
    );
    drop(client);
    daemon.shutdown_graceful("F009 terminé").await.unwrap();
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

// T-F009-005 / AC-F009-005 / REQ-KNOW-005
#[tokio::test]
async fn t_f009_005_records_the_visited_empty_project_registry()
-> Result<(), Box<dyn std::error::Error>> {
    let data = local_test_dir("f009-query-data")?;
    let rendezvous = local_test_dir("f009-query-rdv")?;
    std::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))?;
    let (daemon, mut client) = start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    })
    .await;
    let project = ProjectId::from_u128(0xf009_2010);
    let create = command(
        &client,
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
        &client,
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

    let scope = json!({
        "project_id": project,
        "repo_ids": [],
        "source_binding_ids": [],
        "registry_scopes": ["project"]
    });
    let discover = command(
        &client,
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
    let store = unleash_store::StoreConfig::new(data.path());
    let db = rusqlite::Connection::open_with_flags(
        store.db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    assert_recorded_empty_project_registry(&db, project, &intent, &receipt, &scope)
}

fn assert_recorded_empty_project_registry(
    db: &rusqlite::Connection,
    project: ProjectId,
    intent: &unleash_protocol::CommandReceipt,
    receipt: &unleash_protocol::CommandReceipt,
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
             AND i.revision=q.intent_revision
         JOIN command_receipts r ON r.receipt_id=q.command_receipt_id AND r.command_id=q.command_id
         WHERE q.query_id=?1 AND q.project_id=?2 AND i.intent_id=?3 AND i.command_receipt_id=?4
             AND q.intent_revision=?5 AND r.receipt_id=?6 AND r.command_id=?7 AND r.state='completed'",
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
