// SPDX-License-Identifier: Apache-2.0
//! T-F006-009 / AC-F006-009 / REQ-COMP-009 — première publication révisionnée.
//! T-F006-007 / REQ-COMP-007 — compilation sur un catalogue figé.
//! T-F005-001 / REQ-WF-001 — démarrage d'un run publié avec son skill natif épinglé.

#![expect(
    clippy::expect_used,
    reason = "Le témoin exige que les préconditions et les opérations de fixture réussissent"
)]

#[expect(
    clippy::unwrap_used,
    reason = "Les fixtures Store partagées exigent leurs données de préparation"
)]
#[path = "../../unleash-store/tests/support/workflow_run.rs"]
mod workflow_run;
#[path = "support/workflow_sequence.rs"]
mod workflow_sequence;

use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Map, Value, json};
use unleash_client::{ClientConfig, ClientError, RunDetail, UnleashClient};
use unleash_daemon::execution_scheduler::ExecutionSchedulingInputs;
use unleash_daemon::worker_launch::{InvocationWorkerStep, WorkerLaunchError};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{
    ActorId, AgentId, AgentLevel, AttemptId, CommandId, DaemonInstanceId, DraftId, InvocationId,
    MissionId, PoolId, ProjectId, RequestId, Revision, RunId, Sequence, Sha256Digest, TimestampMs,
};
use unleash_platform::{current_boot_identity, effective_uid};
use unleash_protocol::workflow_validation::{
    WorkflowCatalogueSnapshotRef, WorkflowValidationBounds, WorkflowValidationProfile,
    WorkflowValidationStatus,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, CreateRunSource, ErrorCode, EventCausation,
    EventCausationKind, EventCursor, EventEnvelope, ProtocolVersion, QueryEnvelope, ReasonCode,
    ReceiptState, SubscribeEventsFrame, SubscribeEventsRequest, WorkflowValidationProjection,
    canonical_sha256, canonicalize_to_vec,
};
use unleash_store::admission::INVOCATION_ELIGIBILITY_OBSERVER_PRINCIPAL;
use unleash_store::{
    AdmissionSnapshotToken, AdmissionUnit, AggregateKind, CallerAuthority, CommandMutation,
    CommitCommandRequest, PrepareObjectRequest, ReadEventsOutcome, StoreConfig, StoreError,
    UnleashStore, WriteCriticality,
};
use unleash_testkit::{ManualClock, local_test_dir};
use uuid::Uuid;

const PROJECT: ProjectId = ProjectId::from_u128(0x6901);
const DRAFT: DraftId = DraftId::from_u128(0x6902);
const DERIVED_DRAFT: DraftId = DraftId::from_u128(0x6903);
const REPORT: Uuid = Uuid::from_u128(0x6904);
const WORKFLOW_ID: &str = "workflow.publication-fixture";
const VERSION: u32 = 1;
const NATIVE_MODEL_POLICY_ID: &str = "policy.native-json";
const ROLE_DISCOVERY: Uuid = Uuid::from_u128(0x6991);
const ROLE_EVALUATION: Uuid = Uuid::from_u128(0x6992);
const SKILL_DISCOVERY: Uuid = Uuid::from_u128(0x6993);
const SKILL_EVALUATION: Uuid = Uuid::from_u128(0x6994);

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
        authority_generation: store
            .active_authority_generation()
            .expect("lignée du Store"),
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

fn seed_project(store: &UnleashStore, actor: &ActorId) {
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
}

fn seed_project_and_draft(store: &UnleashStore, actor: &ActorId, text: &str) {
    seed_project(store, actor);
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
    record_report_fixture(&store, &actor, 0x6912, &report, manifest, &normalized);
    store.shutdown().expect("fermer le Store de préparation");
    (report, normalized)
}

fn record_report_fixture(
    store: &UnleashStore,
    actor: &ActorId,
    command_id: u128,
    report: &WorkflowValidationProjection,
    manifest: Vec<u8>,
    normalized: &[u8],
) {
    let digest = report
        .normalized_digest
        .expect("digest normalisé de la fixture");
    let report_id = report.validation_report_id;
    let aggregate = AggregateKind::WorkflowValidationReport;
    let prepared = store
        .prepare_object(PrepareObjectRequest {
            object_hash: digest,
            byte_length: u64::try_from(normalized.len()).expect("longueur de fixture"),
            media_type: "application/json".to_owned(),
            owner_kind: aggregate.as_str().to_owned(),
            owner_id: report_id.to_string(),
        })
        .expect("préparer les octets à retenir");
    store
        .write_prepared_object_bytes(&prepared, normalized)
        .expect("écrire les octets normalisés");
    let validate = seed_command(
        store,
        command_id,
        "ValidateWorkflowDraft",
        report_id,
        json!({
            "draft_id": report.draft_id,
            "draft_revision": report.draft_revision,
            "catalogue_snapshot_ref": null
        }),
    );
    let result_ref = format!("workflow-validation:{report_id}");
    let mut request = seed_request(
        actor,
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
    let publication_ref = published
        .result_ref
        .as_deref()
        .expect("référence de version");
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
    assert_eq!(
        event.causation,
        EventCausation::from_command_receipt(receipt.receipt_id)
    );
    assert_eq!(event.sequence, receipt.event_cursor.sequence);
    assert_eq!(event.payload.get("workflow_id"), Some(&json!(WORKFLOW_ID)));
    assert_eq!(event.payload.get("version"), Some(&json!(VERSION)));
    assert_eq!(event.payload.get("normalized_digest"), Some(&json!(digest)));
    assert_eq!(
        receipt.result_ref,
        Some(format!("workflow-version:{}", event.aggregate_id))
    );
}

#[expect(
    clippy::panic,
    reason = "Le témoin exige un daemon prêt sur son socket privé"
)]
async fn start_fixture_daemon(config: DaemonConfig) -> (DaemonHandle, UnleashClient) {
    let DaemonStartOutcome::Started(daemon) = UnleashDaemon::start(config)
        .await
        .expect("démarrer le daemon de fixture")
    else {
        panic!("une instance de fixture prête est attendue");
    };
    let client = UnleashClient::connect(ClientConfig::new(
        daemon.socket_path().to_owned(),
        ClientKind::Cli,
        "0.1.0",
    ))
    .await
    .expect("ouvrir le socket de fixture");
    (daemon, client)
}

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

    let (daemon, mut client) = start_fixture_daemon(DaemonConfig {
        data_root: Some(data_root.clone()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    })
    .await;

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

#[tokio::test]
async fn t_f006_009_publishes_forbidden_v1_1_root_fail_for_create_run() {
    let definition = forbidden_root_fail_definition();
    let text = serde_json::to_string_pretty(&definition).expect("texte source du brouillon");
    let draft_digest = Sha256Digest::from_bytes(text.as_bytes());
    let normalized = canonicalize_to_vec(&definition).expect("octets JCS attendus");
    let digest = Sha256Digest::from_bytes(&normalized);
    assert_ne!(draft_digest, digest);
    let decoded =
        unleash_harness::ast::decode(&normalized).expect("définition v1.1 de fixture décodable");
    assert_eq!(decoded.workflow_id().as_str(), WORKFLOW_ID);

    let rendezvous = local_test_dir("f006-root-fail-rdv").expect("socket de fixture");
    tokio::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))
        .await
        .expect("protéger le rendez-vous de fixture");
    let data = local_test_dir("f006-root-fail-data").expect("données de fixture");
    let data_root = data.path().to_path_buf();
    let seed_root = data_root.clone();
    let mut create =
        tokio::task::spawn_blocking(move || prepare_manual_draft_command(&seed_root, &text))
            .await
            .expect("préparer le projet de fixture");

    let (daemon, mut client) = start_fixture_daemon(DaemonConfig {
        data_root: Some(data_root.clone()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    })
    .await;
    create.authority_generation = client.hello().authority_generation;
    let created = client
        .send_command(&create)
        .await
        .expect("CreateWorkflowDraft engage le texte manuel");
    assert_eq!(created.state, ReceiptState::Completed);
    assert_eq!(created.aggregate_id, DRAFT.as_uuid());
    assert_eq!(created.new_revision, Revision::new(1));

    let report_id = Uuid::from_u128(0x69b1);
    let report = validate_and_read_catalogue_report(&mut client, 0x69b1, report_id, None)
        .await
        .expect("ValidateWorkflowDraft valide le fail racine v1.1 sur catalogue vide");
    assert_eq!(report.status, WorkflowValidationStatus::Valid);
    assert_eq!(
        report.workflow_profile,
        Some(WorkflowValidationProfile::V1_1)
    );
    assert_eq!(report.project_id, PROJECT);
    assert_eq!(report.validation_report_id, report_id);
    assert_eq!(report.draft_id, DRAFT);
    assert_eq!(report.draft_revision, created.new_revision);
    assert_eq!(report.draft_digest, draft_digest);
    assert_eq!(report.normalized_digest, Some(digest));
    assert!(
        report
            .required_capabilities
            .as_ref()
            .is_some_and(Vec::is_empty)
    );
    assert_eq!(
        report.bounds,
        Some(WorkflowValidationBounds {
            activation_upper_bound: 1,
            max_step_activations: 1,
            max_agent_executions: 0,
            max_concurrent_action_executions: 0,
        })
    );
    assert!(report.diagnostics.is_empty());

    let frozen_report = validate_and_read_catalogue_report(
        &mut client,
        0x69b6,
        Uuid::from_u128(0x69b6),
        Some(report.catalogue_snapshot_ref),
    )
    .await
    .expect("revalider avec le manifeste exact");
    assert_eq!(
        frozen_report,
        WorkflowValidationProjection {
            validation_report_id: Uuid::from_u128(0x69b6),
            ..report.clone()
        }
    );

    let published = publish_and_derive(&mut client, &report, digest)
        .await
        .expect("PublishWorkflowVersion engage la version v1.1 validée");
    assert_run_starts_from_publication(&mut client, create, &published, digest).await;
    drop(client);
    daemon
        .shutdown_graceful("F006 publication du fail racine")
        .await
        .expect("arrêter le daemon de fixture");

    tokio::task::spawn_blocking(move || {
        assert_retained_catalogue_has_no_dependencies(&data_root, report.catalogue_snapshot_ref);
        assert_published_bytes(&data_root, digest, &normalized, &published);
    })
    .await
    .expect("relire le catalogue et les octets publiés");
}

fn forbidden_root_fail_definition() -> Value {
    let mut definition = definition_fixture();
    let fields = definition.as_object_mut().expect("définition objet");
    let _ = fields.insert(
        "body".to_owned(),
        json!({
            "id": "root",
            "kind": "fail",
            "code": "FIXTURE_FAIL",
            "message": "Échec local de fixture",
        }),
    );
    let _ = fields.insert(
        "completion".to_owned(),
        json!({"success_when": {"op": "exists", "path": "/results/root/status"}}),
    );
    definition
}

fn prepare_manual_draft_command(root: &Path, text: &str) -> CommandEnvelope {
    let store = UnleashStore::open(fixture_store_config(root)).expect("Store de fixture");
    let actor = ActorId::new(format!("uid:{}", effective_uid())).expect("acteur local de fixture");
    store
        .register_principal(actor.as_str(), "user", actor.as_str())
        .expect("principal local de fixture");
    seed_project(&store, &actor);
    assert!(
        store
            .read_workflow_validation_registry_entries(PROJECT)
            .expect("registre du projet de fixture")
            .is_empty()
    );
    let command = seed_command(
        &store,
        0x69b0,
        "CreateWorkflowDraft",
        DRAFT.as_uuid(),
        json!({"source": {"kind": "text", "text": text}}),
    );
    store.shutdown().expect("fermer le Store de préparation");
    command
}

fn assert_retained_catalogue_has_no_dependencies(
    root: &Path,
    reference: WorkflowCatalogueSnapshotRef,
) {
    let store = UnleashStore::open(fixture_store_config(root)).expect("Store de relecture");
    let manifest = store
        .read_workflow_validation_catalogue_manifest(PROJECT, reference, None)
        .expect("catalogue du rapport durable");
    assert_eq!(Sha256Digest::from_bytes(&manifest), reference.digest);
    let manifest: Map<String, Value> =
        serde_json::from_slice(&manifest).expect("manifeste objet de fixture");
    assert_eq!(
        manifest.get("profiles"),
        Some(&json!(["unleash.workflow.v1", "unleash.workflow.v1.1"]))
    );
    if let Some(versions) = manifest.get("versions") {
        assert_eq!(versions, &json!([]));
    }
    store.shutdown().expect("fermer le Store de relecture");
}

async fn assign_publication_fixture_mission(
    client: &mut UnleashClient,
    draft: &CommandEnvelope,
) -> (MissionId, Sha256Digest) {
    let mission = MissionId::from_u128(0x69b3);
    let assign = CommandEnvelope {
        request_id: RequestId::from_u128(0x69b3),
        command_id: CommandId::from_u128(0x69b3),
        aggregate_id: mission.as_uuid(),
        command_type: "AssignMission".to_owned(),
        payload: fixture_payload(json!({
            "completion_policy": "mechanical",
            "scopes": {"implementation": {"kind": "project", "revision": 1}},
        })),
        ..draft.clone()
    };
    let assigned = client
        .send_command(&assign)
        .await
        .expect("AssignMission engage le mandat de fixture");
    let scope: Sha256Digest = assigned
        .result_ref
        .as_deref()
        .and_then(|reference| reference.strip_prefix("mission-scope:"))
        .expect("référence du mandat engagé")
        .parse()
        .expect("empreinte du mandat");
    (mission, scope)
}

async fn assert_run_starts_from_publication(
    client: &mut UnleashClient,
    draft: CommandEnvelope,
    published: &CommandReceipt,
    digest: Sha256Digest,
) {
    let (mission, scope) = assign_publication_fixture_mission(client, &draft).await;
    let run = RunId::from_u128(0x69b4);
    let (create, created) =
        create_publication_run(client, draft, run, mission, scope, digest).await;
    let query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x69b5),
        query_type: "GetRun".to_owned(),
        project_id: create.project_id,
        payload: fixture_payload(json!({"run_id": run})),
    };
    let read = client
        .query(&query)
        .await
        .expect("GetRun relit le run préparé");
    let cursor = read.watermark.expect("curseur du run préparé");
    assert_eq!(cursor.stream_id, created.event_cursor.stream_id);
    assert!(cursor.sequence >= created.event_cursor.sequence);
    let version_id = published
        .result_ref
        .as_deref()
        .and_then(|reference| reference.strip_prefix("workflow-version:"))
        .expect("identité de la version publiée");
    assert_eq!(read.result.get("run_id"), Some(&json!(run)));
    assert_eq!(read.result.get("project_id"), Some(&json!(PROJECT)));
    assert_eq!(read.result.get("mission_id"), Some(&json!(mission)));
    assert_eq!(read.result.get("state"), Some(&json!("prepared")));
    assert_eq!(
        read.result.get("workflow_version_id"),
        Some(&json!(version_id))
    );
    assert_eq!(read.result.get("definition_hash"), Some(&json!(digest)));

    let start = CommandEnvelope {
        request_id: RequestId::from_u128(0x69b8),
        command_id: CommandId::from_u128(0x69b8),
        expected_revision: created.new_revision,
        command_type: "StartRun".to_owned(),
        payload: Map::new(),
        ..create
    };
    let started = client
        .send_command(&start)
        .await
        .expect("démarrer le fail publié");
    assert_eq!(started.state, ReceiptState::Completed);
    assert_eq!(started.new_revision, Revision::new(2));
    let failed = client
        .query(&QueryEnvelope {
            request_id: RequestId::from_u128(0x69b9),
            ..query
        })
        .await
        .expect("GetRun relit l’échec durable");
    assert_eq!(failed.result.get("state"), Some(&json!("failed")));
    assert_eq!(
        failed.result.get("workflow_version_id"),
        Some(&json!(version_id))
    );
    assert_eq!(failed.result.get("definition_hash"), Some(&json!(digest)));
    assert_eq!(
        client
            .send_command(&start)
            .await
            .expect("rejouer le démarrage"),
        started
    );
}

async fn create_publication_run(
    client: &mut UnleashClient,
    draft: CommandEnvelope,
    run: RunId,
    mission: MissionId,
    scope: Sha256Digest,
    digest: Sha256Digest,
) -> (CommandEnvelope, CommandReceipt) {
    let create = CommandEnvelope {
        request_id: RequestId::from_uuid(run.as_uuid()),
        command_id: CommandId::from_uuid(run.as_uuid()),
        aggregate_id: run.as_uuid(),
        command_type: "CreateRun".to_owned(),
        payload: fixture_payload(json!({
            "mission_id": mission,
            "source": version_source(digest),
            "purpose": "operational",
            "predecessor_run_id": null,
            "selection_reason": "Préparer le run de la version locale publiée",
            "scope_ref": scope,
        })),
        ..draft
    };
    let created = client
        .send_command(&create)
        .await
        .expect("CreateRun prépare la version publiée");
    assert_eq!(created.state, ReceiptState::Completed);
    assert_eq!(created.aggregate_id, run.as_uuid());
    assert_eq!(created.new_revision, Revision::new(1));
    assert_eq!(created.result_ref, Some(format!("workflow-run:{run}")));
    (create, created)
}

// Le producteur de validation complet n'est pas requis pour exercer son manifeste retenu.
fn definition_with_local_contract() -> Value {
    let mut definition: Value = serde_json::from_str(include_str!(
        "../../../.claude/examples/merge-only-workflow.json"
    ))
    .expect("workflow v1 de fixture");
    let task = definition
        .pointer("/body/steps/0")
        .expect("tâche du workflow v1 de fixture")
        .clone();
    let fields = definition.as_object_mut().expect("définition objet");
    let _ = fields.insert("workflow_id".to_owned(), WORKFLOW_ID.into());
    let _ = fields.insert("body".to_owned(), task);
    let _ = fields.insert(
        "bindings".to_owned(),
        json!({"developer": {"mode": "fixed", "role": {"id": "role.publication", "version": 2}}}),
    );
    let _ = fields.insert(
        "completion".to_owned(),
        json!({"success_when": {"op": "eq", "path": "/results/develop/outputs/ok", "value": true}}),
    );
    definition
}

fn fixture_contract_profile(
    version: u64,
    entry_contract: FixtureSkillContract,
) -> (Value, Value, Value, Value) {
    let input = json!({
        "type": "object",
        "required": ["change_request", "base_snapshot"],
        "properties": {"change_request": {"type": "string"}, "base_snapshot": {"type": "string"}}
    });
    let (output_field, output_type) = if entry_contract.native_executor().is_some() {
        ("sha256", "string")
    } else {
        ("ok", "boolean")
    };
    let output = json!({
        "type": "object",
        "required": [output_field],
        "properties": {(output_field): {"type": output_type}}
    });
    let output_rule = json!({
        "id": "output-shape",
        "validator": "json_schema",
        "phase": "completion",
        "severity": "required",
        "on_unknown": "block",
        "parameters": {"target": "output"}
    });
    let mut rules = Vec::new();
    if matches!(entry_contract, FixtureSkillContract::NativeInputAndOutput) {
        rules.push(json!({
            "id": "input-shape", "validator": "json_schema", "phase": "input",
            "severity": "required", "on_unknown": "fail", "parameters": {"target": "input"}
        }));
    }
    rules.push(output_rule);
    let hash = |value: &Value| canonical_sha256(value).expect("empreinte RFC 8785").hex();
    let required: Vec<_> = rules
        .iter()
        .rev()
        .map(|rule| json!({"id": rule.get("id").expect("règle nommée"), "sha256": hash(rule)}))
        .collect();
    let profile = json!({
        "schema_version": "unleash.contract-profile.v1",
        "profile_id": "contract.publication",
        "version": version,
        "canonicalization": "RFC8785",
        "input_schema_sha256": hash(&input),
        "output_schema_sha256": hash(&output),
        "required_rules": required,
        "allowed_extension_validators": [],
        "execution_versions": {
            "compiler": {"id": "workflow-compiler", "version": 1},
            "evaluator": {"id": "contract-evaluator", "version": 1},
            "validator_catalog": {"id": "validator-catalog", "version": 2}
        }
    });
    let contract =
        json!({"contract_id": "contract.publication", "version": version, "rules": rules});
    (input, output, contract, profile)
}

#[derive(Clone, Copy)]
enum FixtureSkillContract {
    Embedded,
    NativeJsonSha256(u64),
    NativeInputAndOutput,
}

impl FixtureSkillContract {
    fn native_executor(self) -> Option<u64> {
        match self {
            Self::NativeJsonSha256(version) => Some(version),
            Self::NativeInputAndOutput => Some(1),
            Self::Embedded => None,
        }
    }
}

fn add_native_role_metadata(role: &mut Value, actor: &ActorId) {
    role.as_object_mut()
        .expect("rôle natif de fixture")
        .extend(fixture_payload(json!({
            "name": "Empreinte JSON",
            "objective": "Calculer l’empreinte des entrées de la tâche.",
            "responsibilities": ["Rendre une empreinte conforme au contrat."],
            "model_policy": {
                "policy_ref": {"id": NATIVE_MODEL_POLICY_ID, "version": 1},
                "required_capabilities": [], "fallback_allowed": false
            },
            "permission_constraints": {
                "max_scope_kind": "project", "allow_cross_repository": false, "allow_delegation": false
            },
            "scope_policy": {
                "assignment_required": true, "paths_mode": "explicit", "worktree_required": false
            },
            "context_policy": {
                "allowed_sources": ["mission"], "max_input_tokens": 32, "include_private_reasoning": false
            },
            "provenance": {
                "author": actor.as_str(),
                "discovery_receipt_id": ROLE_DISCOVERY, "derived_from": []
            }
        })));
}

fn add_native_skill_metadata(skill: &mut Value, executor_version: u64) {
    skill
        .as_object_mut()
        .expect("bundle de skill objet")
        .extend(fixture_payload(json!({
            "schema_version": "unleash.skill.v2",
            "name": "Empreinte JSON",
            "description": "Empreinte des entrées de la tâche",
            "instructions": "Calculer le SHA-256 du JSON canonique des entrées.",
            "native_executor": {"kind": "json_sha256", "version": executor_version},
            "acl": {"read_scopes": ["project"], "requested_grants": []},
            "evaluation_policy": {"required_checks": ["schema"], "judge_policy": "none"},
            "provenance": {
                "author": "fixture",
                "source_uri": null,
                "license": "Apache-2.0",
                "discovery_receipt_id": SKILL_DISCOVERY,
                "derived_from": []
            }
        })));
}

fn publish_fixture_registry_pin(
    fixture: &workflow_run::Fixture,
    actor: &ActorId,
    (kind, id): (&str, &str),
    (key, version): (&str, u64),
    (scope_kind, scope_owner, scope): (&str, &str, &Value),
    document: &Value,
) -> Value {
    let seed_version = u32::try_from(version).unwrap_or(u32::MAX);
    let (discovery_receipt_id, evaluation_report_id) = match kind {
        "role" => (ROLE_DISCOVERY.to_string(), ROLE_EVALUATION.to_string()),
        "skill" => (SKILL_DISCOVERY.to_string(), SKILL_EVALUATION.to_string()),
        _ => (format!("{key}-discovery"), format!("{key}-evaluation")),
    };
    let digest = workflow_run::publish_scoped_fixture_version_with_references(
        fixture,
        actor.as_str(),
        kind,
        (scope_kind, scope_owner),
        id,
        &workflow_run::FixtureRegistryVersion {
            version_id: key,
            version: seed_version,
            discovery_receipt_id: &discovery_receipt_id,
            evaluation_report_id: &evaluation_report_id,
        },
        document,
    );
    if u64::from(seed_version) != version {
        // Le helper partagé accepte u32. Ajuster ses métadonnées avant tout lecteur de la fixture.
        let sqlite_version =
            i64::try_from(version).expect("version de registre représentable dans SQLite");
        let seed_key = key.to_owned();
        let updated = fixture
            .store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                Ok(tx.execute(
                    "UPDATE registry_versions SET version = ?1
                     WHERE registry_version_id = ?2 AND version = ?3",
                    rusqlite::params![sqlite_version, seed_key, seed_version],
                )?)
            })
            .expect("préparer la version de registre supérieure à u32");
        assert_eq!(updated, 1);
    }
    json!({
        "entry_kind": kind,
        "entry_id": id,
        "registry_version_id": key,
        "version": version,
        "scope": scope,
        "content_hash": digest
    })
}

fn publish_contract_fixture(
    fixture: &workflow_run::Fixture,
    actor: &ActorId,
    entry_contract: FixtureSkillContract,
    contract_version: u64,
) -> (Value, Value, [Value; 2]) {
    let owner = PROJECT.to_string();
    let project = json!({"kind": "project", "owner_id": PROJECT});
    let global = json!({"kind": "global", "owner_id": null});
    let skill_ref = json!({"id": "skill.publication", "version": 2, "scope": project});
    let contract_ref =
        json!({"id": "contract.publication", "version": contract_version, "scope": global});
    let mut role = json!({
        "schema_version": "unleash.role.v1",
        "role_id": "role.publication",
        "version": 2,
        "level": "N",
        "scope": project,
        "entry_skill": skill_ref,
        "skills": [skill_ref],
        "contracts": [contract_ref],
        "requested_capabilities": [],
        "model_policy": {"required_capabilities": [], "fallback_allowed": false},
        "scope_policy": {"worktree_required": false}
    });
    let (input, output, contract, profile) =
        fixture_contract_profile(contract_version, entry_contract);
    let mut skill = json!({
        "schema_version": "unleash.skill.v1",
        "skill_id": "skill.publication",
        "version": 2,
        "scope": project,
        "input_schema": input,
        "output_schema": output,
        "contract": contract,
        "requested_capabilities": [],
        "tools": [],
        "resources": [],
        "acl": {"requested_grants": []},
        "evaluation_policy": {"judge_policy": "none"}
    });
    if let Some(executor_version) = entry_contract.native_executor() {
        add_native_role_metadata(&mut role, actor);
        add_native_skill_metadata(&mut skill, executor_version);
    }

    let role = publish_fixture_registry_pin(
        fixture,
        actor,
        ("role", "role.publication"),
        ("publication-role-v2", 2),
        ("project", owner.as_str(), &project),
        &role,
    );
    let skill = publish_fixture_registry_pin(
        fixture,
        actor,
        ("skill", "skill.publication"),
        ("publication-skill-v2", 2),
        ("project", owner.as_str(), &project),
        &skill,
    );
    let global_key = format!("publication-contract-global-v{contract_version}");
    let expected = publish_fixture_registry_pin(
        fixture,
        actor,
        ("contract", "contract.publication"),
        (&global_key, contract_version),
        ("global", "global", &global),
        &profile,
    );
    // Les mêmes octets sont publiés sous deux portées autorisées, avec deux clés distinctes.
    let project_key = format!("publication-contract-project-v{contract_version}");
    let homonym = publish_fixture_registry_pin(
        fixture,
        actor,
        ("contract", "contract.publication"),
        (&project_key, contract_version),
        ("project", owner.as_str(), &project),
        &profile,
    );
    assert_eq!(expected.get("content_hash"), homonym.get("content_hash"));
    (role, skill, [expected, homonym])
}

fn publication_catalogue(versions: &[Value]) -> Vec<u8> {
    canonicalize_to_vec(&json!({
        "schema_version": 1,
        "profiles": [WorkflowValidationProfile::V1],
        "versions": versions,
    }))
    .expect("manifeste canonique de fixture")
}

struct NativePublication {
    draft: CommandEnvelope,
    digest: Sha256Digest,
    catalogue: [Value; 3],
}

#[derive(Clone, Copy)]
enum NativeWorkflowBody {
    Task,
    SingleTaskSequence {
        success_when: fn(Sha256Digest) -> Value,
    },
}

fn seed_native_publication(
    config: StoreConfig,
    entry_contract: FixtureSkillContract,
    body: NativeWorkflowBody,
) -> NativePublication {
    let actor = ActorId::new(format!("uid:{}", effective_uid())).expect("acteur local de fixture");
    let (fixture, _, _) = workflow_run::prepare(config, actor.clone(), AgentLevel::N, |_, _, _| {});
    seed_project(&fixture.store, &actor);
    let (role, skill, [profile, _]) = publish_contract_fixture(&fixture, &actor, entry_contract, 2);
    let mut definition = definition_with_local_contract();
    assert_eq!(definition.pointer("/body/id"), Some(&json!("develop")));
    assert_eq!(
        definition.pointer("/body/binding"),
        Some(&json!("developer"))
    );
    assert_eq!(
        definition.pointer("/body/task_type"),
        Some(&json!("execute_skill"))
    );
    let done = match body {
        NativeWorkflowBody::Task => {
            json!({"op": "exists", "path": "/results/develop/outputs/sha256"})
        }
        NativeWorkflowBody::SingleTaskSequence { success_when } => {
            let inputs = definition
                .pointer("/body/inputs")
                .expect("entrées épinglées de la tâche");
            let expected = canonical_sha256(inputs).expect("empreinte des entrées épinglées");
            workflow_sequence::sequence_at_budget(&mut definition, 2);
            success_when(expected)
        }
    };
    *definition
        .get_mut("completion")
        .expect("condition du workflow") = json!({"success_when": done});
    let digest = canonical_sha256(&definition).expect("empreinte de la définition");
    let text = serde_json::to_string_pretty(&definition).expect("source du brouillon natif");
    let draft = seed_command(
        &fixture.store,
        0x69c0,
        "CreateWorkflowDraft",
        DRAFT.as_uuid(),
        json!({"source": {"kind": "text", "text": text}}),
    );
    fixture
        .store
        .shutdown()
        .expect("fermer le Store de préparation");
    NativePublication {
        draft,
        digest,
        catalogue: [profile, role, skill],
    }
}

/// Précharge le catalogue natif de qualification réutilisé par l’exemple GUI.
pub(crate) fn prepare_gui_agent_run_link_catalogue(data_root: &Path) -> Value {
    let fixture = seed_native_publication(
        fixture_store_config(data_root),
        FixtureSkillContract::NativeJsonSha256(1),
        NativeWorkflowBody::Task,
    );
    let document = fixture
        .draft
        .payload
        .get("source")
        .and_then(|source| source.get("text"))
        .and_then(Value::as_str)
        .expect("texte du workflow attaché au brouillon de fixture");
    json!({
        "kind": "gui_agent_link_native_catalogue",
        "catalogue_origin": "testkit_preloaded",
        "project_id": PROJECT,
        "workflow_document": serde_json::from_str::<Value>(document)
            .expect("workflow de fixture valide"),
        "normalized_digest": fixture.digest,
        "catalogue": fixture.catalogue,
        "model_policy_id": NATIVE_MODEL_POLICY_ID,
        "exit_code": 0,
    })
}

async fn query_gui_agent_link_catalogue(
    operation: &str,
    payload: Value,
) -> Result<Value, ClientError> {
    let data = local_test_dir("gui-agent-link-catalogue").expect("store de fixture");
    let rendezvous = local_test_dir("gui-agent-link-rdv").expect("socket de fixture");
    tokio::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))
        .await
        .expect("protéger le rendez-vous de fixture");
    let data_root = data.path().to_path_buf();
    tokio::task::spawn_blocking(move || prepare_gui_agent_run_link_catalogue(&data_root))
        .await
        .expect("précharger le catalogue isolé");
    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let (daemon, mut client) = start_fixture_daemon(config).await;
    let response = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x6995),
            query_type: operation.to_owned(),
            project_id: Some(PROJECT),
            payload: fixture_payload(payload),
        })
        .await;
    drop(client);
    daemon
        .shutdown_graceful("Témoin des références du catalogue Agents")
        .await
        .expect("arrêter le daemon de fixture");
    response.map(|response| response.result)
}

#[tokio::test]
async fn t_gui_agent_link_catalogue_projects_the_exact_role() {
    let role = query_gui_agent_link_catalogue(
        "GetRoleVersion",
        json!({"role_id": "role.publication", "version": 2}),
    )
    .await
    .expect("relire le rôle préchargé par IPC");
    assert_eq!(
        role.get("discovery_receipt_id"),
        Some(&json!(ROLE_DISCOVERY))
    );
    assert_eq!(
        role.get("evaluation_report_id"),
        Some(&json!(ROLE_EVALUATION))
    );
    assert_eq!(
        role.pointer("/model_policy/policy_ref"),
        Some(&json!({"id": NATIVE_MODEL_POLICY_ID, "version": 1})),
    );
}

#[tokio::test]
async fn t_gui_agent_link_catalogue_projects_the_exact_skill() {
    let skill = query_gui_agent_link_catalogue(
        "GetSkillVersion",
        json!({"skill_id": "skill.publication", "version": 2}),
    )
    .await
    .expect("relire la compétence native préchargée par IPC");
    assert_eq!(skill.get("id"), Some(&json!("skill.publication")));
    assert_eq!(skill.get("version"), Some(&json!(2)));
    assert_eq!(skill.get("status"), Some(&json!("published")));
    assert_eq!(
        skill.get("discovery_receipt_id"),
        Some(&json!(SKILL_DISCOVERY))
    );
    assert_eq!(
        skill.get("evaluation_report_id"),
        Some(&json!(SKILL_EVALUATION))
    );
}

async fn validate_native_publication(
    data: &Path,
    rendezvous: &Path,
    entry_contract: FixtureSkillContract,
    body: NativeWorkflowBody,
) -> (
    DaemonConfig,
    NativePublication,
    Result<WorkflowValidationProjection, ClientError>,
) {
    tokio::fs::set_permissions(rendezvous, std::fs::Permissions::from_mode(0o700))
        .await
        .expect("protéger le rendez-vous de fixture");
    let seed_config = fixture_store_config(data);
    let mut fixture = tokio::task::spawn_blocking(move || {
        seed_native_publication(seed_config, entry_contract, body)
    })
    .await
    .expect("préparer le catalogue et le texte natif");
    let config = DaemonConfig {
        data_root: Some(data.to_path_buf()),
        rendezvous_dir: Some(rendezvous.to_path_buf()),
        ..DaemonConfig::default()
    };
    let (daemon, mut client) = start_fixture_daemon(config.clone()).await;
    fixture.draft.authority_generation = client.hello().authority_generation;
    let created = client
        .send_command(&fixture.draft)
        .await
        .expect("créer le brouillon");
    assert_eq!(created.state, ReceiptState::Completed);
    assert_eq!(created.new_revision, Revision::new(1));
    let report = validate_and_read_catalogue_report(&mut client, 0x69c1, REPORT, None).await;
    drop(client);
    daemon
        .shutdown_graceful("F006 validation du skill natif")
        .await
        .expect("arrêter le daemon après validation");
    (config, fixture, report)
}

struct PreparedNativeRun {
    config: DaemonConfig,
    daemon: DaemonHandle,
    client: UnleashClient,
    create: CommandEnvelope,
    receipt: CommandReceipt,
    projection: Value,
}

async fn prepare_published_native_run(data: &Path, rendezvous: &Path) -> PreparedNativeRun {
    prepare_published_native_contract(
        data,
        rendezvous,
        FixtureSkillContract::NativeJsonSha256(1),
        NativeWorkflowBody::Task,
        None,
    )
    .await
}

async fn start_native_fixture_daemon(
    mut config: DaemonConfig,
    packaged_worker: Option<&Path>,
) -> (DaemonHandle, UnleashClient) {
    if let Some(executable) = packaged_worker {
        assert!(executable.is_absolute() && executable.is_file());
        config.invocation_worker_executable = Some(executable.to_path_buf());
    }
    start_fixture_daemon(config).await
}

async fn prepare_published_native_contract(
    data: &Path,
    rendezvous: &Path,
    entry_contract: FixtureSkillContract,
    body: NativeWorkflowBody,
    packaged_worker: Option<&Path>,
) -> PreparedNativeRun {
    let (config, fixture, report) =
        validate_native_publication(data, rendezvous, entry_contract, body).await;
    let NativePublication {
        mut draft,
        digest,
        catalogue,
    } = fixture;
    let report = report.expect("ValidateWorkflowDraft accepte le bundle natif épinglé");
    assert_eq!(
        report.status,
        WorkflowValidationStatus::Valid,
        "{:?}",
        report.diagnostics
    );
    assert_eq!(report.draft_id, DRAFT);
    assert_eq!(report.draft_revision, Revision::new(1));
    assert_eq!(report.normalized_digest, Some(digest));
    let manifest = publication_catalogue(&catalogue);
    let reference = report.catalogue_snapshot_ref;
    assert_eq!(
        reference,
        WorkflowCatalogueSnapshotRef {
            schema_version: 1,
            digest: Sha256Digest::from_bytes(&manifest),
        }
    );
    let store_config = fixture_store_config(data);
    tokio::task::spawn_blocking(move || {
        assert_frozen_catalogue_manifest(store_config, reference, &manifest);
    })
    .await
    .expect("relire les pins exacts du catalogue de validation");

    let (daemon, mut client) = start_native_fixture_daemon(config.clone(), packaged_worker).await;
    let published = publish_and_derive(&mut client, &report, digest)
        .await
        .expect("PublishWorkflowVersion engage le workflow natif validé");
    draft.authority_generation = client.hello().authority_generation;
    let (mission, scope) = assign_publication_fixture_mission(&mut client, &draft).await;
    let run = RunId::from_u128(0x69c4);
    let (create, prepared) =
        create_publication_run(&mut client, draft, run, mission, scope, digest).await;
    let detail = client
        .get_run(RequestId::from_u128(0x69c5), PROJECT, run)
        .await
        .expect("GetRun relit le plan natif épinglé");
    assert_eq!(detail.state(), Some("prepared"));
    assert_eq!(detail.watermark.stream_id, prepared.event_cursor.stream_id);
    assert!(detail.watermark.sequence >= prepared.event_cursor.sequence);
    let version_id = published
        .result_ref
        .as_deref()
        .and_then(|value| value.strip_prefix("workflow-version:"))
        .expect("identité de la version publiée");
    assert_eq!(detail.workflow_version_id(), Some(version_id));
    assert_eq!(detail.result.get("definition_hash"), Some(&json!(digest)));
    assert_native_run_pins(&detail.result, &catalogue);
    PreparedNativeRun {
        config,
        daemon,
        client,
        create,
        receipt: prepared,
        projection: detail.result,
    }
}

#[tokio::test]
async fn t_f006_009_publishes_a_workflow_with_a_pinned_native_skill() {
    let rendezvous = local_test_dir("f006-native-rdv").expect("socket de fixture");
    let data = local_test_dir("f006-native-data").expect("données de fixture");
    let prepared = prepare_published_native_run(data.path(), rendezvous.path()).await;
    drop(prepared.client);
    prepared
        .daemon
        .shutdown_graceful("F006 publication du skill natif")
        .await
        .expect("arrêter le daemon de publication");
}

#[tokio::test]
async fn t_f005_001_starts_a_run_with_a_pinned_native_skill() {
    let rendezvous = local_test_dir("f005-native-rdv").expect("socket de fixture");
    let data = local_test_dir("f005-native-data").expect("données de fixture");
    let PreparedNativeRun {
        daemon,
        mut client,
        create,
        receipt: prepared,
        projection,
        ..
    } = prepare_published_native_run(data.path(), rendezvous.path()).await;
    let run = RunId::from_uuid(create.aggregate_id);
    let start = CommandEnvelope {
        request_id: RequestId::from_u128(0x69d0),
        command_id: CommandId::from_u128(0x69d0),
        command_type: "StartRun".to_owned(),
        expected_revision: prepared.new_revision,
        payload: Map::new(),
        ..create
    };
    let started = client.send_command(&start).await;
    let retained = client
        .get_command_receipt(RequestId::from_u128(0x69d1), start.command_id)
        .await;
    let running = client
        .get_run(RequestId::from_u128(0x69d2), PROJECT, run)
        .await;
    drop(client);
    daemon
        .shutdown_graceful("F005 démarrage du skill natif")
        .await
        .expect("arrêter le daemon après StartRun");
    drop(daemon);

    let started = started.expect("StartRun doit activer la tâche au skill natif épinglé");
    assert_eq!(started.command_id, start.command_id);
    assert_eq!(started.aggregate_id, run.as_uuid());
    assert_eq!(started.state, ReceiptState::Completed);
    assert_eq!(started.new_revision, Revision::new(2));
    assert_eq!(started.result_ref, Some(format!("workflow-run:{run}")));
    let retained = retained.expect("relire le reçu de démarrage");
    assert_eq!(retained.authority_generation, start.authority_generation);
    assert_eq!(retained.receipt, started);
    let running = running.expect("GetRun relit le run démarré");
    assert_eq!(running.state(), Some("running"));
    assert_eq!(running.revision(), Some(2));
    assert_eq!(running.watermark.stream_id, started.event_cursor.stream_id);
    assert!(running.watermark.sequence >= started.event_cursor.sequence);
    for field in [
        "workflow_version_id",
        "definition_hash",
        "effective_bundle_hash",
        "plan",
    ] {
        assert_eq!(running.result.get(field), projection.get(field), "{field}");
    }
    let config = fixture_store_config(data.path());
    tokio::task::spawn_blocking(move || {
        assert_native_start_activation(config, &prepared, &started, &projection);
    })
    .await
    .expect("relire la tâche et son activation engagées");
}

#[tokio::test]
async fn t_f005_008_get_run_follows_the_resolution_of_a_step_approval() {
    let rendezvous = local_test_dir("f005-approval-rdv").expect("socket de fixture");
    let data = local_test_dir("f005-approval-data").expect("données de fixture");
    let PreparedNativeRun {
        config,
        daemon,
        mut client,
        create,
        receipt: prepared,
        ..
    } = prepare_published_native_run(data.path(), rendezvous.path()).await;
    let run = RunId::from_uuid(create.aggregate_id);
    let start = CommandEnvelope {
        request_id: RequestId::from_u128(0xa6c0),
        command_id: CommandId::from_u128(0xa6c0),
        command_type: "StartRun".to_owned(),
        expected_revision: prepared.new_revision,
        payload: Map::new(),
        ..create.clone()
    };
    client.send_command(&start).await.expect("activer la tâche");
    drop(client);
    daemon
        .shutdown_graceful("préparation de l'approbation")
        .await
        .expect("arrêter l'incarnation de préparation");
    drop(daemon);

    let action_id = Uuid::from_u128(0xa6c1);
    let payload_digest = Sha256Digest::from_bytes(b"fixture workflow approval");
    let store_config = fixture_store_config(data.path());
    let step = tokio::task::spawn_blocking(move || {
        seed_pending_step_approval(store_config, run, action_id, payload_digest)
    })
    .await
    .expect("retenir l'action d'approbation de fixture");
    let (daemon, mut client) = start_fixture_daemon(config).await;
    let pending = client
        .get_run(RequestId::from_u128(0xa6c2), PROJECT, run)
        .await
        .expect("GetRun pendant l'attente de l'accord");
    let pending = observed_steps(&pending).first().expect("étape activée");
    assert_eq!(pending.get("step_id"), Some(&json!(step)));
    assert_eq!(pending.get("approval_required"), Some(&json!(true)));

    let deny = CommandEnvelope {
        request_id: RequestId::from_u128(0xa6c3),
        command_id: CommandId::from_u128(0xa6c3),
        command_type: "ResolveActionApproval".to_owned(),
        authority_generation: client.hello().authority_generation,
        aggregate_id: action_id,
        expected_revision: Revision::new(1),
        payload: fixture_payload(json!({
            "action_id": action_id,
            "approval_scope": "fixture.workflow-write",
            "payload_digest": payload_digest,
            "decision": "deny",
            "reason": "refus de l'opérateur pendant le test local"
        })),
        ..create
    };
    let resolution = client
        .send_command(&deny)
        .await
        .expect("refus durable par IPC");
    assert_eq!(resolution.state, ReceiptState::Completed);
    let resolved = client
        .get_run(RequestId::from_u128(0xa6c4), PROJECT, run)
        .await
        .expect("GetRun après la résolution");
    let resolved_step = observed_steps(&resolved).first().expect("étape activée");
    assert_eq!(resolved_step.get("step_id"), Some(&json!(step)));
    assert!(resolved_step.get("approval_required").is_none());
    assert!(resolved.watermark.sequence >= resolution.event_cursor.sequence);
    drop(client);
    daemon
        .shutdown_graceful("approbation d'étape vérifiée")
        .await
        .expect("arrêter l'incarnation de lecture");
}

fn observed_steps(detail: &RunDetail) -> &[Value] {
    detail
        .result
        .get("steps")
        .and_then(Value::as_array)
        .expect("projection des activations durables")
}

fn seed_pending_step_approval(
    config: StoreConfig,
    run: RunId,
    action: Uuid,
    payload: Sha256Digest,
) -> String {
    let store = UnleashStore::open(config).expect("ouvrir le Store de fixture");
    let step = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let run = run.to_string();
        let step: String = tx.query_row("SELECT step_id FROM step_instances WHERE run_id=?1", [&run], |r| r.get(0))?;
        // Only the pending action is seeded. The run, activation, refusal and both reads use IPC.
        tx.execute(
            "INSERT INTO actions(action_id,origin_kind,control_principal_id,run_id,step_id,action_type,
                payload_hash,policy_revision,authority_generation,daemon_epoch,fence,state,
                reconcile_strategy,revision,created_at_ms,project_id,approval_scope,updated_at_ms)
             SELECT ?1,'control_plane',?2,?3,?4,'fixture.workflow-write',?5,1,
                    authority_generation,daemon_epoch,0,'approval_required','observe_then_decide',1,
                    ?6,?7,'fixture.workflow-write',?6 FROM daemon_state WHERE singleton=1",
            rusqlite::params![action.to_string(), format!("uid:{}", effective_uid()), run, step,
                payload.as_prefixed_str(), now.as_i64(), PROJECT.to_string()],
        )?;
        Ok(step)
    }).expect("inscrire une action en attente sur l'étape exacte");
    store.shutdown().expect("fermer le Store de fixture");
    step
}

#[expect(
    clippy::panic,
    reason = "La fixture doit conserver le journal du démarrage"
)]
fn assert_native_start_activation(
    config: StoreConfig,
    prepared: &CommandReceipt,
    receipt: &CommandReceipt,
    projection: &Value,
) {
    let store = UnleashStore::open(config).expect("rouvrir le Store du run démarré");
    let cursor = prepared.event_cursor;
    assert_eq!(cursor.stream_id, receipt.event_cursor.stream_id);
    let ReadEventsOutcome::Events { events, .. } = store
        .read_events(cursor.stream_id, cursor.sequence, 32, None)
        .expect("relire les événements depuis la préparation du run")
    else {
        panic!("le curseur du run préparé doit être lisible");
    };
    let mut events = events.iter().filter(|event| {
        event.command_id == Some(receipt.command_id)
            && matches!(event.event_type.as_str(), "RunStarted" | "NodeActivated")
    });
    let start = events.next().expect("événement de démarrage");
    let node = events.next().expect("événement d'activation de la tâche");
    assert!(events.next().is_none());
    assert_eq!(start.event_type, "RunStarted");
    assert_eq!(node.event_type, "NodeActivated");
    assert!(start.sequence < node.sequence && node.sequence <= receipt.event_cursor.sequence);
    for event in [start, node] {
        assert_eq!(event.project_id, Some(PROJECT));
        assert_eq!(event.aggregate_id, receipt.aggregate_id);
        assert_eq!(event.aggregate_revision, receipt.new_revision);
        assert_eq!(
            event.causation,
            EventCausation::from_command_receipt(receipt.receipt_id)
        );
        for field in ["workflow_version_id", "definition_hash"] {
            assert_eq!(event.payload.get(field), projection.get(field), "{field}");
        }
    }
    assert_eq!(
        start.payload.get("effective_bundle_hash"),
        projection.get("effective_bundle_hash")
    );
    assert_eq!(
        node.payload.get("definition_node_id"),
        Some(&json!("develop"))
    );
    assert_eq!(node.payload.get("step_attempt"), Some(&json!(1)));
    assert_eq!(node.payload.get("state"), Some(&json!("ready")));
    let task = node
        .payload
        .get("task_id")
        .and_then(Value::as_str)
        .expect("tâche activée");
    let step = node
        .payload
        .get("step_id")
        .and_then(Value::as_str)
        .expect("étape activée");
    let profile = projection
        .pointer("/plan/bindings/developer/contracts/0")
        .expect("profil épinglé avec le skill d'entrée");
    let effects: (i64, i64, i64) = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT (SELECT COUNT(*) FROM step_instances WHERE run_id=?1), COUNT(*),
                        COUNT(*) FILTER (WHERE t.task_id=?2 AND s.step_id=?3
                          AND s.definition_node_id='develop' AND s.step_attempt=1
                          AND s.state='ready' AND t.state='ready' AND t.scope_id=?4
                          AND t.scope_revision=1 AND t.contract_version_id=?5 AND p.content_hash=?6)
                 FROM tasks t LEFT JOIN step_instances s ON s.run_id=t.run_id AND s.step_id=t.step_id
                 LEFT JOIN registry_versions p ON p.registry_version_id=t.contract_version_id
                 WHERE t.run_id=?1",
                rusqlite::params![
                    receipt.aggregate_id.to_string(),
                    task,
                    step,
                    PROJECT.to_string(),
                    profile.get("registry_version_id").and_then(Value::as_str),
                    profile.get("content_hash").and_then(Value::as_str),
                ],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?)
        })
        .expect("relire la tâche avec la portée et le contrat du plan");
    assert_eq!(effects, (1, 1, 1), "une étape, une tâche, un profil exact");
    store.shutdown().expect("fermer le Store de relecture");
}

// T-F005-001 / REQ-WF-001 : la sortie doit provenir de la tentative réellement lancée.
#[tokio::test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
async fn t_f005_001_executes_the_pinned_native_skill_on_its_admitted_attempt() {
    let executable = PathBuf::from(
        std::env::var_os("UNLEASH_TEST_AGENT_WORKER_BIN").expect("chemin du worker Rust du banc"),
    );
    assert!(executable.is_absolute() && executable.is_file());
    let rendezvous = local_test_dir("f005-worker-rdv").expect("socket de fixture");
    let data = local_test_dir("f005-worker-data").expect("données de fixture");
    let config = fixture_store_config(data.path());
    let mut run = prepare_published_native_run(data.path(), rendezvous.path()).await;
    let outcome = execute_published_native_task(&mut run, &config, &executable).await;
    drop(run.client);
    run.daemon
        .shutdown_graceful("F005 exécution du skill natif")
        .await
        .expect("drainer le worker et arrêter le daemon");
    drop(run.daemon);

    let (attempt, digest) = outcome.expect("produire et attribuer la sortie du skill natif");
    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(config).expect("rouvrir le Store de la tentative");
        assert_retained_native_output(&store, attempt, digest);
        store.shutdown().expect("fermer le Store de relecture");
    })
    .await
    .expect("relire le candidat de sortie natif après arrêt");
}

// T-F005-001/009 / REQ-WF-001/009 / REQ-AGENT-005.
#[tokio::test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
async fn t_f005_001_starts_the_worker_after_socket_assignment() {
    let executable = PathBuf::from(
        std::env::var_os("UNLEASH_TEST_AGENT_WORKER_BIN").expect("chemin du worker Rust du banc"),
    );
    let rendezvous = local_test_dir("f005-auto-rdv").expect("socket de fixture");
    let data = local_test_dir("f005-auto-data").expect("données de fixture");
    let store_config = fixture_store_config(data.path());
    let mut run = prepare_published_native_contract(
        data.path(),
        rendezvous.path(),
        FixtureSkillContract::NativeJsonSha256(1),
        NativeWorkflowBody::Task,
        Some(&executable),
    )
    .await;
    let assignment = assign_native_entry_task(&mut run)
        .await
        .expect("AssignTask");
    let epoch = run.client.hello().daemon_epoch;
    let outcome = observe_automatic_native_output(&run.client, &store_config, &assignment).await;
    drop(run.client);
    run.daemon
        .shutdown_graceful("F005 avant le rejeu de l'affectation")
        .await
        .expect("arrêter le daemon après l'observation du worker");
    drop(run.daemon);
    let (attempt, digest) =
        outcome.expect("exécuter le skill natif après AssignTask sur le socket");

    let (daemon, mut client) = start_native_fixture_daemon(run.config, Some(&executable)).await;
    assert!(client.hello().daemon_epoch.as_u64() > epoch.as_u64());
    let replay = client.send_command(&assignment.command).await;
    drop(client);
    daemon
        .shutdown_graceful("F005 après le rejeu de l'affectation")
        .await
        .expect("arrêter le daemon après rejeu");
    drop(daemon);
    assert_eq!(replay.expect("rejouer AssignTask"), assignment.receipt);

    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(store_config).expect("rouvrir le Store après le rejeu");
        assert_native_attempt_output(&store, &assignment, attempt, digest);
        store.shutdown().expect("fermer le Store de relecture");
    })
    .await
    .expect("relire l'unique tentative et son candidat après redémarrage et rejeu");
}

// T-F005-009 / REQ-WF-009 — le passage à Ready reprend les affectations en file.
#[tokio::test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
async fn t_f005_009_starts_queued_native_workers_after_ready_without_another_command() {
    let executable = PathBuf::from(
        std::env::var_os("UNLEASH_TEST_AGENT_WORKER_BIN").expect("chemin du worker Rust du banc"),
    );
    let rendezvous = local_test_dir("f005-resume-rdv").expect("socket de fixture");
    let data = local_test_dir("f005-resume-data").expect("données de fixture");
    let store_config = fixture_store_config(data.path());
    let mut run = prepare_published_native_run(data.path(), rendezvous.path()).await;
    let assignments = queue_native_assignments_without_worker(&mut run).await;
    let epoch = run.client.hello().daemon_epoch;
    drop(run.client);
    run.daemon
        .shutdown_graceful("F005 avant reprise de la file native")
        .await
        .expect("arrêter le daemon sans worker configuré");
    drop(run.daemon);

    let seed_config = store_config.clone();
    let assignments = tokio::task::spawn_blocking(move || {
        assert_queued_native_assignments(seed_config, &assignments);
        assignments
    })
    .await
    .expect("relire les quatre affectations en file avant reprise");
    let (daemon, client) = start_native_fixture_daemon(run.config, Some(&executable)).await;
    assert!(client.hello().daemon_epoch.as_u64() > epoch.as_u64());
    let outcome = observe_recovered_native_outputs(&client, &store_config, assignments).await;
    drop(client);
    daemon
        .shutdown_graceful("F005 après observation de la reprise")
        .await
        .expect("arrêter les workers après observation");
    drop(daemon);

    let outputs = outcome.expect("reprendre la file native sans nouvelle commande après Ready");
    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(store_config).expect("rouvrir le Store après reprise");
        for (assignment, attempt, digest) in outputs {
            assert_native_attempt_output(&store, &assignment, attempt, digest);
        }
        store.shutdown().expect("fermer le Store de relecture");
    })
    .await
    .expect("relire chaque tentative et sa sortie après reprise");
}

async fn queue_native_assignments_without_worker(
    run: &mut PreparedNativeRun,
) -> Vec<NativeAssignment> {
    let mut assignments = vec![
        assign_native_entry_task(run)
            .await
            .expect("première affectation native"),
    ];
    // Chaque preuve de la nouvelle époque a des octets distincts. Quatre
    // affectations dépassent deux tranches de quatre lectures de la file.
    for id in [0x6a00, 0x6a10, 0x6a20] {
        let create = run.command_envelope(
            id,
            "CreateRun",
            Uuid::from_u128(id),
            Revision::INITIAL,
            Value::Object(run.create.payload.clone()),
        );
        let created = run
            .client
            .send_command(&create)
            .await
            .expect("préparer un autre run natif épinglé");
        assert_eq!(created.state, ReceiptState::Completed);
        assignments.push(
            assign_native_task_for_run(run, &create, created.new_revision, id + 1, false)
                .await
                .expect("mettre une autre affectation native en file"),
        );
    }
    assignments
}

fn assert_queued_native_assignments(config: StoreConfig, assignments: &[NativeAssignment]) {
    let store = UnleashStore::open(config).expect("rouvrir le Store de la file native");
    let pool = store.global_execution_pool_id().expect("pool d'exécution");
    let snapshot = store
        .execution_admission_snapshot(pool)
        .expect("relire la file et les places libres du pool");
    assert_eq!(snapshot.pool.current_occupation, 0);
    assert!(snapshot.pool.effective_limit >= 4);
    assert_eq!(snapshot.queued.len(), assignments.len());
    for assignment in assignments {
        let invocation = store
            .get_invocation_snapshot(assignment.invocation, Some(PROJECT), None, 0, 2)
            .expect("relire une affectation en file")
            .value;
        assert_eq!(invocation.state, "queued");
        assert_eq!(invocation.effective_bundle_hash, assignment.bundle);
        assert!(invocation.attempts.is_empty());
    }
    store.shutdown().expect("fermer le Store avant reprise");
}

async fn observe_recovered_native_outputs(
    client: &UnleashClient,
    config: &StoreConfig,
    assignments: Vec<NativeAssignment>,
) -> Result<Vec<(NativeAssignment, AttemptId, Sha256Digest)>, String> {
    let mut outputs = Vec::with_capacity(assignments.len());
    for assignment in assignments {
        let attempt = tokio::time::timeout(
            Duration::from_secs(20),
            started_native_attempt(client, &assignment),
        )
        .await
        .map_err(|_| {
            format!(
                "aucune tentative native au démarrage pour l'affectation {}",
                assignment.invocation
            )
        })??;
        let digest = await_native_output(config, assignment.invocation, attempt).await?;
        outputs.push((assignment, attempt, digest));
    }
    Ok(outputs)
}

#[tokio::test]
async fn t_f005_009_signals_reobservation_when_a_native_snapshot_expires_between_reads() {
    let rendezvous = local_test_dir("f005-expiry-rdv").expect("socket de fixture");
    let data = local_test_dir("f005-expiry-data").expect("données de fixture");
    let config = fixture_store_config(data.path());
    let mut run = prepare_published_native_run(data.path(), rendezvous.path()).await;
    let assignment = assign_native_entry_task(&mut run)
        .await
        .expect("affecter le skill natif sans worker configuré");
    drop(run.client);
    run.daemon
        .shutdown_graceful("F005 avant le contrôle de l'échéance")
        .await
        .expect("fermer le writer du daemon");
    drop(run.daemon);
    tokio::task::spawn_blocking(move || {
        assert_native_plan_expires_between_reads(config, assignment.invocation);
    })
    .await
    .expect("signaler la nécessité de réobserver le plan natif");
}

fn assert_native_plan_expires_between_reads(mut config: StoreConfig, invocation: InvocationId) {
    let boot_identity = config.boot_identity.clone();
    let clock = Arc::new(ManualClock::new(config.clock.now_ms().as_i64()));
    config.clock = clock.clone();
    let store = UnleashStore::open(config).expect("rouvrir seul le Store avec l'horloge manuelle");
    let (_, previous, started) = store
        .enter_daemon_recovery(&boot_identity, DaemonInstanceId::from_u128(0x6af0))
        .expect("entrer dans la nouvelle époque du Store");
    store
        .finish_daemon_recovery(previous, started.event_id, Vec::new())
        .expect("rendre le Store prêt pour l'observation");
    let evidence = store
        .observe_invocation_admission_eligibility(invocation)
        .expect("observer le plan natif dans l'époque courante")
        .expect("observation native disponible");
    let pool = store.global_execution_pool_id().expect("pool d'exécution");
    let before = store
        .execution_admission_snapshot(pool)
        .expect("snapshot avec une preuve encore valide");
    assert_eq!(
        store
            .native_assignment_admissions(&before)
            .expect("lire le plan à temps")
            .get(&invocation),
        Some(&evidence)
    );
    let deadline = before.token.valid_until.expect("échéance de l'observation");
    let remaining =
        u64::try_from(deadline.as_i64() - clock.utc_ms()).expect("observation déjà expirée");
    assert!(remaining > 0);
    clock.advance_ms(remaining);
    let stale = store.native_assignment_admissions(&before);
    let fresh = store
        .execution_admission_snapshot(pool)
        .expect("snapshot après échéance sans écriture");
    assert_eq!(
        fresh.token,
        AdmissionSnapshotToken {
            valid_until: None,
            ..before.token
        }
    );
    let queued = fresh
        .queued
        .iter()
        .find(|candidate| candidate.unit == AdmissionUnit::Invocation(invocation))
        .expect("invocation toujours en file");
    assert!(queued.eligibility_evidence.is_none());
    store.shutdown().expect("fermer le Store d'observation");
    assert!(
        matches!(&stale, Err(StoreError::EvidenceUnavailable(_))),
        "l'échéance doit signaler au pilote une réobservation : {stale:?}"
    );
}

fn assert_native_attempt_output(
    store: &UnleashStore,
    assignment: &NativeAssignment,
    attempt: AttemptId,
    digest: Sha256Digest,
) {
    let invocation = store
        .get_invocation_snapshot(assignment.invocation, Some(PROJECT), None, 0, 2)
        .expect("relire l'invocation et ses tentatives")
        .value;
    assert_eq!(invocation.effective_bundle_hash, assignment.bundle);
    assert_eq!(invocation.attempts.len(), 1);
    let persisted = invocation.attempts.first().expect("tentative persistante");
    assert_eq!(persisted.attempt_id, attempt);
    assert_eq!(persisted.ordinal, 1);
    assert_retained_native_output(store, attempt, digest);
}

fn assert_retained_native_output(store: &UnleashStore, attempt: AttemptId, digest: Sha256Digest) {
    // RFC 8785 des entrées base_snapshot et change_request de merge-only-workflow.json.
    let expected =
        br#"{"sha256":"sha256:abaa47f5ad3f64724ed045d310d2014af03eecd815771656b85c7f7d76d1accf"}"#;
    let retained = store
        .read_invocation_output_candidate(attempt)
        .expect("vérifier les octets du candidat dans le CAS")
        .expect("candidat persistant pour cette tentative");
    assert_eq!(retained.as_slice(), expected.as_slice());
    assert_eq!(
        digest.as_prefixed_str(),
        "sha256:b2d683481d33f606056c6643e5256c6a2eb8ac721aa498bb757a43bdfbdbaff1"
    );
    assert_eq!(Sha256Digest::from_bytes(&retained), digest);
}

// T-F005-001 / REQ-WF-001 / REQ-AGENT-005 — observer l’inventaire avant tout lancement.
#[tokio::test]
async fn t_f005_001_attests_the_native_input_and_output_rules_before_admission() {
    let rendezvous = local_test_dir("f005-rules-rdv").expect("socket de fixture");
    let data = local_test_dir("f005-rules-data").expect("données de fixture");
    let config = fixture_store_config(data.path());
    let mut run = prepare_published_native_contract(
        data.path(),
        rendezvous.path(),
        FixtureSkillContract::NativeInputAndOutput,
        NativeWorkflowBody::Task,
        None,
    )
    .await;
    let assignment = assign_native_entry_task(&mut run)
        .await
        .expect("AssignTask");
    let invocation = assignment.invocation;
    let bundle = assignment.bundle;
    let read_config = config.clone();
    let hash =
        tokio::task::spawn_blocking(move || native_observation_hash(&read_config, &assignment))
            .await
            .expect("attendre l’observation native");
    drop(run.client);
    run.daemon
        .shutdown_graceful("F005 inventaire des règles locales")
        .await
        .expect("arrêter le daemon après observation");
    drop(run.daemon);

    let hash = hash.expect("l'observateur doit publier sa décision pour l'affectation");
    let proof: Value = tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(config).expect("rouvrir le Store de l’observation");
        let bytes = store
            .read_verified_object_bytes(hash)
            .expect("relire la preuve CAS");
        store.shutdown().expect("fermer le Store");
        serde_json::from_slice(&bytes).expect("décoder l’observation publiée")
    })
    .await
    .expect("relire l’inventaire avant admission");
    assert_eq!(proof.get("invocation_id"), Some(&json!(invocation)));
    assert_eq!(proof.get("effective_bundle_hash"), Some(&json!(bundle)));
    assert_eq!(
        proof.get("billable_effects"),
        Some(&json!([])),
        "les deux règles locales épinglées doivent produire un inventaire vide avant admission"
    );
    for (field, path) in [
        ("run_plan", "/effective_bundle_hash"),
        ("role", "/plan/bindings/developer/role/content_hash"),
        ("skill", "/plan/bindings/developer/entry_skill/content_hash"),
        (
            "contract",
            "/plan/bindings/developer/contracts/0/content_hash",
        ),
    ] {
        assert_eq!(
            proof
                .get("effect_documents")
                .and_then(|pins| pins.get(field)),
            Some(
                run.projection
                    .pointer(path)
                    .expect("document épinglé dans le run")
            ),
            "{field}"
        );
    }
}

fn native_observation_hash(
    config: &StoreConfig,
    assignment: &NativeAssignment,
) -> Result<Sha256Digest, String> {
    let (_, token) = wait_for_native_turn_coordinates(config, assignment)?;
    let unit = AdmissionUnit::Invocation(assignment.invocation);
    let binding = format!(
        "execution-eligibility:v1:{}:{}:{}:{}:{}:{}",
        unit.kind(),
        assignment.invocation,
        assignment.revision,
        token.authority_generation,
        token.daemon_epoch,
        token.inputs
    );
    let db = Connection::open_with_flags(&config.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("lire la décision de l’observateur");
    let hash: String = db
        .query_row(
            "SELECT e.object_hash FROM admission_eligibility_observations a
             JOIN evidence e USING(evidence_id)
             JOIN object_references r ON r.owner_kind='evidence' AND r.owner_id=e.evidence_id
                 AND r.source_field='object_hash' AND r.object_hash=e.object_hash AND r.state='live'
             WHERE e.snapshot_ref=?1 AND e.producer_id=?2 AND e.kind='observation'
                 AND e.schema_version=1 AND e.availability='available'
             ORDER BY a.observation_seq DESC LIMIT 1",
            rusqlite::params![binding, INVOCATION_ELIGIBILITY_OBSERVER_PRINCIPAL],
            |row| row.get(0),
        )
        .map_err(|error| format!("observation de l’affectation indisponible ({error})"))?;
    hash.parse()
        .map_err(|error| format!("empreinte de l’observation invalide ({error})"))
}

struct NativeAssignment {
    task: Uuid,
    invocation: InvocationId,
    revision: Revision,
    bundle: Sha256Digest,
    command: CommandEnvelope,
    receipt: CommandReceipt,
}

impl PreparedNativeRun {
    fn command_envelope(
        &self,
        id: u128,
        verb: &str,
        aggregate_id: Uuid,
        expected_revision: Revision,
        payload: Value,
    ) -> CommandEnvelope {
        CommandEnvelope {
            request_id: RequestId::from_u128(id),
            command_id: CommandId::from_u128(id),
            command_type: verb.to_owned(),
            aggregate_id,
            expected_revision,
            payload: fixture_payload(payload),
            ..self.create.clone()
        }
    }

    async fn command(
        &mut self,
        id: u128,
        verb: &str,
        aggregate_id: Uuid,
        expected_revision: Revision,
        payload: Value,
    ) -> Result<CommandReceipt, String> {
        let command = self.command_envelope(id, verb, aggregate_id, expected_revision, payload);
        self.client
            .send_command(&command)
            .await
            .map_err(|error| format!("{verb}: {error:?}"))
    }
}

// La sélection épingle le profil configuré. La politique du calcul natif lui accorde zéro appel modèle.
async fn configure_native_assignment_policy(run: &mut PreparedNativeRun) -> Result<(), String> {
    let profile_id = Uuid::from_u128(0x69e3);
    let configured = run
        .command(
            0x69e3,
            "SetProviderProfile",
            profile_id,
            Revision::INITIAL,
            json!({
                "provider_kind": "lmstudio", "dialect": {"kind": "openai_chat_completions", "version": 1},
                "endpoint": "http://127.0.0.1:9/v1", "model": "workflow-native-fixture",
                "locality": "local_only", "server_management": "user_managed",
                "auth": {"kind": "none"}, "pricing": {"kind": "none_local"},
                "limits": {
                    "max_inflight": 1, "connect_timeout_ms": 2000, "queue_timeout_ms": 1000,
                    "load_timeout_ms": 180_000, "first_token_timeout_ms": 60_000, "generation_timeout_ms": 300_000
                },
                "declared_capabilities": ["text"]
            }),
        )
        .await?;
    assert_eq!(configured.new_revision, Revision::new(1));
    let profile = run
        .client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x69e4),
            query_type: "GetProviderProfile".to_owned(),
            project_id: Some(PROJECT),
            payload: fixture_payload(json!({"profile_id": profile_id, "profile_version": 1})),
        })
        .await
        .map_err(|error| format!("GetProviderProfile: {error:?}"))?
        .result;
    assert_eq!(profile.get("profile_id"), Some(&json!(profile_id)));
    assert_eq!(profile.get("profile_version"), Some(&json!(1)));
    let digest: Sha256Digest = profile
        .get("configuration_digest")
        .and_then(Value::as_str)
        .expect("empreinte du profil configuré")
        .parse()
        .expect("SHA-256 du profil configuré");
    let reference = json!({"profile_id": profile_id, "profile_version": 1, "digest": digest});
    let scope = json!({"kind": "project", "owner_id": PROJECT});
    let settings = run
        .command(
            0x69e5,
            "SetSettings",
            PROJECT.as_uuid(),
            Revision::INITIAL,
            json!({"scope_kind": "project", "scope_id": PROJECT, "patch": {
                "model_selection_binding": {
                    "operation": "upsert", "configuration_scope": scope,
                    "skill_ref": {"skill_id": "skill.publication", "skill_version": 2, "skill_scope": scope},
                    "preferred_profile_ref": reference
                },
                "model_policy_version": {
                    "operation": "publish", "policy_id": NATIVE_MODEL_POLICY_ID,
                    "allowed_profiles": [reference], "allowed_capabilities": [], "fallback_profiles": [],
                    "limits": {
                        "max_llm_calls": 0, "max_output_tokens": 0,
                        "max_cost_microusd": 0, "max_duration_seconds": 60
                    }
                }
            }}),
        )
        .await?;
    assert_eq!(settings.new_revision, Revision::new(1));
    Ok(())
}

async fn assign_native_entry_task(run: &mut PreparedNativeRun) -> Result<NativeAssignment, String> {
    let create = run.create.clone();
    let revision = run.receipt.new_revision;
    assign_native_task_for_run(run, &create, revision, 0x69e0, true).await
}

async fn assign_native_task_for_run(
    run: &mut PreparedNativeRun,
    create: &CommandEnvelope,
    revision: Revision,
    command_id: u128,
    configure_policy: bool,
) -> Result<NativeAssignment, String> {
    let run_id = create.aggregate_id;
    let started = run
        .command(command_id, "StartRun", run_id, revision, json!({}))
        .await?;
    assert_eq!(started.state, ReceiptState::Completed);
    let node = native_receipt_event(&run.client, &started, run_id, "NodeActivated").await?;
    assert_eq!(
        node.payload.get("definition_node_id"),
        Some(&json!("develop"))
    );
    let task: Uuid = node
        .payload
        .get("task_id")
        .and_then(Value::as_str)
        .expect("tâche activée")
        .parse()
        .expect("identité de la tâche");
    let agent = AgentId::from_u128(command_id + 1);
    let mission = create.payload.get("mission_id").expect("mission du run");
    let created = run
        .command(
            command_id + 1,
            "CreateAgent",
            agent.as_uuid(),
            Revision::INITIAL,
            json!({
                "mission_id": mission,
                "mission_revision": 1, "task_id": task, "task_revision": 1,
            }),
        )
        .await?;
    assert_eq!(created.state, ReceiptState::Completed);
    if configure_policy {
        configure_native_assignment_policy(run).await?;
    }
    let command = run.command_envelope(
        command_id + 2,
        "AssignTask",
        task,
        Revision::new(1),
        json!({"agent_id": agent}),
    );
    let assigned = run
        .client
        .send_command(&command)
        .await
        .map_err(|error| format!("AssignTask: {error:?}"))?;
    assert_eq!(assigned.state, ReceiptState::Accepted);
    let invocation: InvocationId = assigned
        .result_ref
        .as_deref()
        .and_then(|reference| reference.strip_prefix("invocation:"))
        .expect("invocation du reçu AssignTask")
        .parse()
        .expect("identité de l’invocation");
    let queued = native_receipt_event(
        &run.client,
        &assigned,
        invocation.as_uuid(),
        "InvocationQueued",
    )
    .await?;
    assert_eq!(queued.payload.get("task_id"), Some(&json!(task)));
    assert_eq!(
        queued.payload.get("trigger_event_id"),
        Some(&json!(node.event_id))
    );
    let bundle = queued
        .payload
        .get("effective_bundle_hash")
        .and_then(Value::as_str)
        .expect("bundle engagé à la mise en file")
        .parse()
        .expect("empreinte du bundle");
    Ok(NativeAssignment {
        task,
        invocation,
        revision: queued.aggregate_revision,
        bundle,
        command,
        receipt: assigned,
    })
}

async fn observe_automatic_native_output(
    client: &UnleashClient,
    config: &StoreConfig,
    assignment: &NativeAssignment,
) -> Result<(AttemptId, Sha256Digest), String> {
    let invocation = assignment.invocation;
    let attempt = tokio::time::timeout(
        Duration::from_secs(20),
        started_native_attempt(client, assignment),
    )
    .await
    .map_err(|_| {
        format!("AssignTask n'a lancé aucune tentative native dans les 20 s ({invocation})")
    })??;
    let digest = await_native_output(config, invocation, attempt).await?;
    Ok((attempt, digest))
}

async fn started_native_attempt(
    client: &UnleashClient,
    assignment: &NativeAssignment,
) -> Result<AttemptId, String> {
    let cursor = assignment.receipt.event_cursor;
    let invocation = assignment.invocation.as_uuid();
    let mut stream = client
        .subscribe_events(&SubscribeEventsRequest {
            stream_id: cursor.stream_id,
            after_sequence: cursor.sequence,
            project_id: Some(PROJECT),
            aggregate_id: Some(invocation),
            batch_limit: 16,
        })
        .await
        .map_err(|error| format!("suivre la tentative IPC : {error:?}"))?;
    while let Some(frame) = stream
        .next_frame()
        .await
        .map_err(|error| format!("lire la tentative IPC : {error:?}"))?
    {
        let SubscribeEventsFrame::Events { events, .. } = frame else {
            return Err("le flux exige une resynchronisation avant le démarrage".to_owned());
        };
        if let Some(started) = events.into_iter().find(|event| {
            event.event_type == "InvocationStarted" && event.aggregate_id == invocation
        }) {
            let pid = started
                .payload
                .get("process_identity")
                .and_then(|identity| identity.get("pid"))
                .and_then(Value::as_u64);
            assert!(pid.is_some_and(|pid| pid > 0));
            return started
                .payload
                .get("attempt_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "InvocationStarted n'a pas d'identité de tentative".to_owned())?
                .parse()
                .map_err(|error| format!("identité de tentative invalide : {error}"));
        }
    }
    Err("le flux IPC est fermé avant le démarrage".to_owned())
}

async fn native_receipt_event(
    client: &UnleashClient,
    receipt: &CommandReceipt,
    aggregate: Uuid,
    kind: &str,
) -> Result<EventEnvelope, String> {
    let mut stream = client
        .subscribe_events(&SubscribeEventsRequest {
            stream_id: receipt.event_cursor.stream_id,
            after_sequence: Sequence::new(receipt.event_cursor.sequence.as_u64() - 1),
            project_id: Some(PROJECT),
            aggregate_id: Some(aggregate),
            batch_limit: 16,
        })
        .await
        .expect("suivre le dernier événement du reçu");
    let frame = tokio::time::timeout(Duration::from_secs(20), stream.next_frame())
        .await
        .expect("événement engagé dans le délai de la fixture")
        .expect("lire le flux IPC")
        .expect("flux du daemon ouvert");
    let SubscribeEventsFrame::Events { events, .. } = frame else {
        return Err(format!("le flux exige une resynchronisation pour {kind}"));
    };
    events
        .into_iter()
        .find(|event| {
            event.event_type == kind
                && event.command_id == Some(receipt.command_id)
                && event.aggregate_id == aggregate
                && event.sequence == receipt.event_cursor.sequence
        })
        .ok_or_else(|| format!("événement {kind} absent au curseur du reçu"))
}

async fn execute_published_native_task(
    run: &mut PreparedNativeRun,
    config: &StoreConfig,
    executable: &Path,
) -> Result<(AttemptId, Sha256Digest), String> {
    let assignment = assign_native_entry_task(run).await?;
    let invocation = assignment.invocation;
    let read_config = config.clone();
    let (pool, token) = tokio::task::spawn_blocking(move || {
        wait_for_native_turn_coordinates(&read_config, &assignment)
    })
    .await
    .expect("lire les coordonnées du tour")?;
    let unit = AdmissionUnit::Invocation(invocation);
    let mut inputs = ExecutionSchedulingInputs::default();
    inputs.budgets.insert(unit, Vec::new());
    let turn = run
        .daemon
        .schedule_invocation_worker(pool, token, inputs, executable)
        .await
        .map_err(|error| match error {
            WorkerLaunchError::Admission(error @ StoreError::EvidenceUnavailable(_)) => {
                format!("preuve d’admission indisponible pour {invocation} ({error:?})")
            }
            WorkerLaunchError::Admission(error @ StoreError::RevisionConflict { .. }) => {
                format!("jeton du tour périmé après observation de {invocation} ({error:?})")
            }
            error => format!("ordonnancement du worker : {error:?}"),
        })?;
    let InvocationWorkerStep::Admitted { admission, start } = turn else {
        return Err(format!(
            "invocation attendue {invocation}, décision {turn:?}"
        ));
    };
    assert_eq!(admission.unit, unit);
    let attempt = admission.attempt_id.expect("tentative réservée");
    let (cursor, identity) =
        start.map_err(|error| format!("démarrage du worker Rust : {error:?}"))?;
    assert_eq!(cursor.stream_id, admission.event_cursor.stream_id);
    assert!(cursor.sequence > admission.event_cursor.sequence);
    assert!(identity.pid > 0);
    let digest = await_native_output(config, invocation, attempt).await?;
    Ok((attempt, digest))
}

async fn await_native_output(
    config: &StoreConfig,
    invocation: InvocationId,
    attempt: AttemptId,
) -> Result<Sha256Digest, String> {
    let database = config.db_path.clone();
    tokio::task::spawn_blocking(move || wait_for_native_output(&database, invocation, attempt))
        .await
        .expect("observer la référence de sortie de la tentative")
        .ok_or_else(|| {
            format!("aucun candidat pour l’invocation {invocation}, tentative {attempt}")
        })
}

fn wait_for_native_turn_coordinates(
    config: &StoreConfig,
    assignment: &NativeAssignment,
) -> Result<(PoolId, AdmissionSnapshotToken), String> {
    let db = Connection::open_with_flags(&config.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("lire la file du daemon");
    let invocation = assignment.invocation;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let (pool, token) = native_turn_coordinates(&db, assignment)?;
        if let Some(expiry) = token.valid_until {
            if expiry <= config.clock.now_ms() {
                return Err(format!(
                    "observation d’éligibilité expirée pour {invocation}"
                ));
            }
            return Ok((pool, token));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "aucune observation d’éligibilité disponible pour {invocation} et son bundle {} \
                 après 20 s (entrées {}, observations {})",
                assignment.bundle, token.inputs, token.observations
            ));
        }
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
}

fn native_turn_coordinates(
    db: &Connection,
    assignment: &NativeAssignment,
) -> Result<(PoolId, AdmissionSnapshotToken), String> {
    // Lire la dernière décision et son jeton dans le même instantané SQLite.
    let invocation = assignment.invocation;
    let (pool, generation, epoch, inputs, observations, expiry) = db
        .query_row(
            "SELECT p.pool_id,d.authority_generation,d.daemon_epoch,s.revision,o.revision,
                    (SELECT CASE WHEN e.producer_id=?5 AND e.kind='observation'
                                  AND e.schema_version=1 AND e.availability='available'
                                 THEN a.valid_until_ms END
                     FROM admission_eligibility_observations a
                     JOIN evidence e USING(evidence_id) WHERE e.snapshot_ref=printf(
                       'execution-eligibility:v1:%s:%s:%d:%s:%d:%d',?4,i.invocation_id,i.revision,
                       d.authority_generation,d.daemon_epoch,s.revision)
                     ORDER BY a.observation_seq DESC LIMIT 1)
             FROM capacity_pools p, daemon_state d, admission_source_clock s, admission_observation_clock o,
                  invocations i
             WHERE p.pool_kind='execution' AND p.scope_key='global' AND p.unit='slot'
               AND d.singleton=1 AND s.singleton=1 AND o.singleton=1
               AND i.invocation_id=?1 AND i.task_id=?2 AND i.state='queued' AND i.effective_bundle_hash=?3
               AND EXISTS(SELECT 1 FROM object_references WHERE owner_kind='task' AND owner_id=?2
                   AND source_field GLOB 'effective_bundle/*' AND state='live' AND object_hash=?3)",
            rusqlite::params![
                invocation.to_string(),
                assignment.task.to_string(),
                assignment.bundle.as_prefixed_str(),
                AdmissionUnit::Invocation(invocation).kind(),
                INVOCATION_ELIGIBILITY_OBSERVER_PRINCIPAL,
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                ))
            },
        )
        .optional()
        .expect("lire l’affectation et son observation")
        .ok_or_else(|| format!("affectation en file ou bundle vivant absent pour {invocation}"))?;
    let epoch = u64::try_from(epoch).expect("époque du daemon négative");
    let inputs = u64::try_from(inputs).expect("révision des entrées négative");
    let observations = u64::try_from(observations).expect("révision des observations négative");
    Ok((
        pool.parse().expect("pool global"),
        AdmissionSnapshotToken {
            authority_generation: generation.parse().expect("lignée courante"),
            daemon_epoch: unleash_domain::DaemonEpoch::new(epoch),
            inputs: Revision::new(inputs),
            observations: Revision::new(observations),
            valid_until: expiry.map(TimestampMs::new),
        },
    ))
}

fn wait_for_native_output(
    database: &Path,
    invocation: InvocationId,
    attempt: AttemptId,
) -> Option<Sha256Digest> {
    let db = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("observer la tentative dans le Store actif");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let hash: Option<String> = db
            .query_row(
                "SELECT r.object_hash FROM invocation_attempts a JOIN object_references r
                 ON r.owner_kind='invocation_attempt' AND r.owner_id=a.attempt_id
                 WHERE a.invocation_id=?1 AND a.attempt_id=?2 AND r.source_field='output_candidate'
                   AND r.state='live'",
                rusqlite::params![invocation.to_string(), attempt.to_string()],
                |row| row.get(0),
            )
            .optional()
            .expect("lire la référence du candidat");
        if let Some(hash) = hash {
            return Some(hash.parse().expect("empreinte du candidat"));
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[tokio::test]
async fn t_f006_009_refuses_an_unknown_native_skill_executor_version() {
    let rendezvous = local_test_dir("f006-native-rdv").expect("socket de fixture");
    let data = local_test_dir("f006-native-data").expect("données de fixture");
    let (_, _, report) = validate_native_publication(
        data.path(),
        rendezvous.path(),
        FixtureSkillContract::NativeJsonSha256(2),
        NativeWorkflowBody::Task,
    )
    .await;
    assert!(
        matches!(&report, Err(ClientError::Remote(error))
            if error.code == ErrorCode::ContractViolation
                && error.reason_code == Some(ReasonCode::EvidenceUnavailable)),
        "le catalogue contient un exécuteur natif inconnu : {report:?}"
    );
}

fn assert_native_run_pins(run: &Value, [profile, role, skill]: &[Value; 3]) {
    let plan = run.get("plan").expect("plan conservé par le run");
    let digest = canonical_sha256(plan).expect("empreinte du plan natif relu");
    assert_eq!(run.get("effective_bundle_hash"), Some(&json!(digest)));
    let pin = |entry: &Value, scope: &Value| {
        json!({
            "registry_version_id": entry.get("registry_version_id").expect("version de fixture"),
            "content_hash": entry.get("content_hash").expect("empreinte des octets de fixture"),
            "scope": scope,
        })
    };
    let project = json!({"kind": "project", "owner_id": PROJECT});
    let role = pin(role, &project);
    let skill = pin(skill, &project);
    let profile = pin(profile, &json!({"kind": "global"}));
    assert_eq!(
        plan.pointer("/bindings/developer"),
        Some(&json!({
            "state": "bound", "role": role, "entry_skill": skill,
            "skills": [skill], "contracts": [profile]
        }))
    );
}

// T-F008-006 / REQ-CONTRACT-006/010 — verdict d'entrée d'un run publié.
#[tokio::test]
async fn t_f008_006_persists_entry_rule_verdict_on_start_run() {
    let rendezvous = local_test_dir("f008-entry-rdv").expect("socket de fixture");
    let data = local_test_dir("f008-entry-data").expect("données de fixture");
    let PreparedNativeRun {
        config,
        daemon,
        mut client,
        create,
        receipt: prepared,
        projection,
    } = prepare_published_native_contract(
        data.path(),
        rendezvous.path(),
        FixtureSkillContract::NativeInputAndOutput,
        NativeWorkflowBody::Task,
        None,
    )
    .await;
    let run = RunId::from_uuid(create.aggregate_id);
    let epoch = client.hello().daemon_epoch;
    let mut start = CommandEnvelope {
        request_id: RequestId::from_u128(0x69f0),
        command_id: CommandId::from_u128(0x69f0),
        command_type: "StartRun".to_owned(),
        expected_revision: prepared.new_revision,
        payload: Map::new(),
        ..create
    };
    let started = client.send_command(&start).await.expect("StartRun");
    assert_eq!(started.state, ReceiptState::Completed);
    assert_eq!(started.new_revision, Revision::new(2));
    let initial_events = read_run_events(&client, &prepared, started.event_cursor).await;
    drop(client);
    daemon
        .shutdown_graceful("redémarrage après verdict d'entrée")
        .await
        .expect("arrêter le daemon après StartRun");
    drop(daemon);

    let (daemon, mut client) = start_fixture_daemon(config).await;
    assert!(client.hello().daemon_epoch.as_u64() > epoch.as_u64());
    start.request_id = RequestId::from_u128(0x69f1);
    assert_eq!(
        client.send_command(&start).await.expect("rejouer StartRun"),
        started
    );
    let running = client
        .get_run(RequestId::from_u128(0x69f2), PROJECT, run)
        .await
        .expect("relire le run après redémarrage et rejeu");
    assert_eq!(running.state(), Some("running"));
    assert_eq!(running.revision(), Some(2));
    for field in [
        "workflow_version_id",
        "definition_hash",
        "effective_bundle_hash",
        "plan",
    ] {
        assert_eq!(running.result.get(field), projection.get(field), "{field}");
    }
    let events = read_run_events(&client, &prepared, running.watermark).await;
    drop(client);
    daemon
        .shutdown_graceful("relecture du verdict d'entrée terminée")
        .await
        .expect("arrêter le daemon de relecture");

    let verdict = assert_entry_contract_verdict(&events, &started, &projection);
    assert_eq!(
        initial_events
            .iter()
            .find(|event| event.event_id == verdict.event_id),
        Some(verdict),
        "le flux après rejeu conserve le verdict engagé avant le redémarrage"
    );
}

// T-F008-006 / REQ-CONTRACT-001/006 — verdict de clôture sur la sortie d'une tentative native.
#[tokio::test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
async fn t_f008_006_persists_completion_rule_verdict_for_native_output() {
    let executable = PathBuf::from(
        std::env::var_os("UNLEASH_TEST_AGENT_WORKER_BIN").expect("chemin du worker Rust du banc"),
    );
    let rendezvous = local_test_dir("f008-output-rdv").expect("socket de fixture");
    let data = local_test_dir("f008-output-data").expect("données de fixture");
    let store_config = fixture_store_config(data.path());
    let mut run = prepare_published_native_contract(
        data.path(),
        rendezvous.path(),
        FixtureSkillContract::NativeInputAndOutput,
        NativeWorkflowBody::Task,
        Some(&executable),
    )
    .await;
    let run_id = RunId::from_uuid(run.create.aggregate_id);
    let epoch = run.client.hello().daemon_epoch;
    let assignment = assign_native_entry_task(&mut run)
        .await
        .expect("AssignTask");
    let outcome = observe_automatic_native_output(&run.client, &store_config, &assignment).await;
    drop(run.client);
    run.daemon
        .shutdown_graceful("F008 après remise de la sortie native")
        .await
        .expect("arrêter le daemon après remise de la sortie");
    drop(run.daemon);
    let (attempt, digest) = outcome.expect("observer la sortie du vrai worker sur sa tentative");

    let (daemon, mut client) = start_native_fixture_daemon(run.config, Some(&executable)).await;
    assert!(client.hello().daemon_epoch.as_u64() > epoch.as_u64());
    let replay = client.send_command(&assignment.command).await;
    let detail = client
        .get_run(RequestId::from_u128(0x69f3), PROJECT, run_id)
        .await
        .expect("relire le run après redémarrage");
    let events = read_publication_events(&client, run.receipt.event_cursor, detail.watermark).await;
    drop(client);
    daemon
        .shutdown_graceful("F008 après relecture de la clôture")
        .await
        .expect("arrêter le daemon de relecture");
    drop(daemon);
    assert_eq!(replay.expect("rejouer AssignTask"), assignment.receipt);

    let assignment = tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(store_config).expect("rouvrir le Store après le rejeu");
        assert_native_attempt_output(&store, &assignment, attempt, digest);
        store.shutdown().expect("fermer le Store de relecture");
        assignment
    })
    .await
    .expect("relire les octets exacts de la tentative après redémarrage");
    assert_native_output_contract_verdict(
        &events,
        run_id,
        &run.projection,
        &assignment,
        attempt,
        digest,
    );
}

// T-F005-001 / T-F008-006 — fin normale d’une séquence native avant tout arrêt du daemon.
#[tokio::test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
async fn t_f008_006_native_sequence_observes_normal_completion() {
    assert_native_sequence_completion(
        |expected| {
            json!({
                "op": "eq",
                "path": "/results/delivery/outputs/sha256",
                "value": expected
            })
        },
        "succeeded",
        None,
    )
    .await;
}

#[tokio::test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
async fn t_f008_006_native_sequence_fails_when_validated_output_does_not_meet_done() {
    assert_native_sequence_completion(
        |expected| {
            json!({
                "op": "ne",
                "path": "/results/develop/outputs/sha256",
                "value": expected
            })
        },
        "failed",
        Some("DONE_NOT_MET"),
    )
    .await;
}

async fn assert_native_sequence_completion(
    success_when: fn(Sha256Digest) -> Value,
    expected_state: &str,
    expected_reason: Option<&str>,
) {
    let executable = PathBuf::from(
        std::env::var_os("UNLEASH_TEST_AGENT_WORKER_BIN").expect("chemin du worker Rust du banc"),
    );
    let rendezvous = local_test_dir("f008-sequence-rdv").expect("socket de fixture");
    let data = local_test_dir("f008-sequence-data").expect("données de fixture");
    let store = fixture_store_config(data.path());
    let mut run = prepare_published_native_contract(
        data.path(),
        rendezvous.path(),
        FixtureSkillContract::NativeInputAndOutput,
        NativeWorkflowBody::SingleTaskSequence { success_when },
        Some(&executable),
    )
    .await;
    let run_id = RunId::from_uuid(run.create.aggregate_id);
    let assignment = assign_native_entry_task(&mut run)
        .await
        .expect("AssignTask");
    let output = observe_automatic_native_output(&run.client, &store, &assignment).await;
    let detail = wait_for_native_sequence_end(&mut run.client, run_id).await;
    let events =
        read_publication_events(&run.client, run.receipt.event_cursor, detail.watermark).await;
    let (attempt, digest) = output.expect("sortie de la tentative du worker natif");
    let verdict = assert_native_output_contract_verdict(
        &events,
        run_id,
        &run.projection,
        &assignment,
        attempt,
        digest,
    );
    assert_eq!(
        detail.state(),
        Some(expected_state),
        "GetRun doit exposer la décision de success_when avant l'arrêt du daemon"
    );
    let terminal = assert_native_sequence_end(
        &events,
        &detail,
        &assignment,
        attempt,
        verdict,
        expected_reason,
    );
    drop(run.client);
    run.daemon
        .shutdown_graceful("F008 après la lecture de la fin de séquence")
        .await
        .expect("arrêter le daemon après GetRun");
    drop(run.daemon);
    let (daemon, mut client) = start_native_fixture_daemon(run.config, Some(&executable)).await;
    let replay = client.send_command(&assignment.command).await;
    let restored = client
        .get_run(RequestId::from_u128(0x6b00), PROJECT, run_id)
        .await
        .expect("relire la séquence terminée après réouverture");
    let history =
        read_publication_events(&client, run.receipt.event_cursor, restored.watermark).await;
    drop(client);
    daemon
        .shutdown_graceful("F008 après réouverture de la séquence")
        .await
        .expect("arrêter le daemon de relecture");
    drop(daemon);
    data.close().expect("retirer les données de fixture");
    rendezvous
        .close()
        .expect("retirer le rendez-vous de fixture");
    assert_eq!(replay.expect("rejouer l'affectation"), assignment.receipt);
    assert_eq!(restored.result, detail.result);
    let replayed_verdict = assert_native_output_contract_verdict(
        &history,
        run_id,
        &run.projection,
        &assignment,
        attempt,
        digest,
    );
    assert_eq!(replayed_verdict, verdict);
    assert_eq!(
        assert_native_sequence_end(
            &history,
            &restored,
            &assignment,
            attempt,
            replayed_verdict,
            expected_reason,
        ),
        terminal
    );
}

fn assert_native_sequence_end<'a>(
    events: &'a [EventEnvelope],
    detail: &RunDetail,
    assignment: &NativeAssignment,
    attempt: AttemptId,
    verdict: &EventEnvelope,
    expected_reason: Option<&str>,
) -> &'a EventEnvelope {
    let single_event = |kind: &str, aggregate: Uuid| {
        let mut matching = events
            .iter()
            .filter(|event| event.event_type == kind && event.aggregate_id == aggregate);
        let event = matching.next().expect("événement de fin durable");
        assert!(
            matching.next().is_none(),
            "{kind} dupliqué pour {aggregate}"
        );
        event
    };
    let completed = single_event("InvocationCompleted", assignment.invocation.as_uuid());
    assert_eq!(completed.payload.get("attempt_id"), Some(&json!(attempt)));
    assert_eq!(
        completed.payload.get("process_exit_observed"),
        Some(&json!(true))
    );
    assert_eq!(completed.payload.get("exit_code"), Some(&json!(0)));
    let task = single_event("TaskCompleted", assignment.task);
    assert_eq!(task.payload.get("state"), Some(&json!("succeeded")));
    assert_eq!(task.payload.get("attempt_id"), Some(&json!(attempt)));
    assert_eq!(
        task.payload.get("output_sha256"),
        verdict.payload.get("output_sha256")
    );
    let task_started = single_event("TaskStarted", assignment.task);
    assert_eq!(
        task_started.payload.get("attempt_id"),
        Some(&json!(attempt))
    );
    let elapsed = (task.occurred_at - task_started.occurred_at).num_milliseconds();
    let step = observed_steps(detail)
        .iter()
        .find(|step| step.get("step_id") == task.payload.get("step_id"))
        .expect("GetRun relit le step exact de la tentative");
    assert_eq!(step.get("duration_ms"), Some(&json!(elapsed)));
    assert_eq!(step.get("state"), Some(&json!("succeeded")));
    assert!(step.get("failure_code").is_none());
    let terminal = single_event("RunTerminated", verdict.aggregate_id);
    assert!(
        verdict.sequence < completed.sequence
            && completed.sequence < task.sequence
            && task.sequence < terminal.sequence
    );
    assert_eq!(terminal.project_id, Some(PROJECT));
    assert_eq!(
        terminal.payload.get("state").and_then(Value::as_str),
        detail.state()
    );
    assert_eq!(
        terminal.payload.get("reason").and_then(Value::as_str),
        expected_reason
    );
    assert_eq!(
        detail
            .result
            .get("terminal_observation")
            .and_then(|observation| observation.get("code"))
            .and_then(Value::as_str),
        expected_reason
    );
    assert_eq!(
        detail.revision(),
        Some(terminal.aggregate_revision.as_u64())
    );
    let mut cause = terminal;
    while cause.event_id != verdict.event_id {
        assert_eq!(cause.causation.kind, EventCausationKind::Event);
        let parent: Uuid = cause
            .causation
            .id
            .parse()
            .expect("identité de l'événement causal");
        cause = events
            .iter()
            .find(|prior| prior.event_id == parent && prior.sequence < cause.sequence)
            .expect("la fin du run remonte au verdict de la tentative");
    }
    assert_eq!(cause, verdict);
    terminal
}

async fn wait_for_native_sequence_end(client: &mut UnleashClient, run: RunId) -> RunDetail {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut request = 0x6a00;
    loop {
        let detail = client
            .get_run(RequestId::from_u128(request), PROJECT, run)
            .await
            .expect("GetRun sur le daemon actif");
        let remaining = deadline.saturating_duration_since(Instant::now());
        if detail.state() != Some("running") || remaining.is_zero() {
            return detail;
        }
        request += 1;
        tokio::time::sleep(remaining.min(Duration::from_millis(50))).await;
    }
}

fn assert_native_output_contract_verdict<'a>(
    events: &'a [EventEnvelope],
    run: RunId,
    prepared_run: &Value,
    assignment: &NativeAssignment,
    attempt: AttemptId,
    output_sha256: Sha256Digest,
) -> &'a EventEnvelope {
    let started = events
        .iter()
        .find(|event| {
            event.event_type == "InvocationStarted"
                && event.aggregate_id == assignment.invocation.as_uuid()
        })
        .expect("relire le démarrage de la tentative");
    assert_eq!(started.payload.get("attempt_id"), Some(&json!(attempt)));

    let mut verdicts = events
        .iter()
        .filter(|event| event.event_type == "ContractEvaluated");
    let entry = verdicts.next().expect("verdict d'entrée durable absent");
    assert_eq!(entry.aggregate_id, run.as_uuid());
    assert_eq!(entry.payload.get("phase"), Some(&json!("input")));
    assert_eq!(entry.payload.get("verdict"), Some(&json!("pass")));
    let completion = verdicts
        .next()
        .expect("verdict de clôture durable absent après la remise de la sortie");
    assert!(
        verdicts.next().is_none(),
        "un seul verdict par phase attendu"
    );
    assert_eq!(completion.aggregate_id, run.as_uuid());
    assert_eq!(completion.project_id, Some(PROJECT));
    assert!(entry.sequence < started.sequence && started.sequence < completion.sequence);

    let payload = &completion.payload;
    assert_eq!(payload.get("phase"), Some(&json!("completion")));
    assert_eq!(payload.get("definition_node_id"), Some(&json!("develop")));
    assert_eq!(payload.get("task_id"), Some(&json!(assignment.task)));
    assert_eq!(
        payload.get("invocation_id"),
        Some(&json!(assignment.invocation))
    );
    assert_eq!(payload.get("attempt_id"), Some(&json!(attempt)));
    assert_eq!(
        payload.get("evaluated_subject_revision"),
        Some(&json!(started.aggregate_revision))
    );
    assert_eq!(payload.get("output_sha256"), Some(&json!(output_sha256)));
    assert_eq!(payload.get("verdict"), Some(&json!("pass")));
    for field in [
        "workflow_version_id",
        "definition_hash",
        "effective_bundle_hash",
    ] {
        assert_eq!(payload.get(field), prepared_run.get(field), "{field}");
    }
    assert_eq!(
        payload.get("contract_ref"),
        prepared_run.pointer("/plan/bindings/developer/contracts/0")
    );

    let (_, _, contract, profile) =
        fixture_contract_profile(2, FixtureSkillContract::NativeInputAndOutput);
    assert_eq!(
        payload.get("execution_versions"),
        profile.get("execution_versions")
    );
    let published_rule = contract
        .get("rules")
        .and_then(Value::as_array)
        .and_then(|rules| {
            rules
                .iter()
                .find(|rule| rule.get("id").and_then(Value::as_str) == Some("output-shape"))
        })
        .expect("règle de clôture publiée");
    let rule_sha256 = canonical_sha256(published_rule).expect("empreinte de la règle publiée");
    let results = payload
        .get("rule_results")
        .and_then(Value::as_array)
        .expect("résultat des règles de clôture");
    assert_eq!(results.len(), 1, "seule la règle de clôture est évaluée");
    let rule = results.first().expect("résultat de la règle de clôture");
    assert_eq!(rule.get("rule_id"), Some(&json!("output-shape")));
    assert_eq!(rule.get("rule_sha256"), Some(&json!(rule_sha256)));
    assert_eq!(rule.get("validator"), Some(&json!("json_schema")));
    assert_eq!(rule.get("status"), Some(&json!("pass")));
    completion
}

async fn read_run_events(
    client: &UnleashClient,
    prepared: &CommandReceipt,
    through: EventCursor,
) -> Vec<EventEnvelope> {
    read_publication_events(client, prepared.event_cursor, through)
        .await
        .into_iter()
        .filter(|event| event.aggregate_id == prepared.aggregate_id)
        .collect()
}

#[expect(clippy::panic, reason = "Le témoin exige le rejeu du flux courant")]
async fn read_publication_events(
    client: &UnleashClient,
    from: EventCursor,
    through: EventCursor,
) -> Vec<EventEnvelope> {
    assert_eq!(from.stream_id, through.stream_id);
    // Garder les événements de cycle de vie du daemon pour atteindre le watermark global.
    let mut stream = client
        .subscribe_events(&SubscribeEventsRequest {
            stream_id: from.stream_id,
            after_sequence: from.sequence,
            project_id: None,
            aggregate_id: None,
            batch_limit: 32,
        })
        .await
        .expect("ouvrir le flux d'événements");
    tokio::time::timeout(Duration::from_secs(20), async {
        let mut result = Vec::new();
        loop {
            let frame = stream.next_frame().await.expect("lire le flux de fixture");
            let Some(SubscribeEventsFrame::Events { events, cursor }) = frame else {
                panic!("rejeu du journal attendu, reçu {frame:?}");
            };
            assert_eq!(cursor.stream_id, through.stream_id);
            result.extend(
                events
                    .into_iter()
                    .filter(|event| event.sequence <= through.sequence),
            );
            if cursor.sequence >= through.sequence {
                return result;
            }
        }
    })
    .await
    .expect("rejouer le flux jusqu'au watermark")
}

fn assert_entry_contract_verdict<'a>(
    events: &'a [EventEnvelope],
    started: &CommandReceipt,
    prepared_run: &Value,
) -> &'a EventEnvelope {
    let ready = events
        .iter()
        .find(|event| event.event_type == "NodeActivated")
        .expect("relire l'activation engagée");
    assert_eq!(ready.payload.get("state"), Some(&json!("ready")));
    let mut verdicts = events
        .iter()
        .filter(|event| event.event_type == "ContractEvaluated");
    let verdict = verdicts
        .next()
        .expect("verdict d'entrée durable absent après rejeu");
    assert!(
        verdicts.next().is_none(),
        "un seul verdict d'entrée attendu"
    );
    assert_eq!(verdict.project_id, Some(PROJECT));
    assert_eq!(verdict.aggregate_id, started.aggregate_id);
    assert_eq!(verdict.aggregate_revision, started.new_revision);
    assert_eq!(verdict.command_id, Some(started.command_id));
    assert_eq!(
        verdict.causation,
        EventCausation::from_command_receipt(started.receipt_id)
    );
    assert!(verdict.sequence < ready.sequence);

    let payload = &verdict.payload;
    assert_eq!(payload.get("phase"), Some(&json!("input")));
    assert_eq!(payload.get("definition_node_id"), Some(&json!("develop")));
    assert_eq!(
        payload.get("evaluated_subject_revision"),
        prepared_run.get("revision")
    );
    for field in [
        "workflow_version_id",
        "definition_hash",
        "effective_bundle_hash",
    ] {
        assert_eq!(payload.get(field), prepared_run.get(field), "{field}");
    }
    assert_eq!(
        payload.get("contract_ref"),
        prepared_run.pointer("/plan/bindings/developer/contracts/0")
    );
    assert_eq!(
        payload.get("entry_skill"),
        prepared_run.pointer("/plan/bindings/developer/entry_skill")
    );
    let inputs = json!({
        "change_request": "Réaliser la modification du scope",
        "base_snapshot": "fixture-snapshot-base"
    });
    let input_sha256 = canonical_sha256(&inputs).expect("empreinte des entrées de fixture");
    assert_eq!(payload.get("input_sha256"), Some(&json!(input_sha256)));
    let (_, _, _, profile) =
        fixture_contract_profile(2, FixtureSkillContract::NativeInputAndOutput);
    assert_eq!(
        payload.get("execution_versions"),
        profile.get("execution_versions")
    );
    assert_eq!(payload.get("verdict"), Some(&json!("pass")));
    let required_rules = profile
        .get("required_rules")
        .and_then(Value::as_array)
        .expect("liste des règles publiées");
    let rule_sha256 = required_rules
        .iter()
        .find(|rule| rule.get("id").and_then(Value::as_str) == Some("input-shape"))
        .and_then(|rule| rule.get("sha256"))
        .and_then(Value::as_str)
        .expect("empreinte de la règle d'entrée publiée");
    let rule_sha256 = Sha256Digest::parse_hex(rule_sha256).expect("empreinte hex publiée");
    let results = payload
        .get("rule_results")
        .and_then(Value::as_array)
        .expect("résultats des règles d'entrée");
    assert_eq!(results.len(), 1, "seule la règle d'entrée est évaluée");
    let rule = results.first().expect("résultat de la règle d'entrée");
    assert_eq!(rule.get("rule_id"), Some(&json!("input-shape")));
    assert_eq!(rule.get("rule_sha256"), Some(&json!(rule_sha256)));
    assert_eq!(rule.get("validator"), Some(&json!("json_schema")));
    assert_eq!(rule.get("status"), Some(&json!("pass")));
    verdict
}

fn submit_fixture_publication(
    store: &UnleashStore,
    caller: &CallerAuthority,
    report: &WorkflowValidationProjection,
    command_id: u128,
) -> Result<CommandReceipt, StoreError> {
    let mut command = seed_command(
        store,
        command_id,
        "PublishWorkflowVersion",
        report.draft_id.as_uuid(),
        json!({
            "draft_id": report.draft_id,
            "draft_revision": report.draft_revision,
            "validation_report_id": report.validation_report_id,
            "normalized_digest": report.normalized_digest,
            "workflow_id": WORKFLOW_ID,
            "expected_previous_version": 0
        }),
    );
    command.expected_revision = report.draft_revision;
    let projects = HashSet::from([report.project_id]);
    store
        .publish_workflow_version(command, caller.clone(), Some(&projects))
        .map(|outcome| outcome.receipt().clone())
}

fn seed_contract_draft(store: &UnleashStore, actor: &ActorId) -> (Sha256Digest, Vec<u8>) {
    let definition = definition_with_local_contract();
    let text = serde_json::to_string_pretty(&definition).expect("texte du workflow v1");
    let normalized = canonicalize_to_vec(&definition).expect("octets JCS exacts");
    let decoded = unleash_harness::ast::decode(&normalized).expect("workflow v1 de fixture valide");
    assert_eq!(decoded.workflow_id().as_str(), WORKFLOW_ID);
    seed_project_and_draft(store, actor, &text);
    (Sha256Digest::from_bytes(text.as_bytes()), normalized)
}

fn contract_fixture_report(
    draft_digest: Sha256Digest,
    normalized: &[u8],
    manifest: &[u8],
) -> WorkflowValidationProjection {
    WorkflowValidationProjection {
        schema_version: 1,
        project_id: PROJECT,
        validation_report_id: REPORT,
        draft_id: DRAFT,
        draft_revision: Revision::new(1),
        draft_digest,
        catalogue_snapshot_ref: WorkflowCatalogueSnapshotRef {
            schema_version: 1,
            digest: Sha256Digest::from_bytes(manifest),
        },
        compiler_version: env!("CARGO_PKG_VERSION").to_owned(),
        workflow_profile: Some(WorkflowValidationProfile::V1),
        status: WorkflowValidationStatus::Valid,
        diagnostics: Vec::new(),
        diagnostics_truncated: false,
        bounds: Some(WorkflowValidationBounds {
            activation_upper_bound: 2,
            max_step_activations: 100,
            max_agent_executions: 5,
            max_concurrent_action_executions: 0,
        }),
        required_capabilities: Some(Vec::new()),
        normalized_digest: Some(Sha256Digest::from_bytes(normalized)),
    }
}

#[test]
fn t_f006_009_publishes_the_exact_contract_from_the_retained_catalogue() {
    let data = local_test_dir("f006-publish-contract").expect("données SQLite de fixture");
    let actor = ActorId::new(format!("uid:{}", effective_uid())).expect("acteur local de fixture");
    let config = fixture_store_config(data.path());
    let (fixture, _, caller) =
        workflow_run::prepare(config, actor.clone(), AgentLevel::N, |_, _, _| {});
    let store = &fixture.store;
    let (draft_digest, normalized) = seed_contract_draft(store, &actor);
    let (role, skill, [contract, homonym]) =
        publish_contract_fixture(&fixture, &actor, FixtureSkillContract::Embedded, 2);
    let exact = publication_catalogue(&[contract, role.clone(), skill.clone()]);
    let wrong_scope = publication_catalogue(&[homonym, role, skill]);
    let report = contract_fixture_report(draft_digest, &normalized, &exact);
    let other_report = WorkflowValidationProjection {
        validation_report_id: Uuid::from_u128(0x6924),
        catalogue_snapshot_ref: WorkflowCatalogueSnapshotRef {
            schema_version: 1,
            digest: Sha256Digest::from_bytes(&wrong_scope),
        },
        ..report.clone()
    };
    record_report_fixture(
        store,
        &actor,
        0x6921,
        &other_report,
        wrong_scope,
        &normalized,
    );
    let refusal = submit_fixture_publication(store, &caller, &other_report, 0x6922);
    assert!(
        matches!(&refusal, Err(StoreError::EvidenceUnavailable(_))),
        "le contrat homonyme est publié avec les mêmes octets, sous une autre portée : {refusal:?}"
    );
    assert!(matches!(
        store.inspect_command_receipt(&actor, CommandId::from_u128(0x6922)),
        Err(StoreError::NotFound(_))
    ));

    record_report_fixture(store, &actor, 0x6923, &report, exact, &normalized);
    let published = submit_fixture_publication(store, &caller, &report, 0x6925)
        .expect("le rôle, le skill d'entrée et le profil global épinglé sont exacts");
    assert_eq!(published.state, ReceiptState::Completed);
    assert_publication_event(store, &published, Sha256Digest::from_bytes(&normalized));
    fixture
        .store
        .shutdown()
        .expect("fermer le Store du témoin de catalogue");
}

#[test]
fn t_f006_009_refuses_publication_without_the_role_contract_in_the_catalogue() {
    let data = local_test_dir("f006-publish-missing-contract").expect("données SQLite de fixture");
    let actor = ActorId::new(format!("uid:{}", effective_uid())).expect("acteur local de fixture");
    let config = fixture_store_config(data.path());
    let (fixture, _, caller) =
        workflow_run::prepare(config, actor.clone(), AgentLevel::N, |_, _, _| {});
    let store = &fixture.store;
    let (draft_digest, normalized) = seed_contract_draft(store, &actor);
    let (role, skill, _) =
        publish_contract_fixture(&fixture, &actor, FixtureSkillContract::Embedded, 2);
    let manifest = publication_catalogue(&[role, skill]);
    let report = contract_fixture_report(draft_digest, &normalized, &manifest);
    record_report_fixture(store, &actor, 0x6931, &report, manifest, &normalized);

    let command_id = 0x6932;
    let refusal = submit_fixture_publication(store, &caller, &report, command_id);
    assert!(
        matches!(&refusal, Err(StoreError::EvidenceUnavailable(_))),
        "le profil épinglé est publié mais absent du catalogue retenu : {refusal:?}"
    );
    assert!(matches!(
        store.inspect_command_receipt(&actor, CommandId::from_u128(command_id)),
        Err(StoreError::NotFound(_))
    ));
    let publications: i64 = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT COUNT(*) FROM workflow_publication_versions WHERE workflow_id = ?1",
                [WORKFLOW_ID],
                |row| row.get(0),
            )?)
        })
        .expect("relire les publications V028 de la fixture");
    assert_eq!(publications, 0);
    fixture
        .store
        .shutdown()
        .expect("fermer le Store du témoin de refus");
}

struct FrozenCatalogueFixture {
    draft_digest: Sha256Digest,
    normalized_digest: Sha256Digest,
    manifest: Vec<u8>,
}

fn seed_frozen_catalogue(config: StoreConfig, contract_version: u64) -> FrozenCatalogueFixture {
    let actor = ActorId::new(format!("uid:{}", effective_uid())).expect("acteur local de fixture");
    let (fixture, _, _) = workflow_run::prepare(config, actor.clone(), AgentLevel::N, |_, _, _| {});
    let (draft_digest, normalized) = seed_contract_draft(&fixture.store, &actor);
    let (role, skill, [contract, _]) = publish_contract_fixture(
        &fixture,
        &actor,
        FixtureSkillContract::Embedded,
        contract_version,
    );
    fixture
        .store
        .shutdown()
        .expect("fermer le Store après publication du catalogue");
    FrozenCatalogueFixture {
        draft_digest,
        normalized_digest: Sha256Digest::from_bytes(&normalized),
        manifest: publication_catalogue(&[contract, role, skill]),
    }
}

async fn validate_and_read_catalogue_report(
    client: &mut UnleashClient,
    id: u128,
    report_id: Uuid,
    catalogue: Option<WorkflowCatalogueSnapshotRef>,
) -> Result<WorkflowValidationProjection, ClientError> {
    let command = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: Some(PROJECT),
        aggregate_id: report_id,
        expected_revision: Revision::INITIAL,
        command_type: "ValidateWorkflowDraft".to_owned(),
        payload: fixture_payload(json!({
            "draft_id": DRAFT,
            "draft_revision": Revision::new(1),
            "catalogue_snapshot_ref": catalogue,
        })),
    };
    let receipt = client.send_command(&command).await?;
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(receipt.command_id, command.command_id);
    assert_eq!(receipt.aggregate_id, report_id);
    assert_eq!(receipt.new_revision, Revision::new(1));
    assert_eq!(
        receipt.result_ref,
        Some(format!("workflow-validation:{report_id}"))
    );

    let query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id + 1),
        query_type: "GetWorkflowValidation".to_owned(),
        project_id: command.project_id,
        payload: fixture_payload(json!({ "validation_report_id": report_id })),
    };
    let response = client.query(&query).await?;
    let cursor = response.watermark.expect("curseur de relecture du rapport");
    assert_eq!(cursor.stream_id, receipt.event_cursor.stream_id);
    assert!(cursor.sequence >= receipt.event_cursor.sequence);
    Ok(serde_json::from_value(response.result).expect("rapport typé"))
}

fn assert_frozen_catalogue_manifest(
    config: StoreConfig,
    reference: WorkflowCatalogueSnapshotRef,
    expected: &[u8],
) {
    let store = UnleashStore::open(config).expect("rouvrir le Store de validation");
    let manifest = store
        .read_workflow_validation_catalogue_manifest(PROJECT, reference, None)
        .expect("relire le manifeste durable et ses trois pins");
    assert_eq!(manifest.as_slice(), expected);
    store.shutdown().expect("fermer le Store de relecture");
}

fn revoke_frozen_contract(config: StoreConfig, retained: &WorkflowValidationProjection) {
    let store = UnleashStore::open(config).expect("rouvrir le Store de fixture");
    let changed = store
        .execute_in_writer_tx(WriteCriticality::Normal, |tx, _| {
            Ok(tx.execute(
                "UPDATE registry_versions SET publication_state = 'revoked'
                 WHERE registry_version_id = ?1 AND publication_state = 'published'",
                ["publication-contract-global-v2"],
            )?)
        })
        .expect("révoquer le profil global épinglé");
    assert_eq!(changed, 1);
    let candidates = store
        .read_workflow_validation_registry_entries(PROJECT)
        .expect("relire les candidats encore éligibles");
    assert!(
        candidates
            .iter()
            .any(|entry| entry.registry_version_id.as_str() == "publication-contract-project-v2")
    );
    let snapshot = store
        .get_workflow_validation_snapshot(retained.validation_report_id, PROJECT, None)
        .expect("le rapport historique reste lisible après révocation");
    assert_eq!(&snapshot.value, retained);
    let manifest = store
        .read_workflow_validation_catalogue_manifest(PROJECT, retained.catalogue_snapshot_ref, None)
        .expect("le manifeste historique reste lisible après révocation");
    assert_eq!(
        Sha256Digest::from_bytes(&manifest),
        retained.catalogue_snapshot_ref.digest
    );
    store.shutdown().expect("fermer le Store de fixture");
}

async fn assert_rejects_revoked_catalogue(
    config: DaemonConfig,
    store_config: StoreConfig,
    retained: WorkflowValidationProjection,
) {
    let reference = retained.catalogue_snapshot_ref;
    tokio::task::spawn_blocking(move || revoke_frozen_contract(store_config, &retained))
        .await
        .expect("révoquer une dépendance exacte entre les validations");

    let (daemon, mut client) = start_fixture_daemon(config).await;
    let command_id = 0x6945;
    let refused = validate_and_read_catalogue_report(
        &mut client,
        command_id,
        Uuid::from_u128(0x6947),
        Some(reference),
    )
    .await;
    let receipt = client
        .get_command_receipt(
            RequestId::from_u128(0x6948),
            CommandId::from_u128(command_id),
        )
        .await;
    drop(client);
    daemon
        .shutdown_graceful("F006 dépendance révoquée")
        .await
        .expect("arrêter le daemon après le refus de validation");
    assert!(
        matches!(&refused, Err(ClientError::Remote(error))
            if error.reason_code == Some(ReasonCode::EvidenceUnavailable)),
        "le catalogue retenu exige encore le profil global : {refused:?}"
    );
    assert!(
        matches!(&receipt, Err(ClientError::Remote(error))
            if error.code == ErrorCode::NotFoundOrHidden),
        "un refus de catalogue ne doit pas engager de reçu : {receipt:?}"
    );
}

#[tokio::test]
async fn t_f006_007_revalidates_against_the_exact_frozen_catalogue() {
    assert_frozen_catalogue(2, true).await;
}

#[tokio::test]
async fn t_f006_007_revalidates_a_frozen_catalogue_with_a_registry_version_above_u32() {
    assert_frozen_catalogue(u64::from(u32::MAX) + 1, false).await;
}

async fn assert_frozen_catalogue(contract_version: u64, check_revocation: bool) {
    let rendezvous = local_test_dir("f006-frozen-rdv").expect("répertoire de socket de fixture");
    tokio::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))
        .await
        .expect("protéger le répertoire de rendez-vous");
    let data = local_test_dir("f006-frozen-data").expect("données SQLite de fixture");
    let store_config = fixture_store_config(data.path());
    let seed_config = store_config.clone();
    let fixture =
        tokio::task::spawn_blocking(move || seed_frozen_catalogue(seed_config, contract_version))
            .await
            .expect("publier les dépendances locales et créer le brouillon");
    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    };

    let (daemon, mut client) = start_fixture_daemon(config.clone()).await;
    let first = validate_and_read_catalogue_report(&mut client, 0x6940, REPORT, None).await;
    drop(client);
    daemon
        .shutdown_graceful("F006 catalogue capturé")
        .await
        .expect("arrêter le daemon après la première validation");
    drop(daemon);
    let first = first.expect("valider le brouillon avec le catalogue local applicable");
    assert_eq!(first.validation_report_id, REPORT);
    assert_eq!(first.project_id, PROJECT);
    assert_eq!(first.draft_id, DRAFT);
    assert_eq!(first.draft_revision, Revision::new(1));
    assert_eq!(first.draft_digest, fixture.draft_digest);
    assert_eq!(first.status, WorkflowValidationStatus::Valid);
    assert_eq!(first.workflow_profile, Some(WorkflowValidationProfile::V1));
    assert_eq!(first.normalized_digest, Some(fixture.normalized_digest));
    let reference = first.catalogue_snapshot_ref;
    assert_eq!(
        reference,
        WorkflowCatalogueSnapshotRef {
            schema_version: 1,
            digest: Sha256Digest::from_bytes(&fixture.manifest),
        }
    );
    let check_config = store_config.clone();
    tokio::task::spawn_blocking(move || {
        assert_frozen_catalogue_manifest(check_config, reference, &fixture.manifest);
    })
    .await
    .expect("vérifier les trois pins exacts avant de reprendre le catalogue");

    let (daemon, mut client) = start_fixture_daemon(config.clone()).await;
    let second_id = Uuid::from_u128(0x6944);
    let second =
        validate_and_read_catalogue_report(&mut client, 0x6942, second_id, Some(reference)).await;
    drop(client);
    daemon
        .shutdown_graceful("F006 catalogue réutilisé")
        .await
        .expect("arrêter le daemon après la validation avec référence");
    drop(daemon);
    let second = second.expect("valider la même révision avec le catalogue conservé");
    assert_eq!(
        second,
        WorkflowValidationProjection {
            validation_report_id: second_id,
            ..first
        }
    );
    if check_revocation {
        assert_rejects_revoked_catalogue(config, store_config, second).await;
    }
}
