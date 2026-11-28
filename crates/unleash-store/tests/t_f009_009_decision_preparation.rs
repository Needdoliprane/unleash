// SPDX-License-Identifier: Apache-2.0
//! T-F009-009 : la transition en reprise lecture seule précède la préparation CAS.

use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread::{self, ThreadId};

use serde_json::{Value, json};
use unleash_domain::{
    ActorId, CommandId, DaemonMode, IdGeneratorPort, ProjectId, RequestId, Revision,
};
use unleash_protocol::{
    CommandEnvelope, ProtocolVersion, ReceiptState, discovery_query_result_ref,
};
use unleash_store::{
    AggregateKind, CommandMutation, CommitCommandRequest, CommitOutcome, StoreConfig, StoreError,
    UnleashStore,
};
use unleash_testkit::{DeterministicIdGenerator, local_test_dir};
use uuid::Uuid;

struct RecoveryOnDecisionId {
    ids: DeterministicIdGenerator,
    caller: ThreadId,
    transition: Mutex<Option<Weak<UnleashStore>>>,
}

impl IdGeneratorPort for RecoveryOnDecisionId {
    fn new_uuid(&self) -> Uuid {
        if thread::current().id() == self.caller {
            let target = self
                .transition
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(store) = target.and_then(|target| target.upgrade()) {
                let transition = store.enter_read_only_recovery();
                assert!(transition.is_ok(), "transition avant le pin {transition:?}");
            }
        }
        self.ids.new_uuid()
    }
}

#[test]
fn t_f009_009_refuses_decision_when_mode_changes_before_pin()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = local_test_dir("f009-decision-recovery-preparation")?;
    let ids = Arc::new(RecoveryOnDecisionId {
        ids: DeterministicIdGenerator::new(0xF009_0900),
        caller: thread::current().id(),
        transition: Mutex::new(None),
    });
    let mut config = StoreConfig::new(dir.path());
    config.id_generator = ids.clone();
    let store = Arc::new(UnleashStore::open(config)?);
    let actor = ActorId::new("fixture:f009-decision-recovery")?;
    store.register_principal("f009-recovery-user", "user", actor.as_str())?;
    let decision = observed_creation_decision(&store, &actor)?;
    assert_ne!(store.daemon_state()?.mode, DaemonMode::ReadOnlyRecovery);

    // Le premier UUID de la décision est demandé après son snapshot et avant le writer.
    *ids.transition
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(Arc::downgrade(&store));
    let command_id = decision.command_id;
    let outcome = store.record_discovery_decision(decision, actor);
    assert_eq!(store.daemon_state()?.mode, DaemonMode::ReadOnlyRecovery);
    assert!(
        matches!(&outcome, Err(StoreError::RecoveryInProgress(_))),
        "refus typé de reprise attendu, obtenu {outcome:?}"
    );
    let effects: (i64, i64, i64, i64, i64, i64) = store.read_snapshot(|db, _| {
        db.query_row(
            "SELECT
                (SELECT COUNT(*) FROM object_pins WHERE owner_kind='discovery_receipt'),
                (SELECT COUNT(*) FROM object_records),
                (SELECT COUNT(*) FROM discovery_receipts),
                (SELECT COUNT(*) FROM discovery_receipt_details),
                (SELECT COUNT(*) FROM command_receipts WHERE command_id=?1),
                (SELECT COUNT(*) FROM events WHERE event_type='DiscoveryReceiptRecorded')",
            [command_id.to_string()],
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
        )
        .map_err(StoreError::from_rusqlite)
    })?;
    assert_eq!(
        effects,
        (0, 0, 0, 0, 0, 0),
        "aucun pin, objet, reçu, détail, résultat de commande ni événement de décision"
    );
    Arc::into_inner(store)
        .ok_or("Store exclusif de la fixture")?
        .shutdown()?;
    Ok(())
}

fn observed_creation_decision(
    store: &UnleashStore,
    actor: &ActorId,
) -> Result<CommandEnvelope, Box<dyn std::error::Error>> {
    let authority_generation = store.active_authority_generation()?;
    let project = ProjectId::from_u128(0xf009_9010);
    let command = |id, aggregate_id, kind: &str, payload| -> Result<_, serde_json::Error> {
        Ok(CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(id),
            command_id: CommandId::from_u128(id),
            authority_generation,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id,
            expected_revision: Revision::INITIAL,
            command_type: kind.to_owned(),
            payload: serde_json::from_value(payload)?,
        })
    };
    commit_fixture_command(
        store,
        actor,
        command(
            0xf009_9020,
            project.as_uuid(),
            "CreateProject",
            json!({"name": "F009", "weight": 1}),
        )?,
        AggregateKind::Project,
        CommandMutation::CreateProject {
            project_id: project,
            name: "F009".to_owned(),
            weight: 1,
        },
        None,
    )?;
    let intent_id = Uuid::from_u128(0xf009_9031);
    let intent_payload = json!({
        "category": "technical_resource", "objective": "Documenter une procédure locale",
        "mission_id": null, "constraints": [], "deadline_at": null,
    });
    let intent = commit_fixture_command(
        store,
        actor,
        command(
            0xf009_9030,
            intent_id,
            "DeclareWorkIntent",
            intent_payload.clone(),
        )?,
        AggregateKind::DiscoveryIntent,
        CommandMutation::DeclareWorkIntent(Box::new(serde_json::from_value(intent_payload)?)),
        None,
    )?;
    let intent_revision = intent.receipt().new_revision;
    let query_id = Uuid::from_u128(0xf009_9041);
    let query_payload = project_registry_query(project, intent_id, intent_revision);
    let search = commit_fixture_command(
        store,
        actor,
        command(
            0xf009_9040,
            query_id,
            "DiscoverResources",
            query_payload.clone(),
        )?,
        AggregateKind::DiscoveryQuery,
        CommandMutation::DiscoverResources(Box::new(serde_json::from_value(query_payload)?)),
        Some(discovery_query_result_ref(query_id)),
    )?;
    let page = store.inspect_discovery_query_result(
        actor,
        search.receipt().command_id,
        query_id,
        project,
    )?;
    assert_eq!(page.value.get("results"), Some(&json!([])));
    let catalog_revision = page
        .value
        .get("catalog_revision")
        .and_then(Value::as_u64)
        .ok_or("révision de catalogue engagée")?;
    command(
        0xf009_9050,
        Uuid::from_u128(0xf009_9051),
        "RecordDiscoveryDecision",
        json!({
            "intent_id": intent_id, "intent_revision": intent_revision, "query_ids": [query_id],
            "purpose": "pre_creation", "decision": "create", "strategy": "new", "candidate_ids": [],
            "justification": "Le registre du projet a été visité et reste vide.",
            "target_resource_id": null, "target_version_ref": null, "supersedes_receipt_id": null,
            "creation_use_id": null, "expected_catalog_revision": catalog_revision,
        }),
    )
    .map_err(Into::into)
}

fn project_registry_query(project: ProjectId, intent_id: Uuid, intent_revision: Revision) -> Value {
    json!({
        "intent_id": intent_id, "intent_revision": intent_revision,
        "resource_kinds": ["technical_resource"], "query": "procédure locale documentée",
        "scope": {
            "project_id": project, "repo_ids": [], "source_binding_ids": [],
            "registry_scopes": ["project"],
        },
        "consumer_context_ref": null, "include_unmerged": false,
        "required_freshness": "current", "limit": 20,
    })
}

fn commit_fixture_command(
    store: &UnleashStore,
    actor: &ActorId,
    envelope: CommandEnvelope,
    target_aggregate: AggregateKind,
    mutation: CommandMutation,
    result_ref: Option<String>,
) -> Result<CommitOutcome, StoreError> {
    store.commit_command(CommitCommandRequest {
        actor_id: actor.clone(),
        envelope,
        target_aggregate,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref,
        retention_days_override: None,
        fence_assertion: None,
        mutation,
        events: Vec::new(),
        capacity_reservations: Vec::new(),
        budget_reservations: Vec::new(),
    })
}
