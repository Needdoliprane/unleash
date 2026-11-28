// SPDX-License-Identifier: Apache-2.0
//! T-F006-009 / AC-F006-009 / REQ-COMP-009 — première publication révisionnée.

#![expect(
    clippy::expect_used,
    reason = "Le témoin exige que les préconditions et les opérations de fixture réussissent"
)]

use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use serde_json::{Map, Value, json};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{
    ActorId, CommandId, DraftId, ProjectId, RequestId, Revision, Sequence, Sha256Digest,
};
use unleash_platform::{current_boot_identity, effective_uid};
use unleash_protocol::workflow_validation::{
    WorkflowCatalogueSnapshotRef, WorkflowValidationBounds, WorkflowValidationProfile,
    WorkflowValidationStatus,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, CreateRunSource, ErrorCode, EventCausation,
    ProtocolVersion, ReasonCode, ReceiptState, WorkflowValidationProjection, canonicalize_to_vec,
};
use unleash_store::{
    AggregateKind, CommandMutation, CommitCommandRequest, PrepareObjectRequest, ReadEventsOutcome,
    StoreConfig, UnleashStore,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

const PROJECT: ProjectId = ProjectId::from_u128(0x6901);
const DRAFT: DraftId = DraftId::from_u128(0x6902);
const DERIVED_DRAFT: DraftId = DraftId::from_u128(0x6903);
const REPORT: Uuid = Uuid::from_u128(0x6904);
const WORKFLOW_ID: &str = "workflow.publication-fixture";
const VERSION: u32 = 1;

fn definition_fixture() -> Value {
    // Le profil v1.1 autorise un workflow sans liaison de rôle ni opération.
    json!({
        "schema_version": WorkflowValidationProfile::V1_1,
        "workflow_id": WORKFLOW_ID,
        "version": VERSION,
        "name": "Publication de fixture",
        "description": "Définition locale sans lancement",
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
    })
}

fn fixture_store_config(root: &Path) -> StoreConfig {
    let mut config = StoreConfig::new(root);
    config.owner_uid = effective_uid();
    current_boot_identity()
        .expect("identité de boot de la fixture")
        .as_str()
        .clone_into(&mut config.boot_identity);
    config
}

fn fixture_payload(value: Value) -> Map<String, Value> {
    serde_json::from_value(value).expect("payload objet de fixture")
}

fn seed_command(
    store: &UnleashStore,
    command: u128,
    verb: &str,
    aggregate_id: Uuid,
    payload: Value,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(command),
        command_id: CommandId::from_u128(command),
        authority_generation: store.active_authority_generation().expect("lignée du Store"),
        actor_ref: None,
        project_id: Some(PROJECT),
        aggregate_id,
        expected_revision: Revision::INITIAL,
        command_type: verb.to_owned(),
        payload: fixture_payload(payload),
    }
}

fn seed_request(
    actor: &ActorId,
    envelope: CommandEnvelope,
    target_aggregate: AggregateKind,
    mutation: CommandMutation,
) -> CommitCommandRequest {
    CommitCommandRequest {
        actor_id: actor.clone(),
        envelope,
        target_aggregate,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation,
        events: Vec::new(),
        capacity_reservations: Vec::new(),
        budget_reservations: Vec::new(),
    }
}

fn seed_project_and_draft(store: &UnleashStore, actor: &ActorId, text: &str) {
    let name = "F006 publication";
    let create_project = seed_command(
        store,
        0x6910,
        "CreateProject",
        PROJECT.as_uuid(),
        json!({"name": name, "weight": 1}),
    );
    store
        .commit_command(seed_request(
            actor,
            create_project,
            AggregateKind::Project,
            CommandMutation::CreateProject {
                project_id: PROJECT,
                name: name.to_owned(),
                weight: 1,
            },
        ))
        .expect("projet de fixture engagé");

    let create_draft = seed_command(
        store,
        0x6911,
        "CreateWorkflowDraft",
        DRAFT.as_uuid(),
        json!({"source": {"kind": "text", "text": text}}),
    );
    let outcome = store
        .commit_command(seed_request(
            actor,
            create_draft,
            AggregateKind::WorkflowDraft,
            CommandMutation::CreateWorkflowDraft {
                draft_id: DRAFT,
                project_id: PROJECT,
                text_utf8: text.as_bytes().to_vec(),
            },
        ))
        .expect("brouillon de fixture engagé");
    assert_eq!(outcome.receipt().new_revision, Revision::new(1));
}

fn seed_validated_draft(root: &Path, catalogue: &Value) -> (WorkflowValidationProjection, Vec<u8>) {
    let store = UnleashStore::open(fixture_store_config(root)).expect("Store de fixture");
    let actor = ActorId::new(format!("uid:{}", effective_uid())).expect("acteur local de fixture");
    store
        .register_principal(actor.as_str(), "user", actor.as_str())
        .expect("principal local de fixture");
    let definition = definition_fixture();
    let text = serde_json::to_string_pretty(&definition).expect("texte du brouillon");
    let normalized = canonicalize_to_vec(&definition).expect("définition normalisée JCS");
    let decoded = unleash_harness::ast::decode(&normalized).expect("définition v1.1 décodable");
    assert_eq!(decoded.workflow_id().as_str(), WORKFLOW_ID);
    seed_project_and_draft(&store, &actor, &text);

    // Le rapport valide est un résultat de fixture. Ce workflow n’épingle aucune dépendance.
    let manifest = canonicalize_to_vec(catalogue).expect("manifeste JCS de fixture");
    let digest = Sha256Digest::from_bytes(&normalized);
    let report = WorkflowValidationProjection {
        schema_version: 1,
        project_id: PROJECT,
        validation_report_id: REPORT,
        draft_id: DRAFT,
        draft_revision: Revision::new(1),
        draft_digest: Sha256Digest::from_bytes(text.as_bytes()),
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
        normalized_digest: Some(digest),
    };
    assert_ne!(report.draft_digest, digest);

    let aggregate = AggregateKind::WorkflowValidationReport;
    let prepared = store
        .prepare_object(PrepareObjectRequest {
            object_hash: digest,
            byte_length: u64::try_from(normalized.len()).expect("longueur de fixture"),
            media_type: "application/json".to_owned(),
            owner_kind: aggregate.as_str().to_owned(),
            owner_id: REPORT.to_string(),
        })
        .expect("préparer les octets à retenir");
    store
        .write_prepared_object_bytes(&prepared, &normalized)
        .expect("écrire les octets normalisés");
    let validate = seed_command(
        &store,
        0x6912,
        "ValidateWorkflowDraft",
        REPORT,
        json!({
            "draft_id": DRAFT,
            "draft_revision": report.draft_revision,
            "catalogue_snapshot_ref": null
        }),
    );
    let result_ref = format!("workflow-validation:{REPORT}");
    let mut request = seed_request(
        &actor,
        validate,
        aggregate,
        CommandMutation::RecordWorkflowValidation {
            report: Box::new(report.clone()),
            catalogue_manifest_jcs: manifest,
        },
    );
    request.result_ref = Some(result_ref);
    store
        .record_workflow_validation_with_normalized_object(request, prepared)
        .expect("engager le rapport et la référence CAS par le Store");
    store.shutdown().expect("fermer le Store de préparation");
    (report, normalized)
}

fn version_source(digest: Sha256Digest) -> CreateRunSource {
    CreateRunSource::WorkflowVersion {
        id: WORKFLOW_ID.to_owned(),
        version: VERSION,
        digest,
    }
}

async fn publish_and_derive(
    client: &mut UnleashClient,
    report: &WorkflowValidationProjection,
    digest: Sha256Digest,
) -> Result<CommandReceipt, ClientError> {
    let mut publish: CommandEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-publish-workflow-version.json"
    ))
    .expect("exemple wire de publication");
    publish.authority_generation = client.hello().authority_generation;
    publish.project_id = Some(report.project_id);
    publish.aggregate_id = report.draft_id.as_uuid();
    publish.expected_revision = report.draft_revision;
    publish.payload = fixture_payload(json!({
        "draft_id": report.draft_id,
        "draft_revision": report.draft_revision,
        "validation_report_id": report.validation_report_id,
        "normalized_digest": digest,
        "workflow_id": WORKFLOW_ID,
        "expected_previous_version": 0
    }));

    let published = client.send_command(&publish).await?;
    assert_eq!(published.state, ReceiptState::Completed);
    assert_eq!(published.command_id, publish.command_id);
    assert_eq!(published.aggregate_id, publish.aggregate_id);
    let publication_ref = published.result_ref.as_deref().expect("référence de version");
    assert!(!publication_ref.is_empty());

    let read = client
        .get_command_receipt(RequestId::from_u128(0x6913), publish.command_id)
        .await?;
    assert_eq!(read.receipt, published);
    assert_eq!(read.authority_generation, publish.authority_generation);

    publish.request_id = RequestId::from_u128(0x6914);
    assert_eq!(client.send_command(&publish).await?, published);

    let mut stale = publish.clone();
    stale.request_id = RequestId::from_u128(0x6915);
    stale.command_id = CommandId::from_u128(0x6915);
    let refused = client.send_command(&stale).await;
    assert!(
        matches!(&refused, Err(ClientError::Remote(error))
            if error.code == ErrorCode::RevisionConflict
                && error.reason_code == Some(ReasonCode::PublicationConflict)),
        "une nouvelle commande avec l'ancien numéro doit être refusée : {refused:?}"
    );

    let mut changed = publish.clone();
    changed.request_id = RequestId::from_u128(0x6916);
    let _ = changed
        .payload
        .insert("expected_previous_version".to_owned(), 1.into());
    let refused = client.send_command(&changed).await;
    assert!(
        matches!(&refused, Err(ClientError::Remote(error))
            if error.code == ErrorCode::IdempotencyConflict),
        "le reçu historique ne couvre pas une autre intention : {refused:?}"
    );

    let mut derive: CommandEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-create-workflow-version-draft.json"
    ))
    .expect("exemple wire de dérivation");
    derive.authority_generation = publish.authority_generation;
    derive.project_id = publish.project_id;
    derive.aggregate_id = DERIVED_DRAFT.as_uuid();
    derive.payload = fixture_payload(json!({"source": version_source(digest)}));
    let derived = client.send_command(&derive).await?;
    assert_eq!(derived.state, ReceiptState::Completed);
    assert_eq!(derived.aggregate_id, DERIVED_DRAFT.as_uuid());
    assert_eq!(derived.new_revision, Revision::new(1));
    Ok(published)
}

fn assert_published_bytes(
    root: &Path,
    digest: Sha256Digest,
    normalized: &[u8],
    published: &CommandReceipt,
) {
    let store = UnleashStore::open(fixture_store_config(root)).expect("rouvrir le Store");
    let projects = HashSet::from([PROJECT]);
    let snapshot = store
        .get_derived_workflow_draft_snapshot(DERIVED_DRAFT, PROJECT, Some(&projects))
        .expect("relire la version exacte depuis le brouillon dérivé");
    assert_eq!(snapshot.value.source, version_source(digest));
    assert_eq!(snapshot.value.draft.project_id, PROJECT);
    assert_eq!(snapshot.value.draft.draft_id, DERIVED_DRAFT);
    assert_eq!(snapshot.value.draft.revision, Revision::new(1));
    assert_eq!(snapshot.value.draft.text_hash, digest);
    assert_eq!(snapshot.value.draft.text.as_bytes(), normalized);
    assert_eq!(snapshot.cursor.stream_id, published.event_cursor.stream_id);
    assert!(snapshot.cursor.sequence >= published.event_cursor.sequence);
    assert_publication_event(&store, published, digest);
    store.shutdown().expect("fermer le Store de relecture");
}

#[expect(clippy::panic, reason = "Le témoin exige un seul événement engagé")]
fn assert_publication_event(store: &UnleashStore, receipt: &CommandReceipt, digest: Sha256Digest) {
    let events = store
        .read_events(receipt.event_cursor.stream_id, Sequence::new(0), 32, None)
        .expect("lecture du flux isolé de fixture");
    let ReadEventsOutcome::Events { events, .. } = events else {
        panic!("la fixture doit conserver son flux de publication");
    };
    let publications = events
        .iter()
        .filter(|event| event.event_type == "WorkflowVersionPublished")
        .collect::<Vec<_>>();
    let [event] = publications.as_slice() else {
        panic!("une seule version publiée est attendue : {publications:?}");
    };
    assert_eq!(event.project_id, Some(PROJECT));
    assert_eq!(event.command_id, Some(receipt.command_id));
    assert_eq!(event.causation, EventCausation::from_command_receipt(receipt.receipt_id));
    assert_eq!(event.sequence, receipt.event_cursor.sequence);
    assert_eq!(event.payload.get("workflow_id"), Some(&json!(WORKFLOW_ID)));
    assert_eq!(event.payload.get("version"), Some(&json!(VERSION)));
    assert_eq!(event.payload.get("normalized_digest"), Some(&json!(digest)));
    assert_eq!(
        receipt.result_ref,
        Some(format!("workflow-version:{}", event.aggregate_id))
    );
}

#[expect(clippy::panic, reason = "Le témoin exige un daemon prêt sur son socket privé")]
async fn assert_publication(catalogue: Value) {
    let rendezvous = local_test_dir("f006-publish-rdv").expect("répertoire de socket de fixture");
    tokio::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))
        .await
        .expect("protéger le répertoire de rendez-vous");
    let data = local_test_dir("f006-publish-data").expect("données isolées de fixture");
    let data_root = data.path().to_path_buf();
    let seed_root = data_root.clone();
    let (report, normalized) =
        tokio::task::spawn_blocking(move || seed_validated_draft(&seed_root, &catalogue))
            .await
            .expect("préparation durable du brouillon et de son rapport");
    let digest = Sha256Digest::from_bytes(&normalized);

    let config = DaemonConfig {
        data_root: Some(data_root.clone()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(daemon) = UnleashDaemon::start(config)
        .await
        .expect("démarrer le daemon de fixture")
    else {
        panic!("une instance de fixture prête est attendue");
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        daemon.socket_path().to_owned(),
        ClientKind::Cli,
        "0.1.0",
    ))
    .await
    .expect("ouvrir le socket de fixture");

    let published = publish_and_derive(&mut client, &report, digest).await;
    drop(client);
    daemon
        .shutdown_graceful("F006 publication")
        .await
        .expect("arrêter le daemon de fixture");
    let published = published.expect("PublishWorkflowVersion engage la première version valide");

    tokio::task::spawn_blocking(move || {
        assert_published_bytes(&data_root, digest, &normalized, &published);
    })
    .await
    .expect("vérification des octets publiés après réouverture");
}

#[tokio::test]
async fn t_f006_009_publishes_the_exact_validated_version_and_reuses_its_receipt() {
    assert_publication(json!({
        "schema_version": 1,
        "profiles": [WorkflowValidationProfile::V1_1],
    }))
    .await;
}

#[tokio::test]
async fn t_f006_009_accepts_an_explicitly_empty_dependency_manifest() {
    assert_publication(json!({
        "schema_version": 1,
        "profiles": [WorkflowValidationProfile::V1_1],
        "versions": [],
    }))
    .await;
}
