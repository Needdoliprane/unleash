// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration IPC de bout en bout pour `FUN-005` / `F006` (`REQ-COMP-*`) :
//! compilation déterministe d'intentions NL vers des brouillons de workflows structurés,
//! détection d'ambiguïtés avec blocage de publication aveugle, refus fail-closed sur politique
//! modèle restrictive et provenance inspectable sur vrai daemon + `SQLite`.

#![expect(
    clippy::expect_used,
    clippy::too_many_lines,
    reason = "Suite d'intégration IPC sur vrai socket Unix avec assertions directes de contrat"
)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{
    AuthorityGeneration, CommandId, DraftId, ProjectId, RequestId, Revision, Sha256Digest,
};
use unleash_harness::ast;
use unleash_protocol::dto::SearchEventsResponse;
use unleash_protocol::dto::workflows_auto::{
    ListWorkflowsResponse, WorkflowSimulationProjection, WorkflowSimulationStatus,
};
use unleash_protocol::workflow_validation::{WorkflowValidationProfile, WorkflowValidationStatus};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, EventEnvelope, IpcError,
    ProtocolVersion, QueryEnvelope, QueryResponse, ReasonCode, ReceiptState, RunPage,
    WorkflowDraftProjection, WorkflowValidationProjection,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

struct IdGen(AtomicU64);

impl IdGen {
    fn new(seed: u64) -> Self {
        Self(AtomicU64::new(seed))
    }

    fn next(&self) -> u128 {
        u128::from(self.0.fetch_add(1, Ordering::Relaxed))
    }
}

fn obj(val: Value) -> Map<String, Value> {
    match val {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn cmd_env(
    auth: AuthorityGeneration,
    seq: &IdGen,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    expected_revision: Revision,
    command_type: &str,
    payload: Value,
) -> CommandEnvelope {
    let id = seq.next();
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xA2A0_0000_0000 + id),
        command_id: CommandId::from_u128(0xA2A1_0000_0000 + id),
        authority_generation: auth,
        actor_ref: None,
        project_id,
        aggregate_id,
        expected_revision,
        command_type: command_type.to_owned(),
        payload: obj(payload),
    }
}

fn qry_env(
    seq: &IdGen,
    project_id: Option<ProjectId>,
    query_type: &str,
    payload: Value,
) -> QueryEnvelope {
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xA2A2_0000_0000 + seq.next()),
        query_type: query_type.to_owned(),
        project_id,
        payload: obj(payload),
    }
}

fn decode_query<T: serde::de::DeserializeOwned>(resp: QueryResponse) -> T {
    serde_json::from_value(resp.result).expect("projection DTO valide attendue")
}

fn remote_err<T: std::fmt::Debug>(res: Result<T, ClientError>) -> IpcError {
    let msg = format!("erreur IPC distante attendue, reçu {res:?}");
    res.err()
        .and_then(|err| match err {
            ClientError::Remote(ipc) => Some(ipc),
            _ => None,
        })
        .expect(&msg)
}

async fn start_daemon(data_root: &Path, rdv_dir: &Path) -> (DaemonHandle, UnleashClient) {
    std::fs::set_permissions(rdv_dir, std::fs::Permissions::from_mode(0o700))
        .expect("chmod 0700 rendez-vous");
    let outcome = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data_root.to_path_buf()),
        rendezvous_dir: Some(rdv_dir.to_path_buf()),
        ..DaemonConfig::default()
    })
    .await
    .expect("démarrage du daemon");
    let handle = match outcome {
        DaemonStartOutcome::Started(handle) => Some(handle),
        _ => None,
    }
    .expect("daemon attendu dans l'état Started");
    let client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "w2a-test",
    ))
    .await
    .expect("connexion client IPC");
    (handle, client)
}

async fn connect_extra(handle: &DaemonHandle) -> UnleashClient {
    UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Gui,
        "w2a-observer",
    ))
    .await
    .expect("connexion second client IPC")
}

async fn create_project(
    client: &mut UnleashClient,
    auth: AuthorityGeneration,
    seq: &IdGen,
    pid: ProjectId,
    name: &str,
) {
    let rcpt = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(pid),
            pid.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({ "name": name, "weight": 2 }),
        ))
        .await
        .expect("CreateProject réussi");
    assert_eq!(rcpt.state, ReceiptState::Completed);
}

async fn set_project_model_policy(
    client: &mut UnleashClient,
    auth: AuthorityGeneration,
    seq: &IdGen,
    pid: ProjectId,
    expected_revision: Revision,
    model_policy_version: Value,
) -> Revision {
    let rcpt = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(pid),
            pid.as_uuid(),
            expected_revision,
            "SetSettings",
            json!({
                "scope_kind": "project",
                "scope_id": pid.to_string(),
                "patch": {
                    "confirm_retention_shortening": false,
                    "model_policy_version": model_policy_version
                }
            }),
        ))
        .await
        .expect("SetSettings model_policy_version réussi");
    assert_eq!(rcpt.state, ReceiptState::Accepted);
    rcpt.new_revision
}

async fn get_draft(
    client: &mut UnleashClient,
    seq: &IdGen,
    pid: ProjectId,
    draft_id: DraftId,
) -> WorkflowDraftProjection {
    decode_query(
        client
            .query(&qry_env(
                seq,
                Some(pid),
                "GetWorkflowDraft",
                json!({ "draft_id": draft_id }),
            ))
            .await
            .expect("GetWorkflowDraft réussi"),
    )
}

async fn find_intent_creation_event(
    client: &mut UnleashClient,
    seq: &IdGen,
    pid: ProjectId,
    draft_id: DraftId,
) -> EventEnvelope {
    let resp: SearchEventsResponse = decode_query(
        client
            .query(&qry_env(
                seq,
                Some(pid),
                "SearchEvents",
                json!({
                    "event_type": "WorkflowDraftCreatedFromIntent",
                    "aggregate_id": draft_id.as_uuid(),
                    "page_size": 10
                }),
            ))
            .await
            .expect("SearchEvents WorkflowDraftCreatedFromIntent réussi"),
    );
    resp.items
        .into_iter()
        .find(|ev| ev.aggregate_id == draft_id.as_uuid())
        .expect("événement WorkflowDraftCreatedFromIntent présent")
}

async fn normalize_validate_simulate_publish(
    client: &mut UnleashClient,
    auth: AuthorityGeneration,
    seq: &IdGen,
    pid: ProjectId,
    draft_id: DraftId,
    workflow_id: &str,
    expected_capabilities: &[&str],
) -> CommandReceipt {
    let norm_rcpt = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(pid),
            draft_id.as_uuid(),
            Revision::new(1),
            "NormalizeWorkflowDraft",
            json!({ "draft_id": draft_id, "draft_revision": 1 }),
        ))
        .await
        .expect("NormalizeWorkflowDraft réussi");
    assert_eq!(norm_rcpt.new_revision, Revision::new(2));

    let report_id = Uuid::from_u128(0xA2A3_0000_0000 + seq.next());
    let val_rcpt = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(pid),
            report_id,
            Revision::INITIAL,
            "ValidateWorkflowDraft",
            json!({
                "draft_id": draft_id,
                "draft_revision": 2,
                "catalogue_snapshot_ref": null
            }),
        ))
        .await
        .expect("ValidateWorkflowDraft réussi");
    assert_eq!(val_rcpt.state, ReceiptState::Completed);

    let report: WorkflowValidationProjection = decode_query(
        client
            .query(&qry_env(
                seq,
                Some(pid),
                "GetWorkflowValidation",
                json!({ "validation_report_id": report_id }),
            ))
            .await
            .expect("GetWorkflowValidation réussi"),
    );
    assert_eq!(report.status, WorkflowValidationStatus::Valid);
    assert!(report.diagnostics.is_empty());
    let digest = report.normalized_digest.expect("normalized_digest présent");
    assert_eq!(
        report.workflow_profile,
        Some(WorkflowValidationProfile::V1_2)
    );
    let expected_caps: Vec<String> = expected_capabilities
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    assert_eq!(report.required_capabilities, Some(expected_caps));

    let sim_rcpt = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(pid),
            draft_id.as_uuid(),
            Revision::INITIAL,
            "SimulateWorkflow",
            json!({
                "draft_id": draft_id,
                "validation_report_id": report_id.to_string(),
                "scenario_name": "w2a-check",
                "seed": 11,
                "max_paths": 8
            }),
        ))
        .await
        .expect("SimulateWorkflow réussi");
    let sim_id = sim_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("workflow-simulation:"))
        .expect("result_ref simulation");
    let sim_proj: WorkflowSimulationProjection = decode_query(
        client
            .query(&qry_env(
                seq,
                Some(pid),
                "GetWorkflowSimulation",
                json!({ "simulation_id": sim_id }),
            ))
            .await
            .expect("GetWorkflowSimulation réussi"),
    );
    // Without explicit `/input/...` fixtures, a compiled `for_each` DAG honestly reports
    // `BoundedPartial` (`items_unknown`) rather than falsely claiming `Completed`.
    assert!(
        matches!(
            sim_proj.result_status,
            WorkflowSimulationStatus::Completed | WorkflowSimulationStatus::BoundedPartial
        ),
        "unexpected simulation status: {:?}",
        sim_proj.result_status
    );

    let pub_rcpt = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(pid),
            draft_id.as_uuid(),
            Revision::new(2),
            "PublishWorkflowVersion",
            json!({
                "draft_id": draft_id,
                "draft_revision": 2,
                "validation_report_id": report_id,
                "normalized_digest": digest,
                "workflow_id": workflow_id,
                "expected_previous_version": 0
            }),
        ))
        .await
        .expect("PublishWorkflowVersion réussi");
    assert_eq!(pub_rcpt.state, ReceiptState::Completed);
    pub_rcpt
}

fn string_array_field(val: &Map<String, Value>, field: &str) -> Vec<String> {
    val.get(field)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn t_audit_w2a_codex_reproducer_distinct_dags_validate_and_publish() {
    let data = local_test_dir("w2a-codex-data").expect("dir data");
    let rdv = local_test_dir("w2a-codex-rdv").expect("dir rdv");
    let (daemon, mut client) = start_daemon(data.path(), rdv.path()).await;
    let auth = client.hello().authority_generation;
    let seq = IdGen::new(1);
    let pid = ProjectId::from_u128(0xAA01_0001);
    create_project(&mut client, auth, &seq, pid, "Audit W2A Codex Repro").await;

    let draft_invoices = DraftId::from_u128(0xAA01_0101);
    let draft_tables = DraftId::from_u128(0xAA01_0102);

    let r1 = client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            draft_invoices.as_uuid(),
            Revision::INITIAL,
            "DraftWorkflowFromIntent",
            json!({
                "intent_id": "codex-repro-1",
                "intent_text": "Classer des factures par date",
                "target_workflow_id": "wf.factures.date"
            }),
        ))
        .await
        .expect("DraftWorkflowFromIntent factures");
    assert_eq!(r1.state, ReceiptState::Completed);

    let r2 = client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            draft_tables.as_uuid(),
            Revision::INITIAL,
            "DraftWorkflowFromIntent",
            json!({
                "intent_id": "codex-repro-2",
                "intent_text": "Compter les lignes de chaque tableau",
                "target_workflow_id": "wf.tableaux.lignes"
            }),
        ))
        .await
        .expect("DraftWorkflowFromIntent tableaux");
    assert_eq!(r2.state, ReceiptState::Completed);

    let proj1 = get_draft(&mut client, &seq, pid, draft_invoices).await;
    let proj2 = get_draft(&mut client, &seq, pid, draft_tables).await;

    assert!(!proj1.text.contains("INTENT_DRAFT"));
    assert!(!proj2.text.contains("INTENT_DRAFT"));

    let doc1: Value = serde_json::from_str(&proj1.text).expect("JSON brouillon factures");
    let doc2: Value = serde_json::from_str(&proj2.text).expect("JSON brouillon tableaux");
    assert_ne!(doc1.pointer("/body/kind"), Some(&json!("fail")));
    assert_ne!(doc2.pointer("/body/kind"), Some(&json!("fail")));
    assert_ne!(
        doc1.get("body"),
        doc2.get("body"),
        "Deux intentions distinctes doivent produire des corps de workflow distincts"
    );

    let ast1 = ast::decode(proj1.text.as_bytes()).expect("AST valide pour factures");
    let ast2 = ast::decode(proj2.text.as_bytes()).expect("AST valide pour tableaux");
    assert_ne!(ast1.body().id(), ast2.body().id());
    assert!(proj1.text.contains("date"));
    assert!(proj2.text.contains("for_each"));

    let ev1 = find_intent_creation_event(&mut client, &seq, pid, draft_invoices).await;
    let ev2 = find_intent_creation_event(&mut client, &seq, pid, draft_tables).await;
    let assumptions1 = string_array_field(&ev1.payload, "assumptions");
    let open_q1 = string_array_field(&ev1.payload, "open_questions");
    let assumptions2 = string_array_field(&ev2.payload, "assumptions");
    let open_q2 = string_array_field(&ev2.payload, "open_questions");
    assert!(
        open_q1.is_empty(),
        "intention factures claire : {open_q1:?}"
    );
    assert!(
        open_q2.is_empty(),
        "intention tableaux claire : {open_q2:?}"
    );
    let expected_d1 = Sha256Digest::from_bytes("Classer des factures par date".as_bytes());
    let expected_d2 = Sha256Digest::from_bytes("Compter les lignes de chaque tableau".as_bytes());
    assert!(
        assumptions1
            .iter()
            .any(|a| a.contains(&expected_d1.as_prefixed_str())),
        "provenance intent_digest attendue dans {assumptions1:?}"
    );
    assert!(
        assumptions1
            .iter()
            .any(|a| a.contains("deterministic_local") && a.contains("model_calls_executed=0"))
    );
    assert!(
        assumptions2
            .iter()
            .any(|a| a.contains(&expected_d2.as_prefixed_str())),
        "provenance intent_digest attendue dans {assumptions2:?}"
    );

    // Zéro publication ou run implicite avant ValidateWorkflowDraft / PublishWorkflowVersion.
    let before_pub: ListWorkflowsResponse = decode_query(
        client
            .query(&qry_env(
                &seq,
                Some(pid),
                "ListWorkflows",
                json!({ "visibility": "published", "page_size": 10 }),
            ))
            .await
            .expect("ListWorkflows avant publication"),
    );
    assert!(before_pub.items.is_empty());

    let pub1 = normalize_validate_simulate_publish(
        &mut client,
        auth,
        &seq,
        pid,
        draft_invoices,
        "wf.factures.date",
        &[
            "workflow.date.extract",
            "workflow.input.acquire",
            "workflow.output.verify",
            "workflow.records.sort_by_date",
        ],
    )
    .await;
    let pub2 = normalize_validate_simulate_publish(
        &mut client,
        auth,
        &seq,
        pid,
        draft_tables,
        "wf.tableaux.lignes",
        &[
            "workflow.aggregate.summarize",
            "workflow.artifact.render",
            "workflow.table.count_rows",
            "workflow.table.discover",
        ],
    )
    .await;
    assert_ne!(pub1.result_ref, pub2.result_ref);

    let after_pub: ListWorkflowsResponse = decode_query(
        client
            .query(&qry_env(
                &seq,
                Some(pid),
                "ListWorkflows",
                json!({ "visibility": "published", "page_size": 10 }),
            ))
            .await
            .expect("ListWorkflows après publication"),
    );
    assert_eq!(after_pub.items.len(), 2);

    drop(client);
    daemon
        .shutdown_graceful("w2a codex done")
        .await
        .expect("stop");
}

#[tokio::test]
async fn t_audit_w2a_diverse_fr_en_intents_produce_distinct_valid_dags() {
    let data = local_test_dir("w2a-diverse-data").expect("dir data");
    let rdv = local_test_dir("w2a-diverse-rdv").expect("dir rdv");
    let (daemon, mut client) = start_daemon(data.path(), rdv.path()).await;
    let auth = client.hello().authority_generation;
    let seq = IdGen::new(1);
    let pid = ProjectId::from_u128(0xAA02_0001);
    create_project(&mut client, auth, &seq, pid, "Audit W2A Diverse").await;

    let intents = [
        (
            DraftId::from_u128(0xAA02_0101),
            "wf.reconcile.csv",
            "Reconcile monthly bank and invoice CSV exports",
        ),
        (
            DraftId::from_u128(0xAA02_0102),
            "wf.audit.report",
            "Build, test and verify weekly audit report",
        ),
        (
            DraftId::from_u128(0xAA02_0103),
            "wf.logs.email",
            "Extraire les adresses email des logs et produire un index JSON",
        ),
    ];

    let mut bodies = Vec::new();
    for (draft_id, wf_id, intent) in intents {
        let rcpt = client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                draft_id.as_uuid(),
                Revision::INITIAL,
                "DraftWorkflowFromIntent",
                json!({ "intent_text": intent, "target_workflow_id": wf_id }),
            ))
            .await
            .expect("DraftWorkflowFromIntent réussi");
        assert_eq!(rcpt.state, ReceiptState::Completed);
        let proj = get_draft(&mut client, &seq, pid, draft_id).await;
        assert!(!proj.text.contains("INTENT_DRAFT"));
        let doc: Value = serde_json::from_str(&proj.text).expect("JSON brouillon");
        assert_ne!(doc.pointer("/body/kind"), Some(&json!("fail")));
        ast::decode(proj.text.as_bytes()).expect("AST strict valide");

        let report_id = Uuid::from_u128(0xAA02_1000 + seq.next());
        client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                report_id,
                Revision::INITIAL,
                "ValidateWorkflowDraft",
                json!({
                    "draft_id": draft_id,
                    "draft_revision": 1,
                    "catalogue_snapshot_ref": null
                }),
            ))
            .await
            .expect("ValidateWorkflowDraft réussi");
        let report: WorkflowValidationProjection = decode_query(
            client
                .query(&qry_env(
                    &seq,
                    Some(pid),
                    "GetWorkflowValidation",
                    json!({ "validation_report_id": report_id }),
                ))
                .await
                .expect("GetWorkflowValidation réussi"),
        );
        assert_eq!(report.status, WorkflowValidationStatus::Valid);
        bodies.push(doc.get("body").cloned().expect("body"));
    }

    assert_ne!(bodies.first(), bodies.get(1));
    assert_ne!(bodies.get(1), bodies.get(2));
    assert_ne!(bodies.first(), bodies.get(2));

    drop(client);
    daemon
        .shutdown_graceful("w2a diverse done")
        .await
        .expect("stop");
}

#[tokio::test]
async fn t_audit_w2a_ambiguous_intent_persists_open_questions_and_blocks_blind_publication() {
    let data = local_test_dir("w2a-ambig-data").expect("dir data");
    let rdv = local_test_dir("w2a-ambig-rdv").expect("dir rdv");
    let (daemon, mut client) = start_daemon(data.path(), rdv.path()).await;
    let auth = client.hello().authority_generation;
    let seq = IdGen::new(1);
    let pid = ProjectId::from_u128(0xAA03_0001);
    create_project(&mut client, auth, &seq, pid, "Audit W2A Ambiguity").await;

    let cases = [
        (
            DraftId::from_u128(0xAA03_0101),
            "wf.ambig.donnees",
            "Fais le nécessaire sur mes données",
        ),
        (
            DraftId::from_u128(0xAA03_0102),
            "wf.ambig.fichiers",
            "Traite mes fichiers",
        ),
        (
            DraftId::from_u128(0xAA03_0103),
            "wf.ambig.conflit",
            "Classe les factures par date et supprime tout",
        ),
        (
            DraftId::from_u128(0xAA03_0104),
            "wf.ambig.english",
            "Do something with my files",
        ),
        (
            DraftId::from_u128(0xAA03_0105),
            "wf.ambig.stuff",
            "Organize my stuff later",
        ),
    ];

    for (draft_id, wf_id, intent) in cases {
        let rcpt = client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                draft_id.as_uuid(),
                Revision::INITIAL,
                "DraftWorkflowFromIntent",
                json!({ "intent_text": intent, "target_workflow_id": wf_id }),
            ))
            .await
            .expect("DraftWorkflowFromIntent ambigu doit persister un brouillon");
        assert_eq!(rcpt.state, ReceiptState::Completed);

        let proj = get_draft(&mut client, &seq, pid, draft_id).await;
        assert!(!proj.text.contains("INTENT_DRAFT"));
        ast::decode(proj.text.as_bytes()).expect("brouillon ambigu décodable");

        let ev = find_intent_creation_event(&mut client, &seq, pid, draft_id).await;
        let open_questions = string_array_field(&ev.payload, "open_questions");
        let assumptions = string_array_field(&ev.payload, "assumptions");
        assert!(
            !open_questions.is_empty(),
            "l'intention ambiguë `{intent}` doit produire des open_questions, reçu {ev:?}"
        );
        assert!(
            assumptions
                .iter()
                .any(|a| a.starts_with("unresolved_body_sha256:")),
            "verrou unresolved_body_sha256 attendu dans {assumptions:?}"
        );
    }

    // Zéro publication ou exécution implicite.
    let published: ListWorkflowsResponse = decode_query(
        client
            .query(&qry_env(
                &seq,
                Some(pid),
                "ListWorkflows",
                json!({ "visibility": "published", "page_size": 10 }),
            ))
            .await
            .expect("ListWorkflows"),
    );
    assert!(published.items.is_empty());
    let runs: RunPage = decode_query(
        client
            .query(&qry_env(&seq, Some(pid), "ListRuns", json!({})))
            .await
            .expect("ListRuns"),
    );
    assert!(runs.items.is_empty());

    // Publication aveugle du brouillon ambigu bloquée tant que non clarifié / édité.
    let target_draft = DraftId::from_u128(0xAA03_0101);
    let norm = client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            target_draft.as_uuid(),
            Revision::new(1),
            "NormalizeWorkflowDraft",
            json!({ "draft_id": target_draft, "draft_revision": 1 }),
        ))
        .await
        .expect("NormalizeWorkflowDraft sur brouillon ambigu");
    let report_id = Uuid::from_u128(0xAA03_0901);
    client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            report_id,
            Revision::INITIAL,
            "ValidateWorkflowDraft",
            json!({
                "draft_id": target_draft,
                "draft_revision": norm.new_revision,
                "catalogue_snapshot_ref": null
            }),
        ))
        .await
        .expect("ValidateWorkflowDraft inspectable");
    let report: WorkflowValidationProjection = decode_query(
        client
            .query(&qry_env(
                &seq,
                Some(pid),
                "GetWorkflowValidation",
                json!({ "validation_report_id": report_id }),
            ))
            .await
            .expect("GetWorkflowValidation"),
    );
    let blind_pub = remote_err(
        client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                target_draft.as_uuid(),
                norm.new_revision,
                "PublishWorkflowVersion",
                json!({
                    "draft_id": target_draft,
                    "draft_revision": norm.new_revision,
                    "validation_report_id": report_id,
                    "normalized_digest": report.normalized_digest.expect("digest"),
                    "workflow_id": "wf.ambig.donnees",
                    "expected_previous_version": 0
                }),
            ))
            .await,
    );
    assert_eq!(blind_pub.code, ErrorCode::InvalidArgument);

    // Contourner par édition purement métadonnées (name / description / version / budget) DOIT aussi échouer !
    let initial_proj = get_draft(&mut client, &seq, pid, target_draft).await;
    let mut meta_only_doc: Value =
        serde_json::from_str(&initial_proj.text).expect("JSON brouillon ambigu");
    let meta_obj = meta_only_doc
        .as_object_mut()
        .expect("objet brouillon ambigu");
    meta_obj.insert("name".to_owned(), json!("Nom cosmétique trompeur"));
    meta_obj.insert(
        "description".to_owned(),
        json!("Description modifiée sans changer le corps"),
    );
    meta_obj
        .get_mut("budget")
        .and_then(Value::as_object_mut)
        .expect("budget objet")
        .insert("max_duration_seconds".to_owned(), json!(600));
    let meta_saved = client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            target_draft.as_uuid(),
            norm.new_revision,
            "SaveWorkflowDraft",
            json!({ "text": serde_json::to_string_pretty(&meta_only_doc).expect("json") }),
        ))
        .await
        .expect("SaveWorkflowDraft métadonnées seulement");
    let meta_norm = client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            target_draft.as_uuid(),
            meta_saved.new_revision,
            "NormalizeWorkflowDraft",
            json!({ "draft_id": target_draft, "draft_revision": meta_saved.new_revision }),
        ))
        .await
        .expect("NormalizeWorkflowDraft après édition métadonnées");
    let meta_report_id = Uuid::from_u128(0xAA03_0911);
    client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            meta_report_id,
            Revision::INITIAL,
            "ValidateWorkflowDraft",
            json!({
                "draft_id": target_draft,
                "draft_revision": meta_norm.new_revision,
                "catalogue_snapshot_ref": null
            }),
        ))
        .await
        .expect("ValidateWorkflowDraft après édition métadonnées");
    let meta_report: WorkflowValidationProjection = decode_query(
        client
            .query(&qry_env(
                &seq,
                Some(pid),
                "GetWorkflowValidation",
                json!({ "validation_report_id": meta_report_id }),
            ))
            .await
            .expect("GetWorkflowValidation métadonnées"),
    );
    let meta_bypass_err = remote_err(
        client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                target_draft.as_uuid(),
                meta_norm.new_revision,
                "PublishWorkflowVersion",
                json!({
                    "draft_id": target_draft,
                    "draft_revision": meta_norm.new_revision,
                    "validation_report_id": meta_report_id,
                    "normalized_digest": meta_report.normalized_digest.expect("digest meta"),
                    "workflow_id": "wf.ambig.donnees",
                    "expected_previous_version": 0
                }),
            ))
            .await,
    );
    assert_eq!(meta_bypass_err.code, ErrorCode::InvalidArgument);

    // Même un SaveWorkflowDraft changeant le body mais conservant `workflow.clarify.specify` reste refusé.
    let mut still_clarify_doc = meta_only_doc.clone();
    let clarify_obj = still_clarify_doc
        .as_object_mut()
        .expect("objet brouillon still_clarify");
    clarify_obj.insert(
        "body".to_owned(),
        json!({
            "id": "custom_clarify_step",
            "kind": "action",
            "operation": { "id": "workflow.clarify.specify", "version": 1 },
            "contract_profile": { "id": "contract.local.clarify", "version": 1 },
            "scope_key": "draft.clarification",
            "inputs": { "note": { "source": "literal", "value": "still pending" } },
            "timeout_seconds": 30,
            "max_attempts": 1,
            "retry_policy": "never"
        }),
    );
    clarify_obj.insert(
        "completion".to_owned(),
        json!({
            "success_when": { "op": "exists", "path": "/results/custom_clarify_step" }
        }),
    );
    let clarify_saved = client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            target_draft.as_uuid(),
            meta_norm.new_revision,
            "SaveWorkflowDraft",
            json!({ "text": serde_json::to_string_pretty(&still_clarify_doc).expect("json") }),
        ))
        .await
        .expect("SaveWorkflowDraft conservant workflow.clarify.specify");
    let clarify_report_id = Uuid::from_u128(0xAA03_0912);
    client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            clarify_report_id,
            Revision::INITIAL,
            "ValidateWorkflowDraft",
            json!({
                "draft_id": target_draft,
                "draft_revision": clarify_saved.new_revision,
                "catalogue_snapshot_ref": null
            }),
        ))
        .await
        .expect("ValidateWorkflowDraft still_clarify");
    let clarify_report: WorkflowValidationProjection = decode_query(
        client
            .query(&qry_env(
                &seq,
                Some(pid),
                "GetWorkflowValidation",
                json!({ "validation_report_id": clarify_report_id }),
            ))
            .await
            .expect("GetWorkflowValidation still_clarify"),
    );
    let clarify_pub_err = remote_err(
        client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                target_draft.as_uuid(),
                clarify_saved.new_revision,
                "PublishWorkflowVersion",
                json!({
                    "draft_id": target_draft,
                    "draft_revision": clarify_saved.new_revision,
                    "validation_report_id": clarify_report_id,
                    "normalized_digest": clarify_report.normalized_digest.expect("digest clarify"),
                    "workflow_id": "wf.ambig.donnees",
                    "expected_previous_version": 0
                }),
            ))
            .await,
    );
    assert_eq!(clarify_pub_err.code, ErrorCode::InvalidArgument);

    // Une clarification explicite remplaçant le corps via SaveWorkflowDraft débloque PublishWorkflowVersion.
    let clarified_doc = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.ambig.donnees",
        "version": 1,
        "name": "Traitement clarifié des données locales",
        "description": "Validation et synthèse locale après clarification utilisateur.",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 120,
            "max_step_activations": 8,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "clarified_sequence",
            "kind": "sequence",
            "steps": [
                {
                    "id": "observe_input",
                    "kind": "action",
                    "operation": { "id": "demo.data.observe", "version": 1 },
                    "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                    "scope_key": "data.clarified",
                    "inputs": {
                        "data_revision": { "source": "path", "path": "/input/data_revision_id" }
                    },
                    "timeout_seconds": 30,
                    "max_attempts": 1,
                    "retry_policy": "read_only"
                },
                {
                    "id": "render_summary",
                    "kind": "action",
                    "operation": { "id": "demo.data.render", "version": 1 },
                    "contract_profile": { "id": "demo.contract.render", "version": 1 },
                    "scope_key": "data.clarified",
                    "inputs": {
                        "observation": { "source": "path", "path": "/results/observe_input/outputs" }
                    },
                    "timeout_seconds": 30,
                    "max_attempts": 1,
                    "retry_policy": "never"
                }
            ]
        },
        "completion": {
            "success_when": {
                "op": "eq",
                "path": "/results/clarified_sequence/outputs/report_complete",
                "value": true
            }
        }
    });
    let saved = client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            target_draft.as_uuid(),
            clarify_saved.new_revision,
            "SaveWorkflowDraft",
            json!({ "text": serde_json::to_string_pretty(&clarified_doc).expect("json") }),
        ))
        .await
        .expect("SaveWorkflowDraft après clarification");
    let clarified_report_id = Uuid::from_u128(0xAA03_0902);
    client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            clarified_report_id,
            Revision::INITIAL,
            "ValidateWorkflowDraft",
            json!({
                "draft_id": target_draft,
                "draft_revision": saved.new_revision,
                "catalogue_snapshot_ref": null
            }),
        ))
        .await
        .expect("ValidateWorkflowDraft clarifié");
    let clarified_report: WorkflowValidationProjection = decode_query(
        client
            .query(&qry_env(
                &seq,
                Some(pid),
                "GetWorkflowValidation",
                json!({ "validation_report_id": clarified_report_id }),
            ))
            .await
            .expect("GetWorkflowValidation clarifié"),
    );
    let pub_ok = client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            target_draft.as_uuid(),
            saved.new_revision,
            "PublishWorkflowVersion",
            json!({
                "draft_id": target_draft,
                "draft_revision": saved.new_revision,
                "validation_report_id": clarified_report_id,
                "normalized_digest": clarified_report
                    .normalized_digest
                    .expect("digest clarifié"),
                "workflow_id": "wf.ambig.donnees",
                "expected_previous_version": 0
            }),
        ))
        .await
        .expect("PublishWorkflowVersion après clarification réussi");
    assert_eq!(pub_ok.state, ReceiptState::Completed);

    drop(client);
    daemon
        .shutdown_graceful("w2a ambig done")
        .await
        .expect("stop");
}

#[tokio::test]
async fn t_audit_w2a_policy_refusal_fail_closed_under_forbidden_and_local_only() {
    let data = local_test_dir("w2a-policy-data").expect("dir data");
    let rdv = local_test_dir("w2a-policy-rdv").expect("dir rdv");
    let (daemon, mut client) = start_daemon(data.path(), rdv.path()).await;
    let auth = client.hello().authority_generation;
    let seq = IdGen::new(1);
    let pid = ProjectId::from_u128(0xAA04_0001);
    create_project(&mut client, auth, &seq, pid, "Audit W2A Policy").await;

    // 1. Configurer un vrai profil distant (`approved_remote`) et un vrai profil local (`local_only`).
    let import_id = Uuid::from_u128(0xAA04_04FF);
    let secret_id = Uuid::from_u128(0xAA04_0500);
    let remote_profile_id = Uuid::from_u128(0xAA04_0501);
    let local_profile_id = Uuid::from_u128(0xAA04_0502);
    let unlisted_local_profile_id = Uuid::from_u128(0xAA04_0503);

    client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            import_id,
            Revision::INITIAL,
            "BeginSecretImport",
            json!({
                "namespace": "provider",
                "purpose": "api_key",
                "secret_kind": "bearer_token",
                "target_kind": "provider_profile",
                "target_id": remote_profile_id.to_string(),
                "scope_kind": "project",
                "scope_id": pid.to_string(),
                "client_kind": "cli"
            }),
        ))
        .await
        .expect("BeginSecretImport réussi");

    client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            secret_id,
            Revision::INITIAL,
            "SetSecretReference",
            json!({
                "opaque_secret_ref": "keychain://ovpt/test/w2a-remote-key",
                "target_kind": "provider_profile",
                "target_id": remote_profile_id.to_string(),
                "scope_kind": "project",
                "scope_id": pid.to_string(),
                "reason": "test politique W2A"
            }),
        ))
        .await
        .expect("SetSecretReference réussi");

    client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            remote_profile_id,
            Revision::INITIAL,
            "SetProviderProfile",
            json!({
                "provider_kind": "openai",
                "dialect": { "kind": "openai_responses", "version": 1 },
                "endpoint": "https://fixture.invalid:443/v1/responses",
                "model": "gpt-6-luna",
                "locality": "approved_remote",
                "server_management": "user_managed",
                "auth": { "kind": "secret_ref", "secret_ref": "keychain://ovpt/test/w2a-remote-key" },
                "limits": {
                    "max_inflight": 1,
                    "connect_timeout_ms": 2000,
                    "queue_timeout_ms": 1000,
                    "load_timeout_ms": 180_000,
                    "first_token_timeout_ms": 60_000,
                    "generation_timeout_ms": 300_000
                },
                "declared_capabilities": ["text"],
                "pricing": {
                    "kind": "user_declared",
                    "entry": {
                        "currency": "USD",
                        "input_micros_per_million": 100,
                        "cached_input_micros_per_million": null,
                        "cache_write_micros_per_million": null,
                        "output_micros_per_million": 400,
                        "observed_at_ms": 1,
                        "valid_until_ms": 9_999_999_999_999_u64,
                        "source_url": null
                    },
                    "stale_policy": "block"
                }
            }),
        ))
        .await
        .expect("SetProviderProfile distant réussi");

    client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            local_profile_id,
            Revision::INITIAL,
            "SetProviderProfile",
            json!({
                "provider_kind": "ollama",
                "dialect": { "kind": "ollama_chat", "version": 1 },
                "endpoint": "http://127.0.0.1:11434/api/chat",
                "model": "local-fixture-model",
                "locality": "local_only",
                "server_management": "user_managed",
                "auth": { "kind": "none" },
                "limits": {
                    "max_inflight": 1,
                    "connect_timeout_ms": 2000,
                    "queue_timeout_ms": 1000,
                    "load_timeout_ms": 180_000,
                    "first_token_timeout_ms": 60_000,
                    "generation_timeout_ms": 300_000
                },
                "declared_capabilities": ["text"],
                "pricing": { "kind": "none_local" }
            }),
        ))
        .await
        .expect("SetProviderProfile local réussi");

    client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            unlisted_local_profile_id,
            Revision::INITIAL,
            "SetProviderProfile",
            json!({
                "provider_kind": "ollama",
                "dialect": { "kind": "ollama_chat", "version": 1 },
                "endpoint": "http://127.0.0.1:11434/api/chat",
                "model": "unlisted-local-model",
                "locality": "local_only",
                "server_management": "user_managed",
                "auth": { "kind": "none" },
                "limits": {
                    "max_inflight": 1,
                    "connect_timeout_ms": 2000,
                    "queue_timeout_ms": 1000,
                    "load_timeout_ms": 180_000,
                    "first_token_timeout_ms": 60_000,
                    "generation_timeout_ms": 300_000
                },
                "declared_capabilities": ["text"],
                "pricing": { "kind": "none_local" }
            }),
        ))
        .await
        .expect("SetProviderProfile second local réussi");

    let list_profiles = client
        .query(&qry_env(
            &seq,
            Some(pid),
            "ListProviderProfiles",
            json!({ "limit": 20 }),
        ))
        .await
        .expect("ListProviderProfiles réussi");
    let remote_ref = list_profiles
        .result
        .get("profiles")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|p| p.get("profile_id") == Some(&json!(remote_profile_id)))
                .and_then(|p| p.get("profile_version_ref"))
                .and_then(Value::as_str)
        })
        .expect("profile_version_ref distant")
        .to_owned();
    let local_ref = list_profiles
        .result
        .get("profiles")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|p| p.get("profile_id") == Some(&json!(local_profile_id)))
                .and_then(|p| p.get("profile_version_ref"))
                .and_then(Value::as_str)
        })
        .expect("profile_version_ref local")
        .to_owned();
    let unlisted_local_ref = list_profiles
        .result
        .get("profiles")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|p| p.get("profile_id") == Some(&json!(unlisted_local_profile_id)))
                .and_then(|p| p.get("profile_version_ref"))
                .and_then(Value::as_str)
        })
        .expect("profile_version_ref unlisted local")
        .to_owned();

    let local_profile_doc = client
        .query(&qry_env(
            &seq,
            Some(pid),
            "GetProviderProfile",
            json!({ "profile_id": local_profile_id, "profile_version": 1 }),
        ))
        .await
        .expect("GetProviderProfile local réussi")
        .result;
    let local_digest = local_profile_doc
        .get("configuration_digest")
        .and_then(Value::as_str)
        .expect("configuration_digest local")
        .to_owned();
    let local_profile_entry = json!({
        "profile_id": local_profile_id,
        "profile_version": 1,
        "digest": local_digest
    });

    // 2. Politique projet `model_policy = forbidden` (`max_llm_calls = 0`) via SetSettings :
    // tout profil distant, alias heuristique (`ollama-local`) ET même profil `local_only` configuré
    // doivent être refusés fail-closed sans brouillon persisté.
    let mut rev = set_project_model_policy(
        &mut client,
        auth,
        &seq,
        pid,
        Revision::INITIAL,
        json!({
            "operation": "publish",
            "policy_id": "policy.w2a.forbidden",
            "allowed_profiles": [local_profile_entry],
            "allowed_capabilities": [],
            "fallback_profiles": [],
            "limits": {
                "max_llm_calls": 0,
                "max_output_tokens": 0,
                "max_cost_microusd": 0,
                "max_duration_seconds": 60
            }
        }),
    )
    .await;
    assert_eq!(rev, Revision::new(1));

    let refused_forbidden_configured = DraftId::from_u128(0xAA04_1001);
    let err_remote_forbidden = remote_err(
        client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                refused_forbidden_configured.as_uuid(),
                Revision::INITIAL,
                "DraftWorkflowFromIntent",
                json!({
                    "intent_text": "Classer des factures par date",
                    "provider_profile_ref": remote_ref,
                    "budget_micros": 5000
                }),
            ))
            .await,
    );
    assert_eq!(err_remote_forbidden.code, ErrorCode::CapabilityDenied);
    assert_eq!(
        err_remote_forbidden.reason_code,
        Some(ReasonCode::ModelCallsForbidden)
    );

    let refused_forbidden_explicit = DraftId::from_u128(0xAA04_1002);
    let err_cloud_forbidden = remote_err(
        client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                refused_forbidden_explicit.as_uuid(),
                Revision::INITIAL,
                "DraftWorkflowFromIntent",
                json!({
                    "intent_text": "Classer des factures par date",
                    "provider_profile_ref": "openai-cloud-gpt",
                    "budget_micros": 5000
                }),
            ))
            .await,
    );
    assert_eq!(err_cloud_forbidden.code, ErrorCode::CapabilityDenied);
    assert_eq!(
        err_cloud_forbidden.reason_code,
        Some(ReasonCode::ModelCallsForbidden)
    );

    let refused_alias_forbidden = DraftId::from_u128(0xAA04_1012);
    let err_alias_forbidden = remote_err(
        client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                refused_alias_forbidden.as_uuid(),
                Revision::INITIAL,
                "DraftWorkflowFromIntent",
                json!({
                    "intent_text": "Classer des factures par date",
                    "provider_profile_ref": "ollama-local",
                    "budget_micros": 5000
                }),
            ))
            .await,
    );
    assert_eq!(err_alias_forbidden.code, ErrorCode::CapabilityDenied);
    assert_eq!(
        err_alias_forbidden.reason_code,
        Some(ReasonCode::ModelCallsForbidden)
    );

    // Un profil LLM `local_only` configuré DOIT lui aussi être refusé sous `Forbidden` (même avec budget > 0).
    let refused_local_llm_forbidden = DraftId::from_u128(0xAA04_1003);
    let err_local_llm_forbidden = remote_err(
        client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                refused_local_llm_forbidden.as_uuid(),
                Revision::INITIAL,
                "DraftWorkflowFromIntent",
                json!({
                    "intent_text": "Classer des factures par date",
                    "provider_profile_ref": local_ref,
                    "budget_micros": 5000
                }),
            ))
            .await,
    );
    assert_eq!(err_local_llm_forbidden.code, ErrorCode::CapabilityDenied);
    assert_eq!(
        err_local_llm_forbidden.reason_code,
        Some(ReasonCode::ModelCallsForbidden)
    );

    // Aucun brouillon factice ne doit avoir été créé sur ces refus.
    for missing in [
        refused_forbidden_configured,
        refused_forbidden_explicit,
        refused_alias_forbidden,
        refused_local_llm_forbidden,
    ] {
        let lookup = remote_err(
            client
                .query(&qry_env(
                    &seq,
                    Some(pid),
                    "GetWorkflowDraft",
                    json!({ "draft_id": missing }),
                ))
                .await,
        );
        assert_eq!(lookup.code, ErrorCode::NotFoundOrHidden);
    }

    // Seule la synthèse sans profil (`None`) ou via preset déterministe exact (`prof-local`) reste autorisée.
    let preset_ok_draft = DraftId::from_u128(0xAA04_1013);
    let preset_ok = client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            preset_ok_draft.as_uuid(),
            Revision::INITIAL,
            "DraftWorkflowFromIntent",
            json!({
                "intent_text": "Classer des factures par date",
                "provider_profile_ref": "  prof-local  ",
                "budget_micros": 0
            }),
        ))
        .await
        .expect("preset déterministe exact accepté sous model_policy=forbidden");
    assert_eq!(preset_ok.state, ReceiptState::Completed);

    let omitted_ok_draft = DraftId::from_u128(0xAA04_1014);
    let omitted_ok = client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            omitted_ok_draft.as_uuid(),
            Revision::INITIAL,
            "DraftWorkflowFromIntent",
            json!({ "intent_text": "Classer des factures par date" }),
        ))
        .await
        .expect("compilation locale déterministe sans profil acceptée sous forbidden");
    assert_eq!(omitted_ok.state, ReceiptState::Completed);

    // 3. Politique projet `local_only` (seul `local_profile_entry` autorisé) :
    // - profil distant ou `ollama-local` -> `DataLocalityViolation`
    // - profil local configuré avec `budget_micros = 0` -> `ModelCallsForbidden`
    // - profil local configuré non listé dans `allowed_profiles` -> `ModelCallsForbidden`
    // - profil local configuré autorisé avec `budget_micros = 5000` -> `Completed`
    rev = set_project_model_policy(
        &mut client,
        auth,
        &seq,
        pid,
        rev,
        json!({
            "operation": "revoke",
            "policy_id": "policy.w2a.forbidden",
            "version": 1
        }),
    )
    .await;
    rev = set_project_model_policy(
        &mut client,
        auth,
        &seq,
        pid,
        rev,
        json!({
            "operation": "publish",
            "policy_id": "policy.w2a.local_only",
            "allowed_profiles": [local_profile_entry],
            "allowed_capabilities": ["text"],
            "fallback_profiles": [],
            "limits": {
                "max_llm_calls": 10,
                "max_output_tokens": 4096,
                "max_cost_microusd": 100_000,
                "max_duration_seconds": 60
            }
        }),
    )
    .await;
    assert_eq!(rev, Revision::new(3));

    let refused_locality = DraftId::from_u128(0xAA04_1004);
    let err_remote_locality = remote_err(
        client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                refused_locality.as_uuid(),
                Revision::INITIAL,
                "DraftWorkflowFromIntent",
                json!({
                    "intent_text": "Compter les lignes de chaque tableau",
                    "provider_profile_ref": remote_ref,
                    "budget_micros": 5000
                }),
            ))
            .await,
    );
    assert_eq!(err_remote_locality.code, ErrorCode::CapabilityDenied);
    assert_eq!(
        err_remote_locality.reason_code,
        Some(ReasonCode::DataLocalityViolation)
    );

    let refused_alias_locality = DraftId::from_u128(0xAA04_1015);
    let err_alias_locality = remote_err(
        client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                refused_alias_locality.as_uuid(),
                Revision::INITIAL,
                "DraftWorkflowFromIntent",
                json!({
                    "intent_text": "Compter les lignes de chaque tableau",
                    "provider_profile_ref": "ollama-local",
                    "budget_micros": 5000
                }),
            ))
            .await,
    );
    assert_eq!(err_alias_locality.code, ErrorCode::CapabilityDenied);
    assert_eq!(
        err_alias_locality.reason_code,
        Some(ReasonCode::DataLocalityViolation)
    );

    let refused_local_zero_budget = DraftId::from_u128(0xAA04_1016);
    let err_local_zero_budget = remote_err(
        client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                refused_local_zero_budget.as_uuid(),
                Revision::INITIAL,
                "DraftWorkflowFromIntent",
                json!({
                    "intent_text": "Compter les lignes de chaque tableau",
                    "provider_profile_ref": local_ref,
                    "budget_micros": 0
                }),
            ))
            .await,
    );
    assert_eq!(err_local_zero_budget.code, ErrorCode::CapabilityDenied);
    assert_eq!(
        err_local_zero_budget.reason_code,
        Some(ReasonCode::ModelCallsForbidden)
    );

    let refused_unlisted_local = DraftId::from_u128(0xAA04_1017);
    let err_unlisted_local = remote_err(
        client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                refused_unlisted_local.as_uuid(),
                Revision::INITIAL,
                "DraftWorkflowFromIntent",
                json!({
                    "intent_text": "Compter les lignes de chaque tableau",
                    "provider_profile_ref": unlisted_local_ref,
                    "budget_micros": 5000
                }),
            ))
            .await,
    );
    assert_eq!(err_unlisted_local.code, ErrorCode::CapabilityDenied);
    assert_eq!(
        err_unlisted_local.reason_code,
        Some(ReasonCode::ModelCallsForbidden)
    );

    let allowed_local_draft = DraftId::from_u128(0xAA04_1018);
    let allowed_local_rcpt = client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            allowed_local_draft.as_uuid(),
            Revision::INITIAL,
            "DraftWorkflowFromIntent",
            json!({
                "intent_text": "Compter les lignes de chaque tableau",
                "provider_profile_ref": local_ref,
                "budget_micros": 5000
            }),
        ))
        .await
        .expect("profil local_only autorisé avec budget > 0 accepté");
    assert_eq!(allowed_local_rcpt.state, ReceiptState::Completed);

    // 4. `allowed_profiles: []` et `max_cost_microusd: 0` valent chacun `Forbidden`.
    rev = set_project_model_policy(
        &mut client,
        auth,
        &seq,
        pid,
        rev,
        json!({
            "operation": "revoke",
            "policy_id": "policy.w2a.local_only",
            "version": 1
        }),
    )
    .await;
    rev = set_project_model_policy(
        &mut client,
        auth,
        &seq,
        pid,
        rev,
        json!({
            "operation": "publish",
            "policy_id": "policy.w2a.empty_allowed",
            "allowed_profiles": [],
            "allowed_capabilities": [],
            "fallback_profiles": [],
            "limits": {
                "max_llm_calls": 10,
                "max_output_tokens": 4096,
                "max_cost_microusd": 100_000,
                "max_duration_seconds": 60
            }
        }),
    )
    .await;
    let err_empty_allowed = remote_err(
        client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                Uuid::from_u128(0xAA04_1019),
                Revision::INITIAL,
                "DraftWorkflowFromIntent",
                json!({
                    "intent_text": "Classer des factures par date",
                    "provider_profile_ref": local_ref,
                    "budget_micros": 5000
                }),
            ))
            .await,
    );
    assert_eq!(err_empty_allowed.code, ErrorCode::CapabilityDenied);
    assert_eq!(
        err_empty_allowed.reason_code,
        Some(ReasonCode::ModelCallsForbidden)
    );

    rev = set_project_model_policy(
        &mut client,
        auth,
        &seq,
        pid,
        rev,
        json!({
            "operation": "revoke",
            "policy_id": "policy.w2a.empty_allowed",
            "version": 1
        }),
    )
    .await;
    rev = set_project_model_policy(
        &mut client,
        auth,
        &seq,
        pid,
        rev,
        json!({
            "operation": "publish",
            "policy_id": "policy.w2a.zero_cost",
            "allowed_profiles": [local_profile_entry],
            "allowed_capabilities": ["text"],
            "fallback_profiles": [],
            "limits": {
                "max_llm_calls": 10,
                "max_output_tokens": 4096,
                "max_cost_microusd": 0,
                "max_duration_seconds": 60
            }
        }),
    )
    .await;
    let err_zero_cost = remote_err(
        client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                Uuid::from_u128(0xAA04_101A),
                Revision::INITIAL,
                "DraftWorkflowFromIntent",
                json!({
                    "intent_text": "Classer des factures par date",
                    "provider_profile_ref": local_ref,
                    "budget_micros": 5000
                }),
            ))
            .await,
    );
    assert_eq!(err_zero_cost.code, ErrorCode::CapabilityDenied);
    assert_eq!(
        err_zero_cost.reason_code,
        Some(ReasonCode::ModelCallsForbidden)
    );

    // 5. Projet sans restriction globale + `budget_micros = 0` ou profil non vérifié : refusé fail-closed.
    rev = set_project_model_policy(
        &mut client,
        auth,
        &seq,
        pid,
        rev,
        json!({
            "operation": "revoke",
            "policy_id": "policy.w2a.zero_cost",
            "version": 1
        }),
    )
    .await;
    assert_eq!(rev, Revision::new(8));
    let refused_zero_budget = DraftId::from_u128(0xAA04_1005);
    let err_remote_zero_budget = remote_err(
        client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                refused_zero_budget.as_uuid(),
                Revision::INITIAL,
                "DraftWorkflowFromIntent",
                json!({
                    "intent_text": "Classer des factures par date",
                    "provider_profile_ref": remote_ref,
                    "budget_micros": 0
                }),
            ))
            .await,
    );
    assert_eq!(err_remote_zero_budget.code, ErrorCode::CapabilityDenied);
    assert_eq!(
        err_remote_zero_budget.reason_code,
        Some(ReasonCode::ModelCallsForbidden)
    );

    let err_alias_unbounded = remote_err(
        client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                Uuid::from_u128(0xAA04_101B),
                Revision::INITIAL,
                "DraftWorkflowFromIntent",
                json!({
                    "intent_text": "Classer des factures par date",
                    "provider_profile_ref": "ollama-local",
                    "budget_micros": 5000
                }),
            ))
            .await,
    );
    assert_eq!(err_alias_unbounded.code, ErrorCode::CapabilityDenied);
    assert_eq!(
        err_alias_unbounded.reason_code,
        Some(ReasonCode::CapabilityUnavailable)
    );

    drop(client);
    daemon
        .shutdown_graceful("w2a policy corrupt test")
        .await
        .expect("stop");
    drop(daemon);

    // 6. Historique `model_policy_history_json` corrompu en base SQLite -> refus fail-closed garanti.
    let db = Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .expect("ouverture SQLite read-write");
    let corrupt_rows = db
        .execute(
            "UPDATE settings
             SET model_policy_history_json = ?1
             WHERE scope_kind = 'project' AND scope_id = ?2",
            rusqlite::params![
                r#"[{"kind":"published","corrupt_unknown":1}]"#,
                pid.to_string()
            ],
        )
        .expect("injection JSON politique corrompu");
    assert_eq!(corrupt_rows, 1);
    drop(db);

    let (restarted, mut client_corrupt) = start_daemon(data.path(), rdv.path()).await;
    let corrupt_auth = client_corrupt.hello().authority_generation;
    let corrupt_draft_id = DraftId::from_u128(0xAA04_101C);
    let corrupt_err = remote_err(
        client_corrupt
            .send_command(&cmd_env(
                corrupt_auth,
                &seq,
                Some(pid),
                corrupt_draft_id.as_uuid(),
                Revision::INITIAL,
                "DraftWorkflowFromIntent",
                json!({ "intent_text": "Classer des factures par date" }),
            ))
            .await,
    );
    assert_ne!(corrupt_err.code, ErrorCode::CapabilityDenied);
    drop(client_corrupt);
    restarted
        .shutdown_graceful("w2a policy done")
        .await
        .expect("stop");
}

#[tokio::test]
async fn t_audit_w2a_no_implicit_execution_idempotency_and_cross_client_readback() {
    let data = local_test_dir("w2a-idem-data").expect("dir data");
    let rdv = local_test_dir("w2a-idem-rdv").expect("dir rdv");
    let (daemon, mut client_a) = start_daemon(data.path(), rdv.path()).await;
    let mut client_b = connect_extra(&daemon).await;
    let auth = client_a.hello().authority_generation;
    let seq = IdGen::new(1);
    let pid = ProjectId::from_u128(0xAA05_0001);
    create_project(&mut client_a, auth, &seq, pid, "Audit W2A Idempotency").await;

    let draft_id = DraftId::from_u128(0xAA05_0101);
    let cmd = cmd_env(
        auth,
        &seq,
        Some(pid),
        draft_id.as_uuid(),
        Revision::INITIAL,
        "DraftWorkflowFromIntent",
        json!({
            "intent_id": "idem-intent-1",
            "intent_text": "Comparer deux fichiers CSV par colonne montant",
            "provider_profile_ref": "prof-local",
            "budget_micros": 0,
            "target_workflow_id": "wf.csv.montant"
        }),
    );
    let first_rcpt = client_a
        .send_command(&cmd)
        .await
        .expect("DraftWorkflowFromIntent initial");
    assert_eq!(first_rcpt.state, ReceiptState::Completed);

    // Lecture immédiate depuis un second client connecté au même daemon.
    let read_a = get_draft(&mut client_a, &seq, pid, draft_id).await;
    let read_b = get_draft(&mut client_b, &seq, pid, draft_id).await;
    assert_eq!(read_a, read_b);
    assert_eq!(read_a.revision, Revision::new(1));
    assert!(!read_a.text.contains("INTENT_DRAFT"));

    // Rejeu idempotent exact -> même receipt_id ; payload divergent -> IdempotencyConflict.
    let mut replay = cmd.clone();
    replay.request_id = RequestId::from_u128(0xAA05_9001);
    let replay_rcpt = client_b
        .send_command(&replay)
        .await
        .expect("rejeu idempotent sur autre client");
    assert_eq!(replay_rcpt.receipt_id, first_rcpt.receipt_id);

    let mut conflict = cmd;
    conflict.request_id = RequestId::from_u128(0xAA05_9002);
    conflict
        .payload
        .insert("budget_micros".to_owned(), json!(42));
    assert_eq!(
        remote_err(client_b.send_command(&conflict).await).code,
        ErrorCode::IdempotencyConflict
    );

    // Zéro publication / exécution implicite après DraftWorkflowFromIntent.
    let published: ListWorkflowsResponse = decode_query(
        client_b
            .query(&qry_env(
                &seq,
                Some(pid),
                "ListWorkflows",
                json!({ "visibility": "published", "page_size": 10 }),
            ))
            .await
            .expect("ListWorkflows"),
    );
    assert!(published.items.is_empty());
    let runs: RunPage = decode_query(
        client_b
            .query(&qry_env(&seq, Some(pid), "ListRuns", json!({})))
            .await
            .expect("ListRuns"),
    );
    assert!(runs.items.is_empty());

    drop(client_a);
    drop(client_b);
    daemon
        .shutdown_graceful("w2a restart check")
        .await
        .expect("stop");
    drop(daemon);

    // Vérification SQLite directe (0 versions publiées, 0 runs) + relecture après redémarrage daemon.
    let db = Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("ouverture SQLite read-only");
    let counts: (i64, i64, i64) = db
        .query_row(
            "SELECT
                (SELECT COUNT(*) FROM workflow_versions),
                (SELECT COUNT(*) FROM workflow_publication_versions),
                (SELECT COUNT(*) FROM workflow_runs)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .expect("comptage SQLite");
    assert_eq!(counts, (0, 0, 0));
    drop(db);

    let (restarted, mut client_after) = start_daemon(data.path(), rdv.path()).await;
    let read_after = get_draft(&mut client_after, &seq, pid, draft_id).await;
    assert_eq!(read_after, read_a);
    drop(client_after);
    restarted
        .shutdown_graceful("w2a idem done")
        .await
        .expect("stop");
}

#[tokio::test]
async fn t_audit_w2a_fail_closed_validation_rejects_unqualified_action_and_cross_branch_read() {
    let data = local_test_dir("w2a-valneg-data").expect("dir data");
    let rdv = local_test_dir("w2a-valneg-rdv").expect("dir rdv");
    let (daemon, mut client) = start_daemon(data.path(), rdv.path()).await;
    let auth = client.hello().authority_generation;
    let seq = IdGen::new(1);
    let pid = ProjectId::from_u128(0xAA06_0001);
    create_project(&mut client, auth, &seq, pid, "Audit W2A Validation Guards").await;

    // 1. Action hors catalogue local fermé sous model_policy=forbidden -> CapabilityUnavailable.
    let bad_op_draft = DraftId::from_u128(0xAA06_0101);
    let bad_op_doc = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.neg.badop",
        "version": 1,
        "name": "Action non qualifiée",
        "description": "Doit être refusé fail-closed",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": 2,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "bad_op",
            "kind": "action",
            "operation": { "id": "untrusted.network.fetch", "version": 1 },
            "contract_profile": { "id": "contract.bad", "version": 1 },
            "scope_key": "workspace.net",
            "inputs": {},
            "timeout_seconds": 10,
            "max_attempts": 1,
            "retry_policy": "never"
        },
        "completion": { "success_when": { "op": "exists", "path": "/results/bad_op" } }
    });
    client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            bad_op_draft.as_uuid(),
            Revision::INITIAL,
            "CreateWorkflowDraft",
            json!({ "source": { "kind": "text", "text": bad_op_doc.to_string() } }),
        ))
        .await
        .expect("CreateWorkflowDraft bad_op");
    let bad_op_err = remote_err(
        client
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(pid),
                Uuid::from_u128(0xAA06_0901),
                Revision::INITIAL,
                "ValidateWorkflowDraft",
                json!({
                    "draft_id": bad_op_draft,
                    "draft_revision": 1,
                    "catalogue_snapshot_ref": null
                }),
            ))
            .await,
    );
    assert_eq!(bad_op_err.code, ErrorCode::CapabilityDenied);
    assert_eq!(
        bad_op_err.reason_code,
        Some(ReasonCode::CapabilityUnavailable)
    );

    // 2. Lecture parallèle inter-branches -> rapport Invalid avec diagnostic CrossBranchRead.
    let cross_draft = DraftId::from_u128(0xAA06_0102);
    let cross_doc = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.neg.cross",
        "version": 1,
        "name": "Lecture croisée parallèle",
        "description": "Doit échouer à la passe visibilité",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": 5,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 2
        },
        "body": {
            "id": "par",
            "kind": "parallel",
            "join": "all",
            "branches": [
                {
                    "id": "b1",
                    "kind": "action",
                    "operation": { "id": "demo.data.observe", "version": 1 },
                    "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                    "scope_key": "workspace.data",
                    "inputs": {},
                    "timeout_seconds": 10,
                    "max_attempts": 1,
                    "retry_policy": "read_only"
                },
                {
                    "id": "b2",
                    "kind": "action",
                    "operation": { "id": "demo.data.render", "version": 1 },
                    "contract_profile": { "id": "demo.contract.render", "version": 1 },
                    "scope_key": "workspace.data",
                    "inputs": {
                        "leak": { "source": "path", "path": "/results/b1/outputs" }
                    },
                    "timeout_seconds": 10,
                    "max_attempts": 1,
                    "retry_policy": "never"
                }
            ]
        },
        "completion": { "success_when": { "op": "exists", "path": "/results/par" } }
    });
    client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            cross_draft.as_uuid(),
            Revision::INITIAL,
            "CreateWorkflowDraft",
            json!({ "source": { "kind": "text", "text": cross_doc.to_string() } }),
        ))
        .await
        .expect("CreateWorkflowDraft cross");
    let cross_report_id = Uuid::from_u128(0xAA06_0902);
    client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            cross_report_id,
            Revision::INITIAL,
            "ValidateWorkflowDraft",
            json!({
                "draft_id": cross_draft,
                "draft_revision": 1,
                "catalogue_snapshot_ref": null
            }),
        ))
        .await
        .expect("ValidateWorkflowDraft produit diagnostic Invalid");
    let cross_report: WorkflowValidationProjection = decode_query(
        client
            .query(&qry_env(
                &seq,
                Some(pid),
                "GetWorkflowValidation",
                json!({ "validation_report_id": cross_report_id }),
            ))
            .await
            .expect("GetWorkflowValidation cross"),
    );
    assert_eq!(cross_report.status, WorkflowValidationStatus::Invalid);
    assert!(cross_report.normalized_digest.is_none());
    assert!(
        cross_report
            .diagnostics
            .iter()
            .any(|d| d.code == "CrossBranchRead"),
        "diagnostic CrossBranchRead attendu : {:?}",
        cross_report.diagnostics
    );

    drop(client);
    daemon
        .shutdown_graceful("w2a valneg done")
        .await
        .expect("stop");
}

#[tokio::test]
async fn t_audit_w2a_project_sources_context_provenance_redaction_and_restart() {
    let data = local_test_dir("w2a-src-data").expect("dir data");
    let rdv = local_test_dir("w2a-src-rdv").expect("dir rdv");
    let root_dir = local_test_dir("w2a-src-root").expect("dir root");
    let invoices_dir = local_test_dir("w2a-src-invoices").expect("dir invoices");
    let (daemon, mut client_a) = start_daemon(data.path(), rdv.path()).await;
    let mut client_b = connect_extra(&daemon).await;
    let auth = client_a.hello().authority_generation;
    let seq = IdGen::new(1);

    // 1. Projet réel enrichi par ReviseProject (`primary_root_path` + `sources[].path_or_uri`).
    let pid_ipc = ProjectId::from_u128(0xAA07_0001);
    create_project(&mut client_a, auth, &seq, pid_ipc, "Audit W2A Sources IPC").await;
    let revise_rcpt = client_a
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid_ipc),
            pid_ipc.as_uuid(),
            Revision::new(1),
            "ReviseProject",
            json!({
                "name": "Audit W2A Sources IPC",
                "description": "Projet avec sources locales tracées",
                "weight": 2,
                "primary_root_path": root_dir.path().display().to_string(),
                "sources": [{
                    "kind": "directory",
                    "path_or_uri": invoices_dir.path().display().to_string(),
                    "label": "factures-locales",
                    "read_only": true
                }],
                "repositories": [],
                "settings_json": {}
            }),
        ))
        .await
        .expect("ReviseProject avec sources réussi");
    assert_eq!(revise_rcpt.state, ReceiptState::Accepted);

    let draft_ipc = DraftId::from_u128(0xAA07_0101);
    let rcpt_ipc = client_a
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid_ipc),
            draft_ipc.as_uuid(),
            Revision::INITIAL,
            "DraftWorkflowFromIntent",
            json!({
                "intent_text": "Classer des factures par date",
                "target_workflow_id": "wf.factures.provenance"
            }),
        ))
        .await
        .expect("DraftWorkflowFromIntent avec provenance projet réussi");
    assert_eq!(rcpt_ipc.state, ReceiptState::Completed);

    let root_expected = format!("context_ref:project_root={}", root_dir.path().display());
    let source_expected = format!(
        "context_ref:project_source_0=directory:factures-locales:{}",
        invoices_dir.path().display()
    );
    let ev_b = find_intent_creation_event(&mut client_b, &seq, pid_ipc, draft_ipc).await;
    let assumptions_b = string_array_field(&ev_b.payload, "assumptions");
    assert!(
        assumptions_b.contains(&root_expected),
        "project_root manquant sur client_b : {assumptions_b:?}"
    );
    assert!(
        assumptions_b.contains(&source_expected),
        "project_source_0 manquant sur client_b : {assumptions_b:?}"
    );

    // 2. Source URL avec identifiants intégrés (`user:pass@host?token=...`) : rédaction stricte.
    let pid_url = ProjectId::from_u128(0xAA07_0002);
    create_project(&mut client_a, auth, &seq, pid_url, "Audit W2A Sources URL").await;

    drop(client_a);
    drop(client_b);
    daemon
        .shutdown_graceful("w2a inject url source")
        .await
        .expect("stop");
    drop(daemon);

    let db = Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .expect("ouverture SQLite read-write");
    let url_sources_json = json!([{
        "kind": "remote_archive",
        "path_or_uri": "https://alice:hunter2-secret-pass@git.example.com/team/factures.git?token=topsecret123",
        "label": "archive-factures",
        "read_only": true
    }])
    .to_string();
    let updated = db
        .execute(
            "UPDATE projects SET sources_json = ?1 WHERE project_id = ?2",
            rusqlite::params![url_sources_json, pid_url.to_string()],
        )
        .expect("mise à jour sources_json URL");
    assert_eq!(updated, 1);
    drop(db);

    let (restarted_1, mut client_after_1) = start_daemon(data.path(), rdv.path()).await;
    let restart_auth = client_after_1.hello().authority_generation;
    let mut observer = connect_extra(&restarted_1).await;

    // Vérifier aussi la persistance après redémarrage sur pid_ipc.
    let ev_restart = find_intent_creation_event(&mut observer, &seq, pid_ipc, draft_ipc).await;
    let assumptions_restart = string_array_field(&ev_restart.payload, "assumptions");
    assert!(assumptions_restart.contains(&root_expected));
    assert!(assumptions_restart.contains(&source_expected));

    let draft_url = DraftId::from_u128(0xAA07_0102);
    let rcpt_url = client_after_1
        .send_command(&cmd_env(
            restart_auth,
            &seq,
            Some(pid_url),
            draft_url.as_uuid(),
            Revision::INITIAL,
            "DraftWorkflowFromIntent",
            json!({
                "intent_text": "Compter les lignes de chaque tableau",
                "target_workflow_id": "wf.tableaux.url"
            }),
        ))
        .await
        .expect("DraftWorkflowFromIntent avec source URL rédigée réussi");
    assert_eq!(rcpt_url.state, ReceiptState::Completed);

    let ev_url_observer = find_intent_creation_event(&mut observer, &seq, pid_url, draft_url).await;
    let assumptions_url = string_array_field(&ev_url_observer.payload, "assumptions");
    let joined_url = assumptions_url.join("\n");
    assert!(
        assumptions_url.iter().any(|a| {
            a == "context_ref:project_source_0=remote_archive:archive-factures:https://[REDACTED]@git.example.com/team/factures.git"
        }),
        "URL rédigée attendue dans {assumptions_url:?}"
    );
    for secret in ["alice", "hunter2-secret-pass", "topsecret123"] {
        assert!(!joined_url.contains(secret), "fuite de secret `{secret}`");
    }

    drop(client_after_1);
    drop(observer);
    restarted_1
        .shutdown_graceful("w2a second restart")
        .await
        .expect("stop");
    drop(restarted_1);

    let (restarted_2, mut client_after_2) = start_daemon(data.path(), rdv.path()).await;
    let ev_url_persisted =
        find_intent_creation_event(&mut client_after_2, &seq, pid_url, draft_url).await;
    let assumptions_persisted = string_array_field(&ev_url_persisted.payload, "assumptions");
    assert_eq!(assumptions_persisted, assumptions_url);

    drop(client_after_2);
    restarted_2
        .shutdown_graceful("w2a sources done")
        .await
        .expect("stop");
}

// CONT-012 / REQ-PERSIST-004 / REQ-COMP-010 : propagation exacte du reçu de création (rev 1)
// face à la lecture courante (rev 3) sur vrai daemon IPC, après redémarrage à froid, conflit
// d'idempotence et purge/tombstone du reçu expiré.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_cont_012_daemon_ipc_creation_replay_vs_current_draft_after_restart() {
    let data = local_test_dir("cont-012-daemon-data").expect("data");
    let rdv = local_test_dir("cont-012-daemon-rdv").expect("rdv");
    let seq = IdGen::new(0x0C12_0000);
    let pid = ProjectId::from_u128(0xAA0C_0001);
    let draft_id = DraftId::from_u128(0xAA0C_0101);

    let (daemon, mut client) = start_daemon(data.path(), rdv.path()).await;
    let auth = client.hello().authority_generation;
    create_project(&mut client, auth, &seq, pid, "CONT-012 IPC").await;

    let create_cmd = cmd_env(
        auth,
        &seq,
        Some(pid),
        draft_id.as_uuid(),
        Revision::INITIAL,
        "DraftWorkflowFromIntent",
        json!({
            "intent_text": "Classer les factures fournisseurs par date",
            "target_workflow_id": "wf.cont012.factures"
        }),
    );
    let rcpt_v1 = client
        .send_command(&create_cmd)
        .await
        .expect("DraftWorkflowFromIntent initial");
    assert_eq!(rcpt_v1.state, ReceiptState::Completed);
    assert_eq!(rcpt_v1.new_revision, Revision::new(1));
    let draft_v1 = get_draft(&mut client, &seq, pid, draft_id).await;
    assert_eq!(draft_v1.revision, Revision::new(1));

    let norm_rcpt = client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            draft_id.as_uuid(),
            Revision::new(1),
            "NormalizeWorkflowDraft",
            json!({ "draft_id": draft_id, "draft_revision": 1 }),
        ))
        .await
        .expect("NormalizeWorkflowDraft rev 2");
    assert_eq!(norm_rcpt.new_revision, Revision::new(2));

    let mut doc_v3: Value = serde_json::from_str(&draft_v1.text).expect("json v1");
    doc_v3
        .as_object_mut()
        .expect("objet v1")
        .insert("name".to_owned(), json!("Factures révision trois"));
    let text_v3 = serde_json::to_string_pretty(&doc_v3).expect("serialize v3");
    assert_ne!(text_v3, draft_v1.text);
    let save_rcpt = client
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(pid),
            draft_id.as_uuid(),
            Revision::new(2),
            "SaveWorkflowDraft",
            json!({ "text": text_v3 }),
        ))
        .await
        .expect("SaveWorkflowDraft rev 3");
    assert_eq!(save_rcpt.new_revision, Revision::new(3));

    drop(client);
    daemon
        .shutdown_graceful("cont-012 restart 1")
        .await
        .expect("stop 1");
    drop(daemon);

    let (daemon_2, mut client_2) = start_daemon(data.path(), rdv.path()).await;
    let mut replay_cmd = create_cmd.clone();
    replay_cmd.request_id = RequestId::from_u128(0xAA0C_9001);
    let replay_rcpt = client_2
        .send_command(&replay_cmd)
        .await
        .expect("rejeu DraftWorkflowFromIntent");
    assert_eq!(replay_rcpt, rcpt_v1);
    assert_eq!(replay_rcpt.new_revision, Revision::new(1));

    let current = get_draft(&mut client_2, &seq, pid, draft_id).await;
    assert_eq!(current.revision, Revision::new(3));
    assert_eq!(current.text, text_v3);

    let mut conflict_cmd = create_cmd.clone();
    conflict_cmd.request_id = RequestId::from_u128(0xAA0C_9002);
    conflict_cmd.payload.insert(
        "intent_text".to_owned(),
        json!("Intention différente sur même command_id"),
    );
    let conflict_err = remote_err(client_2.send_command(&conflict_cmd).await);
    assert_eq!(conflict_err.code, ErrorCode::IdempotencyConflict);

    drop(client_2);
    daemon_2
        .shutdown_graceful("cont-012 restart 2")
        .await
        .expect("stop 2");
    drop(daemon_2);

    // Simuler l'expiration/tombstone du reçu après purge Q-12 (transition full -> tombstone).
    let db = Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .expect("ouverture SQLite read-write");
    let tombstoned = db
        .execute(
            "UPDATE command_receipts
             SET response_state = 'tombstone', response_json = NULL
             WHERE command_id = ?1 AND response_state = 'full'",
            rusqlite::params![create_cmd.command_id.to_string()],
        )
        .expect("tombstone reçu");
    assert_eq!(tombstoned, 1);
    drop(db);

    let (daemon_3, mut client_3) = start_daemon(data.path(), rdv.path()).await;
    let mut expired_cmd = create_cmd;
    expired_cmd.request_id = RequestId::from_u128(0xAA0C_9003);
    let expired_err = remote_err(client_3.send_command(&expired_cmd).await);
    assert_eq!(expired_err.code, ErrorCode::ContractViolation);
    assert_eq!(
        expired_err.reason_code,
        Some(ReasonCode::IdempotencyWindowExpired)
    );
    let current_after_purge = get_draft(&mut client_3, &seq, pid, draft_id).await;
    assert_eq!(current_after_purge.revision, Revision::new(3));
    assert_eq!(current_after_purge.text, text_v3);

    drop(client_3);
    daemon_3
        .shutdown_graceful("cont-012 done")
        .await
        .expect("stop 3");
}
