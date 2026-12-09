// SPDX-License-Identifier: Apache-2.0
//! IPC qualification of the first task's published context and assignment.

use std::{
    collections::BTreeMap,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_domain::{
    ActorId, AgentId, CommandId, InvocationId, MissionId, ProviderProbeId, RequestId,
    ReservationId, Revision, Sha256Digest,
};
use unleash_platform::{current_boot_identity, effective_uid};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, ProtocolVersion, QueryEnvelope, ReasonCode,
    ReceiptState, canonical_sha256,
};
use unleash_store::{
    AdmissionCommit, AdmissionUnit, CallerAuthority, InitialContextPlan, PreparedTaskAssignment,
    StoreConfig, StoreError, UnleashStore,
};
use uuid::Uuid;

use crate::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon, workflow_run};

const WORKER: AgentId = AgentId::from_u128(0x5980);
const MISSION: MissionId = MissionId::from_u128(0x5981);
const PROFILE: Uuid = Uuid::from_u128(0x5982);
const MANIFEST: Uuid = Uuid::from_u128(0x5983);

fn seed(data: &Path, local_check: bool) -> (CommandEnvelope, CallerAuthority) {
    let mut config = StoreConfig::new(data);
    config.owner_uid = effective_uid();
    current_boot_identity()
        .unwrap()
        .as_str()
        .clone_into(&mut config.boot_identity);
    let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
    let (fixture, mut command, caller) = if local_check {
        workflow_run::prepare_with_role(
            config,
            actor,
            unleash_domain::AgentLevel::N,
            |_, _, _| {},
            |role| {
                let Some(required) = role.pointer_mut("/scope_policy/worktree_required") else {
                    panic!("fixture must declare a worktree policy");
                };
                *required = json!(false);
            },
        )
    } else {
        workflow_run::prepare(config, actor, unleash_domain::AgentLevel::N, |_, _, _| {})
    };
    let definition: String = fixture
        .store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT content_hash FROM workflow_versions WHERE workflow_version_id=?1",
                [workflow_run::PUBLISHED],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    command.payload = serde_json::from_value(json!({
        "mission_id": MISSION, "source": {
            "kind":"workflow_version", "id":"workflow.merge-only", "version":1, "digest":definition
        },
        "purpose":"operational","selection_reason":"first assignment fixture",
    }))
    .unwrap();
    fixture.store.shutdown().unwrap();
    (command, caller)
}

fn command(
    base: &CommandEnvelope,
    id: u128,
    verb: &str,
    target: Uuid,
    revision: u64,
    payload: Value,
) -> CommandEnvelope {
    CommandEnvelope {
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        command_type: verb.to_owned(),
        aggregate_id: target,
        expected_revision: Revision::new(revision),
        payload: serde_json::from_value(payload).unwrap(),
        ..base.clone()
    }
}

async fn start(config: DaemonConfig) -> (DaemonHandle, UnleashClient) {
    let DaemonStartOutcome::Started(daemon) = UnleashDaemon::start(config).await.unwrap() else {
        panic!("isolated authority must start");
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

async fn prepare_task(client: &mut UnleashClient, create: &mut CommandEnvelope) {
    let mandate = client.send_command(&command(
        create, 0x5984, "AssignMission", MISSION.as_uuid(), 0,
        json!({"completion_policy":"mechanical","scopes":{"implementation":{"kind":"project","revision":1}}}),
    )).await.unwrap();
    let scope = mandate.result_ref.unwrap();
    create.payload.insert(
        "scope_ref".to_owned(),
        json!(scope.strip_prefix("mission-scope:").unwrap()),
    );
    client.send_command(create).await.unwrap();
    client
        .send_command(&command(
            create,
            0x5985,
            "StartRun",
            workflow_run::RUN.as_uuid(),
            1,
            json!({}),
        ))
        .await
        .unwrap();
}

async fn configure_profile(
    client: &mut UnleashClient,
    create: &CommandEnvelope,
    profile_id: Uuid,
    current: u64,
) {
    client.send_command(&command(create, profile_id.as_u128() + 0x10 + u128::from(current), "SetProviderProfile", profile_id, current, json!({
        "provider_kind":"lmstudio", "dialect":{"kind":"openai_chat_completions","version":1},
        "endpoint":"http://127.0.0.1:9/v1","model":format!("workflow-fixture-local-{}", current + 1),"locality":"local_only",
        "server_management":"user_managed","auth":{"kind":"none"},"pricing":{"kind":"none_local"},
        "limits":{"max_inflight":1,"connect_timeout_ms":2000,"queue_timeout_ms":1000,
            "load_timeout_ms":180_000,"first_token_timeout_ms":60000,"generation_timeout_ms":300_000},
        "declared_capabilities":["text"]
    }))).await.unwrap();
}

struct Route {
    _data: tempfile::TempDir,
    _rendezvous: tempfile::TempDir,
    config: DaemonConfig,
    daemon: DaemonHandle,
    client: UnleashClient,
    assign: CommandEnvelope,
    caller: CallerAuthority,
}

async fn route() -> Route {
    route_with_role(false).await
}

async fn route_with_role(local_check: bool) -> Route {
    route_with_role_and_cutpoints(local_check, None).await
}

async fn route_with_role_and_cutpoints(
    local_check: bool,
    cutpoints: Option<Arc<dyn unleash_store::CutpointObserver>>,
) -> Route {
    let data = unleash_testkit::local_test_dir("f003-bundle-data").unwrap();
    let rendezvous = unleash_testkit::local_test_dir("f003-bundle-rdv").unwrap();
    std::fs::set_permissions(rendezvous.path(), PermissionsExt::from_mode(0o700)).unwrap();
    let mut config = DaemonConfig {
        data_root: Some(data.path().to_owned()),
        rendezvous_dir: Some(rendezvous.path().to_owned()),
        ..DaemonConfig::default()
    };
    config.store_overrides.cutpoints = cutpoints;
    let seed_dir = data.path().to_owned();
    let (mut create, caller) = tokio::task::spawn_blocking(move || seed(&seed_dir, local_check))
        .await
        .unwrap();
    let (daemon, mut client) = start(config.clone()).await;
    prepare_task(&mut client, &mut create).await;
    configure_profile(&mut client, &create, PROFILE, 0).await;
    let (task, contract_version): (Uuid, String) = daemon
        .test_runtime_state()
        .store
        .read_snapshot(|db, _| {
            let (id, contract): (String, String) = db.query_row(
                "SELECT task_id,contract_version_id FROM tasks WHERE run_id=?1",
                [workflow_run::RUN.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            Ok((id.parse().unwrap(), contract))
        })
        .unwrap();
    assert_eq!(contract_version, "contract-v1");
    client
        .send_command(&command(
            &create,
            0x5987,
            "CreateAgent",
            WORKER.as_uuid(),
            0,
            json!({"mission_id":MISSION,"mission_revision":1,"task_id":task,"task_revision":1}),
        ))
        .await
        .unwrap();
    let assign = command(
        &create,
        0x5988,
        "AssignTask",
        task,
        1,
        json!({"agent_id":WORKER}),
    );
    Route {
        _data: data,
        _rendezvous: rendezvous,
        config,
        daemon,
        client,
        assign,
        caller,
    }
}

struct Facts {
    assignment: Uuid,
    session: String,
    step: String,
    role: String,
    contract: String,
    scope: String,
    workflow: String,
    trigger: Uuid,
}

fn facts(store: &UnleashStore, command: &CommandEnvelope) -> Facts {
    store
        .read_snapshot(|db, _| {
            let (assignment, session, step, role, contract, scope, workflow, trigger): (
            String,String,String,String,String,String,String,String,
        ) = db.query_row(
            "SELECT a.assignment_id,s.session_id,t.step_id,a.role_version_id,t.contract_version_id,
                    t.scope_id,r.workflow_version_id,e.event_id
               FROM tasks t JOIN workflow_runs r USING(run_id)
               JOIN mission_assignments a ON a.mission_id=t.mission_id AND a.agent_id=?2
               JOIN sessions s ON s.agent_id=a.agent_id
               JOIN events e ON e.aggregate_id=r.run_id AND e.event_type='NodeActivated'
                 AND json_extract(e.payload_json,'$.task_id')=t.task_id
              WHERE t.task_id=?1",
            rusqlite::params![command.aggregate_id.to_string(), WORKER.to_string()],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,
                      row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?)),
        )?;
            Ok(Facts {
                assignment: assignment.parse().unwrap(),
                session,
                step,
                role,
                contract,
                scope,
                workflow,
                trigger: trigger.parse().unwrap(),
            })
        })
        .unwrap()
}

fn publish_bundle(
    store: &UnleashStore,
    assign: CommandEnvelope,
    caller: CallerAuthority,
    available_profile: bool,
) -> Result<Sha256Digest, StoreError> {
    let facts = facts(store, &assign);
    let daemon = store.daemon_state()?;
    let (profile, policy) = workflow_run::workflow_task::fixture_model_policy(
        store,
        assign.project_id.unwrap(),
        PROFILE,
    );
    let profile_digest = profile.configuration_digest;
    let context = json!({
        "schema_version":1,"session_id":facts.session,"base_session_revision":0,
        "parent_manifest_id":null,"entries":[],"trigger_event_id":facts.trigger,
    });
    store.publish_initial_context(
        InitialContextPlan {
            manifest_id: MANIFEST,
            authority_generation: daemon.authority_generation,
            daemon_epoch: daemon.daemon_epoch,
        },
        &context,
        vec![],
    )?;
    let presented_digest = if available_profile {
        profile_digest
    } else {
        Sha256Digest::from_bytes(b"other fixture version")
    };
    let bundle = json!({
        "schema_version":1,"agent_id":WORKER,"session_id":facts.session,
        "trigger_event_id":facts.trigger,"mission_id":MISSION,"run_id":workflow_run::RUN,
        "task_id":assign.aggregate_id,"step_id":facts.step,"role_version_id":facts.role,
        "contract_version_ids":[facts.contract],"workflow_version_id":facts.workflow,
        "requested_model_profile_version_id":profile.profile_version_ref,
        "requested_model_profile_digest":presented_digest,
        "allowed_model_policy_hash":canonical_sha256(&policy)?,
        "limits":policy.get("limits").unwrap(),
        "role_model_policy":policy.get("role_model_policy").unwrap(),
        "effective_model_policy":policy,
        "scope_id":facts.scope,"scope_revision":1,"initial_context_manifest_id":MANIFEST,
    });
    store.publish_effective_task_bundle(
        assign,
        caller,
        PreparedTaskAssignment {
            daemon_epoch: daemon.daemon_epoch,
            assignment_id: facts.assignment,
            assignment_epoch: 1,
            assignment_revision: Revision::new(1),
            trigger_event_id: facts.trigger,
            effective_bundle_hash: canonical_sha256(&bundle)?,
            invocation_id: InvocationId::from_u128(0x5989),
        },
        &bundle,
    )
}

async fn publish(route: &Route, available_profile: bool) -> Result<Sha256Digest, StoreError> {
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let assign = route.assign.clone();
    let caller = route.caller.clone();
    tokio::task::spawn_blocking(move || publish_bundle(&store, assign, caller, available_profile))
        .await
        .unwrap()
}

async fn configured_profile_reference(
    client: &mut UnleashClient,
    command: &CommandEnvelope,
    profile_id: Uuid,
) -> Value {
    let result = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x59a5),
            query_type: "GetProviderProfile".to_owned(),
            project_id: command.project_id,
            payload: serde_json::from_value(json!({"profile_id":profile_id,"profile_version":1}))
                .unwrap(),
        })
        .await
        .unwrap()
        .result;
    assert_eq!(result.get("profile_id"), Some(&json!(profile_id)));
    assert_eq!(result.get("profile_version"), Some(&json!(1)));
    let digest = result.get("configuration_digest");
    json!({"profile_id":profile_id,"profile_version":1,"digest":digest})
}

// T-F012-002 — Un binding de configuration garde la référence exacte du profil.
#[expect(
    clippy::too_many_lines,
    reason = "One binding lifecycle through IPC and restart"
)]
#[tokio::test]
async fn persists_and_removes_a_versioned_skill_model_preference() {
    let mut route = route().await;
    let project = route.assign.project_id.unwrap();
    let scope = json!({"kind":"project","owner_id":project});
    let skill = json!({"skill_id":"skill.fixture","skill_version":1,"skill_scope":scope});
    let preferred = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    let read = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x59a0),
        query_type: "ReadSettings".to_owned(),
        project_id: Some(project),
        payload: serde_json::from_value(json!({"scope_kind":"project","scope_id":project}))
            .unwrap(),
    };
    let upsert = command(
        &route.assign,
        0x59a1,
        "SetSettings",
        project.as_uuid(),
        0,
        json!({"scope_kind":"project","scope_id":project,"patch":{
            "model_selection_binding":{
                "operation":"upsert","configuration_scope":scope,"skill_ref":skill,
                "preferred_profile_ref":preferred
            }
        }}),
    );
    let unrelated_project = Uuid::from_u128(0x59b0);
    for (id, path, value) in [
        (
            0x59b1,
            "/preferred_profile_ref/digest",
            json!(Sha256Digest::from_bytes(b"not the configured version")),
        ),
        (
            0x59b2,
            "/configuration_scope/owner_id",
            json!(unrelated_project),
        ),
        (
            0x59b3,
            "/skill_ref/skill_scope/owner_id",
            json!(unrelated_project),
        ),
        (0x59b4, "/skill_ref/skill_version", json!(2)),
    ] {
        let mut invalid = upsert.clone();
        invalid.command_id = CommandId::from_u128(id);
        *invalid.payload.get_mut("patch").unwrap()["model_selection_binding"]
            .pointer_mut(path)
            .unwrap() = value;
        assert!(
            matches!(
                route.client.send_command(&invalid).await,
                Err(ClientError::Remote(error))
                    if error.reason_code == Some(ReasonCode::ModelConfigurationConflict)
            ),
            "invalid reference at {path}"
        );
    }
    let settings = route.client.query(&read).await.unwrap().result;
    assert_eq!(settings.get("revision"), Some(&json!(0)));

    let receipt = route.client.send_command(&upsert).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    assert_eq!(receipt.new_revision, Revision::new(1));
    configure_profile(&mut route.client, &route.assign, PROFILE, 1).await;
    let settings = route.client.query(&read).await.unwrap().result;
    assert_eq!(settings.get("revision"), Some(&json!(1)));
    let [active] = settings
        .get("model_selection_bindings")
        .and_then(Value::as_array)
        .unwrap()
        .as_slice()
    else {
        panic!("expected one binding after upsert");
    };
    assert_eq!(active["configuration_scope"], scope);
    assert_eq!(active["skill_ref"], skill);
    assert_eq!(active["preferred_profile_ref"], preferred);
    assert_eq!(active["binding_version"], 1);
    assert_eq!(active["state"], "active");
    assert_eq!(active["command_receipt_id"], json!(receipt.receipt_id));
    assert_eq!(active["principal_id"], json!(route.caller.actor_id));
    let mut document = active.clone();
    let digest = document.as_object_mut().unwrap().remove("digest").unwrap();
    assert_eq!(digest, json!(canonical_sha256(&document).unwrap()));
    let expected_ref = format!(
        "model-selection-binding:{}:1:{}",
        active["binding_id"].as_str().unwrap(),
        digest.as_str().unwrap()
    );
    assert_eq!(receipt.result_ref.as_deref(), Some(expected_ref.as_str()));

    let mut remove = command(
        &route.assign,
        0x59a3,
        "SetSettings",
        project.as_uuid(),
        0,
        json!({"scope_kind":"project","scope_id":project,"patch":{
            "model_selection_binding":{
                "operation":"remove","configuration_scope":scope,"skill_ref":skill
            }
        }}),
    );
    assert!(matches!(
        route.client.send_command(&remove).await,
        Err(ClientError::Remote(error)) if error.code == ErrorCode::RevisionConflict
    ));
    remove.command_id = CommandId::from_u128(0x59a4);
    remove.expected_revision = Revision::new(1);
    let removal = route.client.send_command(&remove).await.unwrap();
    assert_eq!(removal.state, ReceiptState::Accepted);

    drop(route.client);
    route
        .daemon
        .shutdown_graceful("restart settings fixture")
        .await
        .unwrap();
    drop(route.daemon);
    let (daemon, mut client) = start(route.config).await;
    assert_eq!(client.send_command(&upsert).await.unwrap(), receipt);
    let settings = client.query(&read).await.unwrap().result;
    assert_eq!(settings.get("revision"), Some(&json!(2)));
    let [original, removed] = settings
        .get("model_selection_bindings")
        .and_then(Value::as_array)
        .unwrap()
        .as_slice()
    else {
        panic!("expected the original version and a tombstone");
    };
    assert_eq!(original, active);
    assert_eq!(removed["binding_id"], active["binding_id"]);
    assert_eq!(removed["binding_version"], 2);
    assert_eq!(removed["command_receipt_id"], json!(removal.receipt_id));
    assert_eq!(removed["state"], "removed");
    assert_eq!(removed["preferred_profile_ref"], Value::Null);
    drop(client);
    daemon
        .shutdown_graceful("finish settings fixture")
        .await
        .unwrap();
}

fn policy_publication_fixture(profile: &Value) -> Value {
    json!({
        "operation": "publish",
        "policy_id": "policy.fixture",
        "allowed_profiles": [profile],
        "allowed_capabilities": ["text"],
        "fallback_profiles": [],
        "limits": {
            "max_llm_calls": 1,
            "max_output_tokens": 128,
            "max_cost_microusd": 10000,
            "max_duration_seconds": 60
        }
    })
}

// T-F012-002 — Le vrai writer engage une première politique modèle et son reçu.
#[tokio::test]
async fn publishes_a_role_model_policy_through_settings() {
    let mut route = route().await;
    let project = route.assign.project_id.unwrap();
    let profile = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    let policy = policy_publication_fixture(&profile);
    let publish = command(
        &route.assign,
        0x59d0,
        "SetSettings",
        project.as_uuid(),
        0,
        json!({"scope_kind":"project","scope_id":project,"patch":{"model_policy_version":policy}}),
    );
    let read = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x59d1),
        query_type: "ReadSettings".to_owned(),
        project_id: Some(project),
        payload: serde_json::from_value(json!({"scope_kind":"project","scope_id":project}))
            .unwrap(),
    };
    let receipt = route.client.send_command(&publish).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    assert_eq!(receipt.new_revision, Revision::new(1));
    let published = route.client.query(&read).await.unwrap().result;
    assert_eq!(published.get("scope_kind"), Some(&json!("project")));
    assert_eq!(published.get("scope_id"), Some(&json!(project)));
    assert_eq!(published.get("revision"), Some(&json!(1)));
    let [version] = published
        .get("model_policy_versions")
        .and_then(Value::as_array)
        .unwrap()
        .as_slice()
    else {
        panic!("expected the single published policy version");
    };
    for field in [
        "policy_id",
        "allowed_profiles",
        "allowed_capabilities",
        "fallback_profiles",
        "limits",
    ] {
        assert_eq!(
            version.get(field),
            Some(policy.get(field).unwrap()),
            "{field}"
        );
    }
    assert_eq!(version.get("version"), Some(&json!(1)));
    assert_eq!(
        version.get("principal_id"),
        Some(&json!(route.caller.actor_id))
    );
    assert_eq!(
        version.get("command_receipt_id"),
        Some(&json!(receipt.receipt_id))
    );
    assert_role_policy_receipt_reference(version, &receipt);

    drop(route.client);
    route
        .daemon
        .shutdown_graceful("restart model policy fixture")
        .await
        .unwrap();
    drop(route.daemon);
    let (daemon, mut client) = start(route.config).await;
    let mut retry = publish.clone();
    retry.request_id = RequestId::from_u128(0x59d2);
    assert_eq!(client.send_command(&retry).await.unwrap(), receipt);
    let mut stale = publish;
    stale.request_id = RequestId::from_u128(0x59d3);
    stale.command_id = CommandId::from_u128(0x59d3);
    assert!(matches!(
        client.send_command(&stale).await,
        Err(ClientError::Remote(error)) if error.code == ErrorCode::RevisionConflict
    ));
    assert_eq!(client.query(&read).await.unwrap().result, published);
    drop(client);
    daemon
        .shutdown_graceful("finish model policy fixture")
        .await
        .unwrap();
}

fn assert_role_policy_receipt_reference(
    version: &Value,
    receipt: &unleash_protocol::CommandReceipt,
) {
    let digest: Sha256Digest = version
        .get("digest")
        .and_then(Value::as_str)
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(version.get("digest"), Some(&json!(digest)));
    let reference = format!("model-policy:policy.fixture:1:{digest}");
    assert_eq!(
        version.get("policy_version_ref").and_then(Value::as_str),
        Some(reference.as_str())
    );
    assert_eq!(version.get("revocation"), Some(&Value::Null));
    assert_eq!(receipt.result_ref.as_deref(), Some(reference.as_str()));
}

// T-F012-002 — Une politique et une préférence de skill s'engagent ou s'annulent ensemble.
#[tokio::test]
async fn publishes_policy_with_skill_preference_atomically() {
    let mut route = route().await;
    let project = route.assign.project_id.unwrap();
    let profile = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    let scope = json!({"kind":"project","owner_id":project});
    let skill = json!({"skill_id":"skill.fixture","skill_version":1,"skill_scope":scope});
    let mut policy = policy_publication_fixture(&profile);
    *policy.get_mut("fallback_profiles").unwrap() = json!([profile]);
    let combined = command(
        &route.assign,
        0x59d4,
        "SetSettings",
        project.as_uuid(),
        0,
        json!({"scope_kind":"project","scope_id":project,"patch":{
            "model_selection_binding":{
                "operation":"upsert","configuration_scope":scope,"skill_ref":skill,
                "preferred_profile_ref":profile
            },
            "model_policy_version":policy
        }}),
    );
    let read = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x59d5),
        query_type: "ReadSettings".to_owned(),
        project_id: Some(project),
        payload: serde_json::from_value(json!({"scope_kind":"project","scope_id":project}))
            .unwrap(),
    };
    let before = route.client.query(&read).await.unwrap();
    assert!(before.watermark.is_some());
    assert_eq!(before.result.get("revision"), Some(&json!(0)));
    assert_eq!(
        before.result.get("model_selection_bindings"),
        Some(&json!([]))
    );
    assert_eq!(before.result.get("model_policy_versions"), Some(&json!([])));

    let mut invalid = combined.clone();
    invalid.command_id = CommandId::from_u128(0x59d6);
    invalid.request_id = RequestId::from_u128(0x59d6);
    let patch = invalid.payload.get_mut("patch").unwrap();
    let policy = patch.get_mut("model_policy_version").unwrap();
    *policy.get_mut("allowed_profiles").unwrap() = json!([]);
    assert!(matches!(
        route.client.send_command(&invalid).await,
        Err(ClientError::Remote(error))
            if error.reason_code == Some(ReasonCode::ModelConfigurationConflict)
    ));
    let after = route.client.query(&read).await.unwrap();
    assert_eq!(after.result, before.result);
    assert_eq!(after.watermark, before.watermark);
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let actor = route.caller.actor_id.clone();
    let failed_command = invalid.command_id;
    let failed_receipt =
        tokio::task::spawn_blocking(move || store.inspect_command_receipt(&actor, failed_command))
            .await
            .unwrap();
    assert!(matches!(failed_receipt, Err(StoreError::NotFound(_))));

    let receipt = route.client.send_command(&combined).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    assert_eq!(receipt.new_revision, Revision::new(1));
    let committed = route.client.query(&read).await.unwrap();
    assert_ne!(committed.watermark, before.watermark);
    assert_combined_settings(&committed.result, &receipt, &skill, &profile);
    assert_eq!(route.client.send_command(&combined).await.unwrap(), receipt);
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("finish combined settings fixture")
        .await
        .unwrap();
}

fn assert_combined_settings(
    settings: &Value,
    receipt: &unleash_protocol::CommandReceipt,
    skill: &Value,
    profile: &Value,
) {
    assert_eq!(settings.get("revision"), Some(&json!(1)));
    let [binding] = settings
        .get("model_selection_bindings")
        .and_then(Value::as_array)
        .unwrap()
        .as_slice()
    else {
        panic!("expected exactly one committed skill preference");
    };
    let [published] = settings
        .get("model_policy_versions")
        .and_then(Value::as_array)
        .unwrap()
        .as_slice()
    else {
        panic!("expected exactly one committed policy version");
    };
    assert_eq!(binding.get("preferred_profile_ref"), Some(profile));
    assert_eq!(binding.get("skill_ref"), Some(skill));
    assert_eq!(binding.get("binding_version"), Some(&json!(1)));
    assert_eq!(binding.get("state"), Some(&json!("active")));
    assert_eq!(published.get("allowed_profiles"), Some(&json!([profile])));
    assert_eq!(published.get("fallback_profiles"), Some(&json!([profile])));
    assert_eq!(published.get("version"), Some(&json!(1)));
    assert_eq!(
        binding.get("command_receipt_id"),
        Some(&json!(receipt.receipt_id))
    );
    assert_eq!(
        published.get("command_receipt_id"),
        Some(&json!(receipt.receipt_id))
    );
    let binding_ref = format!(
        "model-selection-binding:{}:1:{}",
        binding.get("binding_id").and_then(Value::as_str).unwrap(),
        binding.get("digest").and_then(Value::as_str).unwrap()
    );
    assert_eq!(receipt.result_ref.as_deref(), Some(binding_ref.as_str()));
}

// T-F012-002 — Le niveau utilisateur peut choisir un profil utilisateur pour un skill de projet.
#[tokio::test]
async fn user_preferences_resolve_exact_skill_and_profile_namespaces_independently() {
    const USER_PROFILE: Uuid = Uuid::from_u128(0x59c0);

    let mut route = route().await;
    let mut user = route.assign.clone();
    user.project_id = None;
    configure_profile(&mut route.client, &user, USER_PROFILE, 0).await;
    let project_profile =
        configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    let user_profile = configured_profile_reference(&mut route.client, &user, USER_PROFILE).await;
    let read = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x59c1),
        query_type: "ReadSettings".to_owned(),
        project_id: None,
        payload: serde_json::from_value(json!({"scope_kind":"user","scope_id":"default"})).unwrap(),
    };
    let configure = |id, reference| {
        command(
            &user,
            id,
            "SetSettings",
            user.authority_generation.as_uuid(),
            0,
            json!({"scope_kind":"user","scope_id":"default","patch":{
                "model_selection_binding":{
                    "operation":"upsert",
                    "configuration_scope":{"kind":"global","owner_id":null},
                    "skill_ref":{"skill_id":"skill.fixture","skill_version":1,
                        "skill_scope":{"kind":"project","owner_id":route.assign.project_id}},
                    "preferred_profile_ref":reference
                }
            }}),
        )
    };
    let refused = configure(0x59c2, project_profile);
    assert!(matches!(
        route.client.send_command(&refused).await,
        Err(ClientError::Remote(error))
            if error.reason_code == Some(ReasonCode::ModelConfigurationConflict)
    ));
    let result = route.client.query(&read).await.unwrap().result;
    assert_eq!(result.get("revision"), Some(&json!(0)));
    let permitted = configure(0x59c3, user_profile.clone());
    let receipt = route.client.send_command(&permitted).await.unwrap();
    assert_eq!(receipt.new_revision, Revision::new(1));
    let result = route.client.query(&read).await.unwrap().result;
    let [binding] = result
        .get("model_selection_bindings")
        .and_then(Value::as_array)
        .unwrap()
        .as_slice()
    else {
        panic!("expected one binding after upsert");
    };
    assert_eq!(
        binding["configuration_scope"],
        json!({"kind":"global","owner_id":null})
    );
    assert_eq!(
        binding
            .pointer("/skill_ref/skill_scope/owner_id")
            .unwrap_or(&Value::Null),
        &json!(route.assign.project_id)
    );
    assert_eq!(binding["preferred_profile_ref"], user_profile);
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("finish user settings fixture")
        .await
        .unwrap();
}

// T-F003-002 — Bundle épinglé et mise en file. L'observation d'admission est synthétique.
#[tokio::test]
async fn queues_the_first_task_from_start_run_and_recovers_its_receipt() {
    let mut route = route().await;
    configure_assignment_policy(&mut route, None).await;
    let hash = publish(&route, true).await.unwrap();
    configure_profile(&mut route.client, &route.assign, PROFILE, 1).await;
    let receipt = route.client.send_command(&route.assign).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    let result = receipt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("invocation:")
        .unwrap();
    let query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x5990),
        query_type: "GetInvocation".to_owned(),
        project_id: route.assign.project_id,
        payload: serde_json::from_value(json!({"invocation_id":result})).unwrap(),
    };
    let queued = route.client.query(&query).await.unwrap().result;
    assert_eq!(queued.get("state"), Some(&json!("queued")));
    assert_eq!(queued.get("effective_bundle_hash"), Some(&json!(hash)));
    let first_epoch = route.daemon.daemon_epoch();
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("qualify assignment restart")
        .await
        .unwrap();
    drop(route.daemon);
    let (daemon, mut client) = start(route.config).await;
    assert!(daemon.daemon_epoch().as_u64() > first_epoch.as_u64());
    route.assign.request_id = RequestId::from_u128(0x5991);
    assert_eq!(client.send_command(&route.assign).await.unwrap(), receipt);
    assert_eq!(client.query(&query).await.unwrap().result, queued);
    let store = Arc::clone(&daemon.test_runtime_state().store);
    let invocation = result.to_owned();
    tokio::task::spawn_blocking(move || {
        assert_queue_and_profile(&store, &route.assign, &invocation);
    })
    .await
    .unwrap();
    drop(client);
    daemon
        .shutdown_graceful("finish first assignment fixture")
        .await
        .unwrap();
}

fn assert_queue_and_profile(store: &UnleashStore, command: &CommandEnvelope, invocation: &str) {
    use unleash_store::{AdmissionOutcome, AdmissionUnit};

    let profile = store
        .resolve_provider_profile_snapshot(PROFILE, 1)
        .unwrap()
        .value
        .unwrap();
    let latest = store
        .resolve_provider_profile_snapshot(PROFILE, 2)
        .unwrap()
        .value
        .unwrap();
    assert_ne!(profile.configuration_digest, latest.configuration_digest);
    let counts = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT (SELECT COUNT(*) FROM invocations WHERE task_id=?1 AND state='queued'),
                    (SELECT COUNT(*) FROM object_references WHERE owner_kind='invocation'
                       AND owner_id=?2 AND source_field='requested_model_profile_version_id'
                       AND object_hash=?3 AND state='live')",
                rusqlite::params![
                    command.aggregate_id.to_string(),
                    invocation,
                    profile.configuration_digest.to_string()
                ],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!(counts, (1, 1));

    let id: InvocationId = invocation.parse().unwrap();
    let pool = store.global_execution_pool_id().unwrap();
    let snapshot = store.execution_admission_snapshot(pool).unwrap();
    assert!(snapshot.queued.iter().any(|candidate| {
        candidate.unit == AdmissionUnit::Invocation(id) && candidate.eligibility_evidence.is_none()
    }));
    let (outcome, _) = crate::execution_scheduler::schedule_execution(
        store,
        pool,
        snapshot.token,
        crate::execution_scheduler::ExecutionSchedulingInputs::default(),
    )
    .unwrap();
    assert!(matches!(outcome, AdmissionOutcome::Unchanged));
    assert_eq!(
        store.execution_pool_state(pool).unwrap().current_occupation,
        0
    );
    reject_unattested_admission(store, pool, id);
}

// An eligibility observation alone cannot attest to the effects of the assignment.
fn reject_unattested_admission(
    store: &UnleashStore,
    pool: unleash_domain::PoolId,
    id: InvocationId,
) {
    use unleash_store::{
        AdmissionDecision, AdmissionEligibilityObservation, AdmissionUnit, AdmissionUrgency,
        PrepareObjectRequest, PublishObjectReferenceRequest, WriteCriticality,
    };
    const OBSERVER: &str = "start-assignment-fixture-observer";
    let unit = AdmissionUnit::Invocation(id);
    let evidence_id = Uuid::from_u128(0x5996);
    let owner = evidence_id.to_string();
    let bytes = br#"{"schema_version":1,"provenance":"start-assignment-fixture"}"#;
    let object_hash = Sha256Digest::from_bytes(bytes);
    store
        .execute_in_writer_tx(WriteCriticality::Normal, |tx, now| {
            tx.execute(
                "INSERT INTO principals(principal_id,principal_kind,actor_id,state,created_at_ms)
             VALUES(?1,'system',?1,'active',?2)",
                rusqlite::params![OBSERVER, now.as_i64()],
            )?;
            Ok(())
        })
        .unwrap();
    let object = store
        .prepare_object(PrepareObjectRequest {
            object_hash,
            byte_length: bytes.len().try_into().unwrap(),
            media_type: "application/json".to_owned(),
            owner_kind: "evidence".to_owned(),
            owner_id: owner.clone(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&object, bytes).unwrap();
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            pin_id: object.pin_id,
            object_hash,
            object_generation: object.object_generation,
            owner_kind: "evidence".to_owned(),
            owner_id: owner,
            source_field: "observation".to_owned(),
        })
        .unwrap();
    let source = store.execution_admission_snapshot(pool).unwrap();
    let candidate = source
        .queued
        .iter()
        .find(|candidate| candidate.unit == unit)
        .unwrap();
    store
        .record_admission_eligibility(AdmissionEligibilityObservation {
            evidence_id,
            observer_principal_id: OBSERVER.to_owned(),
            object_hash,
            unit,
            unit_revision: candidate.revision,
            source_revision: source.source_revision,
            authority_generation: source.authority_generation,
            daemon_epoch: source.daemon_epoch,
            valid_until: unleash_domain::TimestampMs::new(
                store.config().clock.now_ms().as_i64() + 60_000,
            ),
            urgency: AdmissionUrgency::Ordinary,
        })
        .unwrap();
    let observed = store.execution_admission_snapshot(pool).unwrap();
    let candidate = observed
        .queued
        .iter()
        .find(|item| item.unit == unit)
        .unwrap();
    assert_eq!(candidate.eligibility_evidence, Some(evidence_id));
    let project = candidate.project_id;
    let proposal = move || AdmissionDecision::Admit {
        unit,
        deficit_deltas: [(project, 0)].into(),
        consecutive_controls: 0,
        budgets: Vec::new(),
    };
    assert!(matches!(
        store.commit_execution_admission(pool, observed.token, move |_| Ok(proposal())),
        Err(StoreError::EvidenceUnavailable(_))
    ));
    assert!(matches!(
        store.commit_execution_admission_with_report(pool, observed.token, move |_| {
            Ok((proposal(), ()))
        }),
        Err(StoreError::EvidenceUnavailable(_))
    ));
    let mut inputs = crate::execution_scheduler::ExecutionSchedulingInputs::default();
    inputs.budgets.insert(unit, Vec::new());
    assert!(matches!(
        crate::execution_scheduler::schedule_execution(store, pool, observed.token, inputs,),
        Err(StoreError::EvidenceUnavailable(_))
    ));
    let after = store.execution_admission_snapshot(pool).unwrap();
    assert_eq!(after.token, observed.token);
    assert_eq!(after.pool.current_occupation, 0);
    assert!(after.active.is_empty());
}

// T-F003-002 — Refus d'une empreinte divergente pour le profil exact.
#[tokio::test]
async fn refuses_a_bundle_profile_digest_that_differs_from_its_configured_version() {
    let mut route = route().await;
    configure_assignment_policy(&mut route, None).await;
    let result = publish(&route, false).await;
    assert!(
        matches!(result, Err(StoreError::EvidenceUnavailable(message))
        if message == "configured task profile digest differs from its selected version")
    );
    let counts = route
        .daemon
        .test_runtime_state()
        .store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
        "SELECT (SELECT COUNT(*) FROM effective_bundles),(SELECT COUNT(*) FROM invocations)",
        [],|r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?))
    )?)
        })
        .unwrap();
    assert_eq!(counts, (0, 0));
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("finish rejected bundle fixture")
        .await
        .unwrap();
}

async fn queued_assignment_candidate(route: &Route, id: InvocationId) -> bool {
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    tokio::task::spawn_blocking(move || {
        use unleash_store::{AdmissionOutcome, AdmissionUnit};

        let pool = store.global_execution_pool_id().unwrap();
        let snapshot = store.execution_admission_snapshot(pool).unwrap();
        let candidate = snapshot
            .queued
            .iter()
            .any(|entry| entry.unit == AdmissionUnit::Invocation(id));
        let (outcome, _) = crate::execution_scheduler::schedule_execution(
            &store,
            pool,
            snapshot.token,
            crate::execution_scheduler::ExecutionSchedulingInputs::default(),
        )
        .unwrap();
        assert!(matches!(outcome, AdmissionOutcome::Unchanged));
        assert_eq!(
            store.execution_pool_state(pool).unwrap().current_occupation,
            0
        );
        candidate
    })
    .await
    .unwrap()
}

async fn configure_assignment_policy(route: &mut Route, limits: Option<Value>) {
    let project = route.assign.project_id.unwrap();
    let profile = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    let scope = json!({"kind":"project","owner_id":project});
    let mut policy = policy_publication_fixture(&profile);
    if let Some(limits) = limits {
        policy
            .as_object_mut()
            .unwrap()
            .insert("limits".to_owned(), limits);
    }
    let configure = command(
        &route.assign,
        0x5aa0,
        "SetSettings",
        project.as_uuid(),
        0,
        json!({"scope_kind":"project","scope_id":project,"patch":{
            "model_selection_binding":{
                "operation":"upsert",
                "configuration_scope":scope,
                "skill_ref":{"skill_id":"skill.fixture","skill_version":1,"skill_scope":scope},
                "preferred_profile_ref":profile
            },
            "model_policy_version":policy
        }}),
    );
    let publication = route.client.send_command(&configure).await.unwrap();
    assert_eq!(publication.state, ReceiptState::Accepted);
    assert_eq!(publication.new_revision, Revision::new(1));
}

async fn revoke_assignment_policy(route: &mut Route) {
    let project = route.assign.project_id.unwrap();
    let revoke = command(
        &route.assign,
        0x5aa3,
        "SetSettings",
        project.as_uuid(),
        1,
        json!({"scope_kind":"project","scope_id":project,"patch":{
            "model_policy_version":{"operation":"revoke","policy_id":"policy.fixture","version":1}
        }}),
    );
    let revocation = route.client.send_command(&revoke).await.unwrap();
    assert_eq!(revocation.state, ReceiptState::Accepted);
    assert_eq!(revocation.new_revision, Revision::new(2));
}

// T-F012-002 — Une version révoquée est exclue des candidats même après mise en file.
#[tokio::test]
async fn revoked_role_policy_version_excludes_its_queued_invocation() {
    let mut route = route().await;
    configure_assignment_policy(&mut route, None).await;
    let project = route.assign.project_id.unwrap();

    let receipt = route
        .client
        .send_command(&route.assign)
        .await
        .expect("AssignTask materializes the bundle from the pinned role");
    assert_eq!(receipt.state, ReceiptState::Accepted);
    let invocation = receipt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("invocation:")
        .unwrap();
    let id: InvocationId = invocation.parse().unwrap();
    let read = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x5aa2),
        query_type: "GetInvocation".to_owned(),
        project_id: Some(project),
        payload: serde_json::from_value(json!({"invocation_id":invocation})).unwrap(),
    };
    let before = route.client.query(&read).await.unwrap().result;
    assert_eq!(before.get("state"), Some(&json!("queued")));
    assert_eq!(before.get("attempts"), Some(&json!([])));
    assert!(
        queued_assignment_candidate(&route, id).await,
        "the active policy version is eligible for consideration"
    );

    revoke_assignment_policy(&mut route).await;
    assert!(
        !queued_assignment_candidate(&route, id).await,
        "the revoked version is excluded from the admission snapshot"
    );
    let after = route.client.query(&read).await.unwrap().result;
    assert_eq!(after.get("state"), Some(&json!("queued")));
    assert_eq!(after.get("attempts"), Some(&json!([])));
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("finish queued policy revocation fixture")
        .await
        .unwrap();
}

// T-F012-002 — La révocation empêche aussi une affectation préparée mais non engagée.
#[tokio::test]
async fn revoked_role_policy_rejects_a_prepared_assignment() {
    let mut route = route().await;
    configure_assignment_policy(&mut route, None).await;
    publish(&route, true).await.unwrap();
    revoke_assignment_policy(&mut route).await;

    assert!(matches!(
        route.client.send_command(&route.assign).await,
        Err(ClientError::Remote(error))
            if error.reason_code == Some(ReasonCode::ModelConfigurationConflict)
    ));
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let actor = route.caller.actor_id.clone();
    let assignment = route.assign.command_id;
    let counts = tokio::task::spawn_blocking(move || {
        let receipt = store.inspect_command_receipt(&actor, assignment);
        assert!(matches!(receipt, Err(StoreError::NotFound(_))));
        store
            .read_snapshot(|db, _| {
                Ok(db.query_row(
                    "SELECT (SELECT count(*) FROM invocations),
                            (SELECT count(*) FROM tasks WHERE state='ready' AND revision=1)",
                    [],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                )?)
            })
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(counts, (0, 1));
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("finish prepublished policy revocation fixture")
        .await
        .unwrap();
}

// T-F003-005 — L’affectation IPC produit l’attestation de son invocation exacte.
#[tokio::test]
async fn t_f003_005_assign_task_records_eligibility() {
    let mut route = route_with_role(true).await;
    let (receipt, invocation) = queue_zero_call_assignment(&mut route).await;
    let initial = wait_for_assignment_observation(&route.daemon, invocation).await;
    let first_evidence = assignment_evidence(&initial, invocation);
    assert_eq!(initial.pool.current_occupation, 0);

    drop(route.client);
    route
        .daemon
        .shutdown_graceful("recover assignment observation")
        .await
        .unwrap();
    drop(route.daemon);
    let (daemon, mut client) = start(route.config).await;
    route.assign.request_id = RequestId::from_u128(0x5aa4);
    assert_eq!(client.send_command(&route.assign).await.unwrap(), receipt);
    let recovered = wait_for_assignment_observation(&daemon, invocation).await;
    let new_evidence = assignment_evidence(&recovered, invocation);
    assert_ne!(new_evidence, first_evidence);
    assert!(recovered.daemon_epoch.as_u64() > initial.daemon_epoch.as_u64());
    assert_eq!(recovered.pool.current_occupation, 0);
    admit_attested_assignment(&daemon, recovered, invocation, new_evidence).await;
    drop(client);
    daemon
        .shutdown_graceful("finish admitted assignment fixture")
        .await
        .unwrap();
}

// T-F003-005 — Retiring a registry reference changes eligibility even at the same queue token.
#[tokio::test]
async fn t_f003_005_filters_assignment_after_retirement_of_its_skill() {
    use unleash_store::{AdmissionDecision, AdmissionOutcome, AdmissionUnit, WriteCriticality};

    let mut route = route_with_role(true).await;
    let (_, invocation) = queue_zero_call_assignment(&mut route).await;
    let before = wait_for_assignment_observation(&route.daemon, invocation).await;
    let evidence = assignment_evidence(&before, invocation);
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    tokio::task::spawn_blocking(move || {
        let pool = before.pool.pool_id;
        let unit = AdmissionUnit::Invocation(invocation);
        let decide = move |snapshot: &unleash_store::ExecutionAdmissionSnapshot| {
            let candidate = snapshot.queued.iter().find(|candidate| candidate.unit == unit).unwrap();
            Ok((AdmissionDecision::Wait, candidate.eligibility_evidence))
        };
        let (_, valid) = store.commit_execution_admission_with_report(pool, before.token, decide).unwrap();
        assert_eq!(valid, Some(evidence));
        let updated = store.execute_in_writer_tx(WriteCriticality::Normal, |tx, _| {
            Ok(tx.execute(
                "UPDATE object_references SET state='tombstone', tombstone_reason='fixture retirement'
                 WHERE owner_kind='registry_version' AND owner_id='skill-v1'
                   AND source_field='content_hash' AND state='live'",
                [],
            )?)
        }).unwrap();
        assert_eq!(updated, 1);
        let after = store.execution_admission_snapshot(pool).unwrap();
        assert_eq!(after.token, before.token);
        assert_eq!(assignment_evidence(&after, invocation), evidence);
        for _ in 0..2 {
            let (outcome, unavailable) =
                store.commit_execution_admission_with_report(pool, after.token, decide).unwrap();
            assert!(matches!(outcome, AdmissionOutcome::Unchanged));
            assert!(unavailable.is_none());
        }
        assert_eq!(store.execution_pool_state(pool).unwrap().current_occupation, 0);
    }).await.unwrap();
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("finish retired skill fixture")
        .await
        .unwrap();
}

async fn queue_zero_call_assignment(
    route: &mut Route,
) -> (unleash_protocol::CommandReceipt, InvocationId) {
    configure_assignment_policy(
        route,
        Some(json!({
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_duration_seconds": 60
        })),
    )
    .await;
    let receipt = route.client.send_command(&route.assign).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    let invocation: InvocationId = receipt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("invocation:")
        .unwrap()
        .parse()
        .unwrap();

    (receipt, invocation)
}

async fn wait_for_assignment_observation(
    daemon: &DaemonHandle,
    invocation: InvocationId,
) -> unleash_store::ExecutionAdmissionSnapshot {
    use std::time::{Duration, Instant};
    use unleash_store::AdmissionUnit;

    let store = Arc::clone(&daemon.test_runtime_state().store);
    tokio::task::spawn_blocking(move || {
        let pool = store.global_execution_pool_id().unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let snapshot = store.execution_admission_snapshot(pool).unwrap();
            let candidate = snapshot
                .queued
                .iter()
                .find(|item| item.unit == AdmissionUnit::Invocation(invocation));
            if candidate.is_some_and(|item| {
                item.eligibility_evidence.is_some() && item.eligibility_valid_until.is_some()
            }) {
                return snapshot;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "AssignTask yielded no eligibility observation for {invocation}: {candidate:?}"
            );
            std::thread::sleep(remaining.min(Duration::from_millis(20)));
        }
    })
    .await
    .unwrap()
}

fn assignment_evidence(
    snapshot: &unleash_store::ExecutionAdmissionSnapshot,
    invocation: InvocationId,
) -> Uuid {
    snapshot
        .queued
        .iter()
        .find(|candidate| candidate.unit == unleash_store::AdmissionUnit::Invocation(invocation))
        .and_then(|candidate| candidate.eligibility_evidence)
        .unwrap()
}

async fn admit_attested_assignment(
    daemon: &DaemonHandle,
    snapshot: unleash_store::ExecutionAdmissionSnapshot,
    invocation: InvocationId,
    evidence: Uuid,
) {
    use unleash_store::{AdmissionOutcome, AdmissionUnit};

    let store = Arc::clone(&daemon.test_runtime_state().store);
    tokio::task::spawn_blocking(move || {
        let hash = store
            .read_snapshot(|db, _| {
                Ok(db.query_row(
                    "SELECT object_hash FROM evidence WHERE evidence_id=?1",
                    [evidence.to_string()],
                    |row| row.get::<_, String>(0),
                )?)
            })
            .unwrap();
        let proof: Value = serde_json::from_slice(
            &store
                .read_verified_object_bytes(hash.parse().unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(proof.get("invocation_id"), Some(&json!(invocation)));
        assert_eq!(proof.get("billable_effects"), Some(&json!([])));
        assert!(
            proof
                .pointer("/effect_documents/skill")
                .is_some_and(Value::is_string)
        );

        let pool = snapshot.pool.pool_id;
        let unit = AdmissionUnit::Invocation(invocation);
        let mut inputs = crate::execution_scheduler::ExecutionSchedulingInputs::default();
        inputs.budgets.insert(unit, Vec::new());
        let (outcome, _) =
            crate::execution_scheduler::schedule_execution(&store, pool, snapshot.token, inputs)
                .unwrap();
        assert!(matches!(outcome, AdmissionOutcome::Admitted(ref commit)
            if commit.unit == unit && commit.attempt_id.is_some()));
        let after = store.execution_admission_snapshot(pool).unwrap();
        assert_eq!(after.pool.current_occupation, 1);
        let [candidate] = after.active.as_slice() else {
            panic!("expected one active invocation");
        };
        assert_eq!(candidate.unit, unit);
    })
    .await
    .unwrap();
}

// ---- Réveil automatique du tour (REQ-AGENT-005) ----

/// Attente d'un démarrage : l'observation de l'affectation (3 s), puis le lancement du worker.
const WORKER_START_DEADLINE: Duration = Duration::from_secs(10);

async fn blocking<T: Send + 'static>(task: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(task).await.unwrap()
}

fn packaged_worker() -> std::path::PathBuf {
    let executable =
        std::path::PathBuf::from(std::env::var_os("UNLEASH_TEST_AGENT_WORKER_BIN").unwrap());
    assert!(executable.is_absolute() && executable.is_file());
    executable
}

/// État durable d'une invocation et de son worker, lu par le port lecteur du Store.
#[derive(Debug, PartialEq, Eq)]
struct WorkerStart {
    state: String,
    attempts: Vec<String>,
    events: Vec<String>,
    evidence_producer: Option<String>,
    reservations: Vec<String>,
    started: Option<(u32, String, String)>,
}

fn worker_start(store: &UnleashStore, invocation: InvocationId) -> WorkerStart {
    let key = invocation.to_string();
    store
        .read_snapshot(|db, _| {
            let state: String = db.query_row(
                "SELECT state FROM invocations WHERE invocation_id=?1",
                [&key],
                |row| row.get(0),
            )?;
            let attempts = db
                .prepare("SELECT state FROM invocation_attempts WHERE invocation_id=?1 ORDER BY ordinal")?
                .query_map([&key], |row| row.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
            let events = db
                .prepare("SELECT event_type FROM events WHERE aggregate_type='invocation' AND aggregate_id=?1 ORDER BY sequence")?
                .query_map([&key], |row| row.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
            let evidence_producer: Option<String> = db
                .query_row(
                    "SELECT p.principal_id FROM events e
                     JOIN evidence v ON v.evidence_id=json_extract(e.payload_json,'$.eligibility_evidence_id')
                     JOIN principals p ON p.principal_id=v.producer_id
                     WHERE e.aggregate_type='invocation' AND e.aggregate_id=?1 AND e.event_type='InvocationAdmitted'",
                    [&key],
                    |row| row.get(0),
                )
                .ok();
            let reservations = db
                .prepare("SELECT c.state FROM execution_reservation_owners o JOIN capacity_reservations c ON c.reservation_id=o.reservation_id WHERE o.invocation_id=?1 ORDER BY c.reservation_id")?
                .query_map([&key], |row| row.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
            let started = db
                .query_row(
                    "SELECT json_extract(payload_json,'$.process_identity.pid'),
                            json_extract(payload_json,'$.process_identity.boot_identity'),
                            json_extract(payload_json,'$.process_identity.start_identity')
                     FROM events WHERE aggregate_type='invocation' AND aggregate_id=?1 AND event_type='InvocationStarted'",
                    [&key],
                    |row| Ok((row.get::<_, i64>(0)?, row.get(1)?, row.get(2)?)),
                )
                .ok()
                .map(|(pid, boot, start): (i64, String, String)| {
                    (u32::try_from(pid).unwrap(), boot, start)
                });
            Ok(WorkerStart {
                state,
                attempts,
                events,
                evidence_producer,
                reservations,
                started,
            })
        })
        .unwrap()
}

async fn read_start(daemon: &DaemonHandle, invocation: InvocationId) -> WorkerStart {
    let store = Arc::clone(&daemon.test_runtime_state().store);
    blocking(move || worker_start(&store, invocation)).await
}

async fn wait_for_worker_start(daemon: &DaemonHandle, invocation: InvocationId) -> WorkerStart {
    let store = Arc::clone(&daemon.test_runtime_state().store);
    blocking(move || {
        let deadline = Instant::now() + WORKER_START_DEADLINE;
        loop {
            let start = worker_start(&store, invocation);
            if start.state == "running" {
                return start;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "le daemon n'a pas démarré le worker de {invocation}: {start:?}"
            );
            std::thread::sleep(remaining.min(Duration::from_millis(20)));
        }
    })
    .await
}

/// Occupation, unités actives et unités en file du pool.
fn pool_view(store: &UnleashStore) -> (i64, usize, usize) {
    let pool = store.global_execution_pool_id().unwrap();
    let snapshot = store.execution_admission_snapshot(pool).unwrap();
    (
        snapshot.pool.current_occupation,
        snapshot.active.len(),
        snapshot.queued.len(),
    )
}

/// Vue du pool, l'invocation attendue devant être active.
fn started_pool(store: &UnleashStore, invocation: InvocationId) -> (i64, usize, usize) {
    use unleash_store::AdmissionUnit;

    let pool = store.global_execution_pool_id().unwrap();
    assert!(
        store
            .execution_admission_snapshot(pool)
            .unwrap()
            .active
            .iter()
            .any(|active| active.unit == AdmissionUnit::Invocation(invocation))
    );
    pool_view(store)
}

fn assert_worker_started(started: &WorkerStart) {
    assert_eq!(started.state, "running");
    assert_eq!(started.attempts, ["running"]);
    assert_eq!(
        started.events,
        [
            "InvocationQueued",
            "InvocationAdmitted",
            "InvocationWorkerLaunchPrepared",
            "InvocationStarted"
        ]
    );
    assert_eq!(
        started.evidence_producer.as_deref(),
        Some("system:invocation-eligibility")
    );
    assert_eq!(started.reservations, ["held"]);
}

fn assert_live_worker(start: &WorkerStart) -> unleash_platform::OsProcessIdentity {
    use unleash_platform::{
        ProcessVerification, inspect_process_identity, verify_process_identity,
    };

    let (pid, boot, start_identity) = start.started.clone().unwrap();
    let identity = inspect_process_identity(pid).unwrap();
    assert_eq!(identity.pid, pid);
    assert_eq!(identity.owner_uid, effective_uid());
    assert_eq!(identity.boot_identity.as_str(), boot);
    assert_eq!(identity.start_identity.as_str(), start_identity);
    assert_eq!(
        verify_process_identity(&identity).unwrap(),
        ProcessVerification::Match
    );
    identity
}

/// Await la fin de tout tour automatique déclenché par `trigger`, puis le repos du tour :
/// aucun réveil tardif (observateur d'affectation, publication) ne reste à porter.
///
/// Chaque réveil accepté porte exactement un tour : la lecture compare les réveils
/// envoyés aux tours achevés, puis confirme deux fois ce repos après avoir rendu la
/// main aux tâches déjà prêtes.
async fn settle_scheduler(daemon: &DaemonHandle, trigger: impl std::future::Future<Output = ()>) {
    trigger.await;
    let state = daemon.test_runtime_state();
    let deadline = tokio::time::Instant::now() + WORKER_START_DEADLINE;
    let mut quiet = 0_u8;
    while quiet < 2 {
        let (sent, mut done) = state.scheduler_progress();
        if *done.borrow_and_update() < sent {
            tokio::time::timeout_at(deadline, done.wait_for(|finished| *finished >= sent))
                .await
                .unwrap()
                .unwrap();
            quiet = 0;
            continue;
        }
        tokio::task::yield_now().await;
        // Silence volontaire de 50 ms, exigé deux fois : il laisse passer un réveil tardif déjà
        // engagé (suite de l'observateur d'affectation, publication) que les compteurs n'ont pas
        // encore vu. Faux vert possible seulement : un réveil arrivant plus de ~100 ms après le
        // dernier tour compté, sous forte charge ; il ne peut que faire raté un rouge, jamais
        // valider un démarrage attendu.
        blocking(|| std::thread::sleep(Duration::from_millis(50))).await;
        quiet += 1;
    }
}

async fn settled_start(daemon: &DaemonHandle, invocation: InvocationId) -> WorkerStart {
    let state = daemon.test_runtime_state();
    settle_scheduler(daemon, async move { state.wake_scheduler() }).await;
    read_start(daemon, invocation).await
}

/// Un réveil de plus ne change rien à l'état durable d'une invocation déjà lancée.
async fn assert_unchanged_after_wake(
    daemon: &DaemonHandle,
    invocation: InvocationId,
    started: &WorkerStart,
) {
    assert_eq!(&settled_start(daemon, invocation).await, started);
}

async fn stop_reaping(daemon: &DaemonHandle, identity: unleash_platform::OsProcessIdentity) {
    use unleash_domain::StopOutcome;
    use unleash_platform::ProcessVerification;

    let report = daemon
        .shutdown_graceful("finish automatic wake fixture")
        .await
        .unwrap();
    assert_eq!(report.outcome, StopOutcome::Complete);
    assert_eq!(
        unleash_platform::verify_process_identity(&identity).unwrap(),
        ProcessVerification::Exited
    );
}

async fn socket_invocation(route: &mut Route, invocation: InvocationId) -> Value {
    route
        .client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x5ab1),
            query_type: "GetInvocation".to_owned(),
            project_id: route.assign.project_id,
            payload: serde_json::from_value(json!({"invocation_id":invocation})).unwrap(),
        })
        .await
        .unwrap()
        .result
}

// T-F003-005 / AC-F003-005 / REQ-AGENT-005 — Après `AssignTask` et son observation, le daemon
// déclenche lui-même le tour qui prépare les comptes du candidat exact et lance son worker.
#[tokio::test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
async fn t_f003_005_assign_task_wakes_the_daemon_turn_and_starts_the_worker_once() {
    let mut route = route_with_role(true).await;
    assert!(route.daemon.select_packaged_worker(packaged_worker()));
    // Aucun tour n'est demandé par le test : le daemon observe, décide, réserve et lance.
    let (receipt, invocation) = queue_zero_call_assignment(&mut route).await;
    assert_eq!(receipt.state, ReceiptState::Accepted);
    let started = wait_for_worker_start(&route.daemon, invocation).await;
    assert_worker_started(&started);
    let identity = assert_live_worker(&started);
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let (pool, budgets) = blocking(move || {
        // Comptes du candidat exact : politique à zéro appel, aucune réservation budgétaire.
        let budgets: i64 = store
            .read_snapshot(|db, _| {
                Ok(
                    db.query_row("SELECT count(*) FROM budget_reservations", [], |row| {
                        row.get(0)
                    })?,
                )
            })
            .unwrap();
        (started_pool(&store, invocation), budgets)
    })
    .await;
    assert_eq!(pool, (1, 1, 0));
    assert_eq!(budgets, 0);
    let observed = socket_invocation(&mut route, invocation).await;
    assert_eq!(observed.get("state"), Some(&json!("running")));
    let attempts = observed.get("attempts").and_then(Value::as_array).unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(
        attempts.first().unwrap().get("state"),
        Some(&json!("running"))
    );
    // Un réveil de plus ne démarre pas un second worker pour la même invocation.
    assert_unchanged_after_wake(&route.daemon, invocation, &started).await;
    drop(route.client);
    stop_reaping(&route.daemon, identity).await;
}

struct PendingAssignment {
    evidence: Uuid,
    epoch: u64,
}

/// Sans worker sélectionné, l'affectation est attestée et demeure en file.
async fn pending_assignment(route: &mut Route) -> (PendingAssignment, InvocationId) {
    let (_, invocation) = queue_zero_call_assignment(route).await;
    let observed = wait_for_assignment_observation(&route.daemon, invocation).await;
    assert_eq!(observed.pool.current_occupation, 0);
    (
        PendingAssignment {
            evidence: assignment_evidence(&observed, invocation),
            epoch: observed.daemon_epoch.as_u64(),
        },
        invocation,
    )
}

struct ResumedAdmission {
    evidence: String,
    epoch_of_evidence: Option<String>,
    pool: (i64, usize, usize),
}

/// Attestation utilisée par le bail de l'invocation et état du pool après son démarrage.
fn resumed_admission(store: &UnleashStore, invocation: InvocationId) -> ResumedAdmission {
    let (evidence, binding): (String, String) = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT v.evidence_id,v.snapshot_ref FROM events e
                 JOIN evidence v ON v.evidence_id=json_extract(e.payload_json,'$.eligibility_evidence_id')
                 WHERE e.aggregate_type='invocation' AND e.aggregate_id=?1 AND e.event_type='InvocationAdmitted'",
                [invocation.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .unwrap();
    // Liaison `execution-eligibility:v1:<genre>:<identité>:<révision>:<lignée>:<époque>:<source>`.
    let mut binding = binding.rsplit(':');
    let _source = binding.next();
    ResumedAdmission {
        evidence,
        epoch_of_evidence: binding.next().map(str::to_owned),
        pool: started_pool(store, invocation),
    }
}

// T-F003-005 / AC-F003-005 / REQ-AGENT-005 — Après redémarrage, le passage en `ready` du
// daemon reprend un candidat en attente et admissible, puis le traite une seule fois.
#[tokio::test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
async fn t_f003_005_daemon_ready_resumes_a_pending_assignment_once() {
    let mut route = route_with_role(true).await;
    let (pending, invocation) = pending_assignment(&mut route).await;
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("pending assignment before restart")
        .await
        .unwrap();
    drop(route.daemon);

    // La reprise s'achève sous barrière : le worker est sélectionné pendant `recovering`.
    let gate = crate::recovery::RecoveryGate::new();
    let config = DaemonConfig {
        recovery_gate: Some(Arc::clone(&gate)),
        ..route.config.clone()
    };
    let DaemonStartOutcome::Started(daemon) = UnleashDaemon::start(config).await.unwrap() else {
        panic!("isolated authority must restart");
    };
    gate.wait_until_entered().await;
    assert!(daemon.select_packaged_worker(packaged_worker()));
    let waiting = read_start(&daemon, invocation).await;
    assert_eq!(waiting.state, "queued");
    assert!(waiting.attempts.is_empty());
    assert_eq!(waiting.events, ["InvocationQueued"]);

    // Aucune commande n'accompagne la fin de la reprise : `ready` suffit.
    gate.release();
    daemon.wait_ready().await.unwrap();
    let started = wait_for_worker_start(&daemon, invocation).await;
    assert_worker_started(&started);
    let identity = assert_live_worker(&started);
    let resumed = {
        let store = Arc::clone(&daemon.test_runtime_state().store);
        blocking(move || resumed_admission(&store, invocation)).await
    };
    assert_ne!(resumed.evidence, pending.evidence.to_string());
    assert_eq!(
        resumed.epoch_of_evidence,
        Some(daemon.daemon_epoch().as_u64().to_string()),
        "l'attestation du bail appartient à l'époque de la reprise"
    );
    assert!(daemon.daemon_epoch().as_u64() > pending.epoch);
    assert_eq!(resumed.pool, (1, 1, 0));
    // Un réveil de plus après la reprise ne crée ni tentative ni démarrage.
    assert_unchanged_after_wake(&daemon, invocation, &started).await;
    stop_reaping(&daemon, identity).await;
}

/// Une place active occupée par une unité synthétique du banc.
#[derive(Clone)]
struct OccupiedSeat {
    unit: AdmissionUnit,
    commit: AdmissionCommit,
}

/// Observe des unités synthétiques par l'observateur du banc, sans appel de modèle.
fn observe_units(store: &UnleashStore, object: Sha256Digest, units: &[AdmissionUnit]) {
    use crate::admission_fixture::{POOL, next_evidence, probe_bench};
    use unleash_domain::{AdmissionClass, TimestampMs};
    use unleash_store::{AdmissionEligibilityObservation, AdmissionUrgency};

    fn generation_probe(unit: AdmissionUnit) -> Option<ProviderProbeId> {
        match unit {
            AdmissionUnit::Probe(id)
                if probe_bench::PROBE_NUMBERS.contains(&id.as_uuid().as_u128()) =>
            {
                Some(id)
            }
            _ => None,
        }
    }
    // Un probe de génération reçoit son placement, et son attestation, au rafraîchissement :
    // il est servi avant la lecture des sources des autres unités.
    for candidate in store.execution_admission_snapshot(POOL).unwrap().queued {
        if units.contains(&candidate.unit)
            && let Some(probe) = generation_probe(candidate.unit)
        {
            probe_bench::refresh_admission_probe(store, probe);
        }
    }
    let snapshot = store.execution_admission_snapshot(POOL).unwrap();
    for candidate in snapshot.queued.iter().filter(|candidate| {
        units.contains(&candidate.unit) && generation_probe(candidate.unit).is_none()
    }) {
        store
            .record_admission_eligibility(AdmissionEligibilityObservation {
                evidence_id: next_evidence(),
                observer_principal_id: "admission-bench".to_owned(),
                object_hash: object,
                unit: candidate.unit,
                unit_revision: candidate.revision,
                urgency: if candidate.class == AdmissionClass::Control {
                    AdmissionUrgency::UrgentControl
                } else {
                    AdmissionUrgency::Ordinary
                },
                source_revision: snapshot.source_revision,
                authority_generation: snapshot.authority_generation,
                daemon_epoch: snapshot.daemon_epoch,
                valid_until: TimestampMs::new(i64::MAX),
            })
            .unwrap();
    }
}

/// Admet une unité observée par un tour explicite : l'exécuteur de sa famille.
fn admit_unit(store: &UnleashStore, unit: AdmissionUnit) -> AdmissionCommit {
    use crate::admission_fixture::POOL;
    use unleash_domain::AdmissionClass;
    use unleash_store::{AdmissionDecision, AdmissionOutcome};

    let snapshot = store.execution_admission_snapshot(POOL).unwrap();
    let candidate = snapshot
        .queued
        .iter()
        .find(|candidate| candidate.unit == unit)
        .unwrap();
    let control = candidate.class == AdmissionClass::Control;
    let proposal = AdmissionDecision::Admit {
        unit,
        deficit_deltas: [(candidate.project_id, 0)].into(),
        consecutive_controls: if control {
            snapshot.consecutive_controls.saturating_add(1)
        } else {
            0
        },
        budgets: Vec::new(),
    };
    match store
        .commit_execution_admission(POOL, snapshot.token, move |_| Ok(proposal))
        .unwrap()
    {
        AdmissionOutcome::Admitted(commit) => {
            assert_eq!(commit.unit, unit);
            *commit
        }
        AdmissionOutcome::Unchanged => panic!("expected the admission of {unit:?}"),
    }
}

/// Occupation du pool et nombre d'unités en file.
fn pool_counts(store: &UnleashStore) -> (i64, usize) {
    use crate::admission_fixture::POOL;

    let occupation = store.execution_pool_state(POOL).unwrap().current_occupation;
    let queued = store
        .execution_admission_snapshot(POOL)
        .unwrap()
        .queued
        .len();
    (occupation, queued)
}

fn unit_state(store: &UnleashStore, unit: AdmissionUnit) -> String {
    let (table, key) = match unit {
        AdmissionUnit::Invocation(_) => ("invocations", "invocation_id"),
        AdmissionUnit::Replay(_) => ("replay_workers", "replay_worker_id"),
        AdmissionUnit::Probe(_) => ("provider_probes", "probe_id"),
    };
    store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                &format!("SELECT state FROM {table} WHERE {key}=?1"),
                [unit.id().to_string()],
                |row| row.get(0),
            )?)
        })
        .unwrap()
}

/// Occupe les cinq places : deux invocations, deux workers de replay et une sonde.
fn occupy(store: &UnleashStore) -> (BTreeMap<AdmissionUnit, AdmissionCommit>, Sha256Digest) {
    use crate::admission_fixture::{POOL, seed, unit};

    let object = seed(store, false);
    let holders = [unit(1), unit(2), unit(3), unit(4), unit(5)];
    // Chaque engagement fait avancer l'horloge des sources : on réobserve avant chaque admission.
    let seats = holders
        .iter()
        .map(|holder| {
            observe_units(store, object, &holders);
            (*holder, admit_unit(store, *holder))
        })
        .collect();
    assert_eq!(
        store.execution_pool_state(POOL).unwrap().current_occupation,
        5
    );
    (seats, object)
}

/// Rend une place : l'exécuteur persiste sa frontière sûre, puis le daemon termine le
/// checkpoint et publie la place rendue.
async fn release_seat(daemon: &DaemonHandle, seat: &OccupiedSeat, object: &Sha256Digest) {
    use unleash_domain::WaitReason;

    let store = Arc::clone(&daemon.test_runtime_state().store);
    let checkpointed = seat.clone();
    let digest = *object;
    let reservation = blocking(move || checkpointed_seat(&store, &checkpointed, digest)).await;
    daemon
        .complete_execution_checkpoint(reservation, WaitReason::WaitingChildren)
        .await
        .unwrap();
}

/// L'exécuteur passe en exécution : l'unité et sa tentative sont `running` à la révision suivante.
fn running_at_boundary(store: &UnleashStore, seat: &OccupiedSeat) -> Revision {
    use unleash_store::WriteCriticality;

    let unit = seat.unit;
    let commit = seat.commit.clone();
    let (table, key) = match unit {
        AdmissionUnit::Invocation(_) => ("invocations", "invocation_id"),
        AdmissionUnit::Replay(_) => ("replay_workers", "replay_worker_id"),
        AdmissionUnit::Probe(_) => ("provider_probes", "probe_id"),
    };
    let attempt = commit.attempt_id;
    let current = i64::try_from(commit.revision.as_u64()).unwrap();
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            assert_eq!(
                tx.execute(
                    &format!(
                        "UPDATE {table} SET state='running',revision=revision+1
                         WHERE {key}=?1 AND revision=?2"
                    ),
                    rusqlite::params![unit.id().to_string(), current]
                )?,
                1
            );
            if let Some(attempt) = attempt {
                assert_eq!(
                    tx.execute(
                        "UPDATE invocation_attempts SET state='running' WHERE attempt_id=?1",
                        [attempt.to_string()]
                    )?,
                    1
                );
            }
            Ok(())
        })
        .unwrap();
    commit.revision.next()
}

/// L'exécuteur atteint une frontière sûre : quatre preuves distinctes et un checkpoint persisté.
fn checkpointed_seat(
    store: &UnleashStore,
    seat: &OccupiedSeat,
    object: Sha256Digest,
) -> ReservationId {
    use crate::admission_fixture::next_evidence;
    use unleash_store::{ExecutionCheckpointObservation, WriteCriticality};

    let unit = seat.unit;
    let commit = seat.commit.clone();
    let revision = running_at_boundary(store, seat);
    let daemon_row = store.daemon_state().unwrap();
    let observation = ExecutionCheckpointObservation {
        reservation_id: commit.reservation_id,
        unit,
        unit_revision: revision,
        lease_id: commit.lease.lease_id,
        authority_generation: daemon_row.authority_generation,
        daemon_epoch: daemon_row.daemon_epoch,
        fence: commit.lease.fence,
        boot_identity: daemon_row.boot_identity.clone(),
        checkpoint_published: next_evidence(),
        local_model_quiescent: next_evidence(),
        continuation_neutralized: next_evidence(),
        resources_disposed: next_evidence(),
    };
    let insert = observation.clone();
    let proofs = [
        ("checkpoint-published", insert.checkpoint_published),
        ("local-model-quiescent", insert.local_model_quiescent),
        ("continuation-neutralized", insert.continuation_neutralized),
        ("resources-disposed", insert.resources_disposed),
    ];
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            for (role, id) in proofs {
                tx.execute(
                    "INSERT INTO evidence(evidence_id,kind,snapshot_ref,object_hash,producer_id,observed_at_ms,schema_version,availability)
                     VALUES(?1,'observation',?2,?3,'admission-bench',?4,1,'available')",
                    rusqlite::params![
                        id.to_string(),
                        insert.evidence_binding(role),
                        object.to_string(),
                        now.as_i64()
                    ],
                )?;
            }
            Ok(())
        })
        .unwrap();
    store.record_execution_checkpoint(observation).unwrap();
    commit.reservation_id
}

/// Occupation maximale sur chaque préfixe du journal : une admission prend une place,
/// un checkpoint terminé la rend.
fn peak_occupation(store: &UnleashStore) -> i64 {
    store
        .read_snapshot(|db, _| {
            let mut statement = db.prepare(
                "SELECT event_type FROM events WHERE event_type IN
                 ('InvocationAdmitted','ReplayWorkerAdmitted','ProviderProbeAdmitted',
                  'InvocationCheckpointed','ReplayWorkerCheckpointed','ProviderProbeCheckpointed')
                 ORDER BY sequence",
            )?;
            let mut occupied = 0_i64;
            let mut peak = 0_i64;
            for event in statement.query_map([], |row| row.get::<_, String>(0))? {
                let event = event?;
                if event.ends_with("Admitted") {
                    occupied += 1;
                } else {
                    occupied -= 1;
                }
                assert!(occupied <= 5, "sixième place avant {event}");
                peak = peak.max(occupied);
            }
            Ok(peak)
        })
        .unwrap()
}

/// État de l'unité rendue et de sa réservation.
fn released_state(store: &UnleashStore, seat: &OccupiedSeat) -> (String, String) {
    let unit = seat.unit;
    let reservation = seat.commit.reservation_id;
    store
        .read_snapshot(|db, _| {
            let (table, key) = match unit {
                AdmissionUnit::Invocation(_) => ("invocations", "invocation_id"),
                AdmissionUnit::Replay(_) => ("replay_workers", "replay_worker_id"),
                AdmissionUnit::Probe(_) => ("provider_probes", "probe_id"),
            };
            let state: String = db.query_row(
                &format!("SELECT state FROM {table} WHERE {key}=?1"),
                [unit.id().to_string()],
                |row| row.get(0),
            )?;
            let reservation: String = db.query_row(
                "SELECT state FROM capacity_reservations WHERE reservation_id=?1",
                [reservation.to_string()],
                |row| row.get(0),
            )?;
            Ok((state, reservation))
        })
        .unwrap()
}

// T-F003-004 T-F003-005 / AC-F003-004 AC-F003-005 / REQ-AGENT-004 REQ-AGENT-005 — La
// libération d'une place déclenche le tour suivant : le candidat suivant démarre, une
// seule fois, sans sixième place.
async fn released_seat_wakes_the_next_candidate_once(seat: AdmissionUnit) {
    let mut route = route_with_role(true).await;
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let (seats, object) = {
        let store = Arc::clone(&store);
        blocking(move || occupy(&store)).await
    };
    let released = OccupiedSeat {
        unit: seat,
        commit: seats.get(&seat).unwrap().clone(),
    };
    let other_unit = *seats.keys().find(|unit| **unit != seat).unwrap();
    let other = OccupiedSeat {
        unit: other_unit,
        commit: seats.get(&other_unit).unwrap().clone(),
    };
    assert!(route.daemon.select_packaged_worker(packaged_worker()));
    let (_, invocation) = queue_zero_call_assignment(&mut route).await;

    // Pool plein : le candidat suivant est attesté, il attend une place.
    wait_for_assignment_observation(&route.daemon, invocation).await;
    let waiting = settled_start(&route.daemon, invocation).await;
    assert_eq!(waiting.state, "queued");
    assert!(waiting.attempts.is_empty());
    assert_eq!(waiting.events, ["InvocationQueued"]);
    assert_eq!(
        blocking({
            let store = Arc::clone(&store);
            move || pool_view(&store)
        })
        .await,
        (5, 5, 4)
    );

    // La place rendue déclenche le tour : le candidat suivant démarre.
    release_seat(&route.daemon, &released, &object).await;
    let started = wait_for_worker_start(&route.daemon, invocation).await;
    assert_worker_started(&started);
    let identity = assert_live_worker(&started);
    let expected = if matches!(seat, AdmissionUnit::Probe(_)) {
        "ended"
    } else {
        "waiting_durable"
    };
    let released_view = released.clone();
    let after = blocking(move || {
        (
            peak_occupation(&store),
            started_pool(&store, invocation),
            released_state(&store, &released_view),
        )
    })
    .await;
    assert_eq!(
        after,
        (5, (5, 5, 3), (expected.to_owned(), "released".to_owned()))
    );

    // Une seconde place rendue et un réveil de plus ne redémarrent pas le candidat lancé.
    release_seat(&route.daemon, &other, &object).await;
    assert_unchanged_after_wake(&route.daemon, invocation, &started).await;
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let final_state = blocking(move || {
        let pool = store.global_execution_pool_id().unwrap();
        (
            peak_occupation(&store),
            store.execution_pool_state(pool).unwrap().current_occupation,
        )
    })
    .await;
    assert_eq!(final_state, (5, 4));
    drop(route.client);
    stop_reaping(&route.daemon, identity).await;
}

#[tokio::test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
async fn t_f003_005_released_invocation_seat_wakes_the_next_candidate_once() {
    released_seat_wakes_the_next_candidate_once(crate::admission_fixture::unit(1)).await;
}

#[tokio::test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
async fn t_f003_005_released_replay_worker_seat_wakes_the_next_candidate_once() {
    released_seat_wakes_the_next_candidate_once(crate::admission_fixture::unit(3)).await;
}

#[tokio::test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
async fn t_f003_005_released_provider_probe_seat_wakes_the_next_candidate_once() {
    released_seat_wakes_the_next_candidate_once(crate::admission_fixture::unit(5)).await;
}

async fn counts(daemon: &DaemonHandle) -> (i64, usize) {
    let store = Arc::clone(&daemon.test_runtime_state().store);
    blocking(move || pool_counts(&store)).await
}

async fn state_of(daemon: &DaemonHandle, unit: AdmissionUnit) -> String {
    let store = Arc::clone(&daemon.test_runtime_state().store);
    blocking(move || unit_state(&store, unit)).await
}

/// L'exécuteur d'une famille atteste ses unités : chaque engagement ayant fait avancer
/// l'horloge des sources, l'observation se refait à l'instant du tour qui la consomme.
async fn observe_for_executor(
    daemon: &DaemonHandle,
    object: Sha256Digest,
    units: &[AdmissionUnit],
) {
    let units = units.to_vec();
    let store = Arc::clone(&daemon.test_runtime_state().store);
    blocking(move || observe_units(&store, object, &units)).await;
}

async fn admit_for_executor(daemon: &DaemonHandle, unit: AdmissionUnit) {
    let store = Arc::clone(&daemon.test_runtime_state().store);
    blocking(move || admit_unit(&store, unit)).await;
}

// T-F003-005 / AC-F003-005 / REQ-AGENT-005 — Le tour automatique garde le rang du pool : il
// s'efface devant un contrôle admissible qu'il ne lance pas, puis sert l'affectation de
// travail dès que l'exécuteur des contrôles a fait avancer ce contrôle.
#[tokio::test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
async fn t_f003_005_automatic_turn_yields_to_an_eligible_control() {
    use crate::admission_fixture::{seed, unit};

    let mut route = route_with_role(true).await;
    let control = unit(7);
    let (_, invocation) = queue_zero_call_assignment(&mut route).await;
    wait_for_assignment_observation(&route.daemon, invocation).await;
    // Le contrôle arrive après l'affectation : seul son rang de classe le fait passer avant.
    let object = {
        let store = Arc::clone(&route.daemon.test_runtime_state().store);
        blocking(move || seed(&store, true)).await
    };
    observe_for_executor(&route.daemon, object, &[control]).await;
    assert!(route.daemon.select_packaged_worker(packaged_worker()));
    let waiting = settled_start(&route.daemon, invocation).await;
    assert_eq!(waiting.state, "queued");
    assert!(waiting.attempts.is_empty());
    assert_eq!(counts(&route.daemon).await, (0, 10));
    assert_eq!(state_of(&route.daemon, control).await, "queued");

    // L'exécuteur des contrôles sert le contrôle ; au réveil suivant, le travail démarre.
    admit_for_executor(&route.daemon, control).await;
    let started = settled_start(&route.daemon, invocation).await;
    assert_worker_started(&started);
    let identity = assert_live_worker(&started);
    assert_eq!(counts(&route.daemon).await, (2, 8));
    drop(route.client);
    stop_reaping(&route.daemon, identity).await;
}

// T-F003-005 / AC-F003-005 / REQ-AGENT-005 — Une unité plus ancienne sans attestation ne
// retient pas l'affectation admissible : le tour automatique la laisse en file.
#[tokio::test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
async fn t_f003_005_automatic_turn_skips_older_units_without_evidence() {
    use crate::admission_fixture::seed;

    let mut route = route_with_role(true).await;
    {
        let store = Arc::clone(&route.daemon.test_runtime_state().store);
        blocking(move || seed(&store, false)).await;
    }
    assert!(route.daemon.select_packaged_worker(packaged_worker()));
    let (_, invocation) = queue_zero_call_assignment(&mut route).await;
    let started = wait_for_worker_start(&route.daemon, invocation).await;
    assert_worker_started(&started);
    let identity = assert_live_worker(&started);
    assert_eq!(counts(&route.daemon).await, (1, 8));
    drop(route.client);
    stop_reaping(&route.daemon, identity).await;
}

// T-F003-003 T-F003-005 / AC-F003-003 AC-F003-005 / REQ-AGENT-003 REQ-AGENT-005 — En réserve
// dure, le tour automatique ne prend jamais la place gardée pour le contrôle ; la place du
// travail rendue, l'affectation démarre et la réserve demeure libre.
#[tokio::test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
async fn t_f003_005_automatic_turn_never_takes_the_hard_control_reserve() {
    use crate::admission_fixture::{POOL, seed, unit};
    use unleash_store::{ControlReserveMode, ExecutionPoolParams};

    let mut route = route_with_role(true).await;
    let worker = unit(1);
    let (seat, object) = {
        let store = Arc::clone(&route.daemon.test_runtime_state().store);
        blocking(move || {
            let object = seed(&store, false);
            store
                .configure_execution_pool(ExecutionPoolParams {
                    pool_id: POOL,
                    requested_limit: 2,
                    control_reserve_mode: ControlReserveMode::Hard,
                    ..ExecutionPoolParams::default()
                })
                .unwrap();
            observe_units(&store, object, &[worker]);
            (admit_unit(&store, worker), object)
        })
        .await
    };
    let held = OccupiedSeat {
        unit: worker,
        commit: seat,
    };
    assert!(route.daemon.select_packaged_worker(packaged_worker()));
    let (_, invocation) = queue_zero_call_assignment(&mut route).await;
    wait_for_assignment_observation(&route.daemon, invocation).await;
    let waiting = settled_start(&route.daemon, invocation).await;
    assert_eq!(waiting.state, "queued");
    assert!(waiting.attempts.is_empty());
    assert_eq!(counts(&route.daemon).await, (1, 8));

    release_seat(&route.daemon, &held, &object).await;
    let started = wait_for_worker_start(&route.daemon, invocation).await;
    assert_worker_started(&started);
    let identity = assert_live_worker(&started);
    assert_eq!(counts(&route.daemon).await, (1, 7));
    drop(route.client);
    stop_reaping(&route.daemon, identity).await;
}

// T-F003-005 / AC-F003-005 / REQ-AGENT-005 — Après deux admissions de contrôle consécutives
// alors qu'un travail admissible attend, le tour automatique rend son tour au travail, même
// si un troisième contrôle attend encore.
#[tokio::test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
async fn t_f003_005_automatic_turn_gives_work_its_turn_after_the_control_burst() {
    use crate::admission_fixture::{OTHER_PROJECT, seed, seed_invocation, unit};
    use unleash_store::WriteCriticality;

    let mut route = route_with_role(true).await;
    let [first, second, third] = [unit(7), unit(20), unit(21)];
    let object = {
        let store = Arc::clone(&route.daemon.test_runtime_state().store);
        blocking(move || {
            let object = seed(&store, true);
            let daemon = store.daemon_state().unwrap();
            store
                .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
                    for n in [20_u128, 21] {
                        seed_invocation(tx, n, OTHER_PROJECT, true, object, &daemon, now)?;
                    }
                    Ok(())
                })
                .unwrap();
            object
        })
        .await
    };
    let (_, invocation) = queue_zero_call_assignment(&mut route).await;
    wait_for_assignment_observation(&route.daemon, invocation).await;
    observe_for_executor(&route.daemon, object, &[first, second, third]).await;
    assert!(route.daemon.select_packaged_worker(packaged_worker()));
    assert_eq!(
        settled_start(&route.daemon, invocation).await.state,
        "queued"
    );

    // Deux contrôles servis par leur exécuteur : le travail attend toujours.
    admit_for_executor(&route.daemon, first).await;
    observe_for_executor(&route.daemon, object, &[second, third]).await;
    assert_eq!(
        settled_start(&route.daemon, invocation).await.state,
        "queued"
    );
    admit_for_executor(&route.daemon, second).await;
    observe_for_executor(&route.daemon, object, &[third]).await;
    // Limite de rafale atteinte : le travail passe avant le troisième contrôle.
    let started = settled_start(&route.daemon, invocation).await;
    assert_worker_started(&started);
    let identity = assert_live_worker(&started);
    assert_eq!(state_of(&route.daemon, third).await, "queued");
    assert_eq!(counts(&route.daemon).await, (3, 9));
    drop(route.client);
    stop_reaping(&route.daemon, identity).await;
}

// T-F003-005 / AC-F003-005 / REQ-AGENT-005 — Un worker empaqueté présent mais non exécutable
// n'est jamais engagé : l'affectation attestée reste en file, sans tentative ni place tenue.
#[tokio::test]
async fn t_f003_005_unusable_packaged_worker_refuses_admission_before_engagement() {
    let mut route = route_with_role(true).await;
    let directory = unleash_testkit::local_test_dir("f003-unusable-worker").unwrap();
    let unusable = directory.path().join("unleash-agent-worker");
    std::fs::write(&unusable, b"present but not executable").unwrap();
    std::fs::set_permissions(&unusable, std::fs::Permissions::from_mode(0o600)).unwrap();
    let (_, invocation) = queue_zero_call_assignment(&mut route).await;
    wait_for_assignment_observation(&route.daemon, invocation).await;
    assert!(route.daemon.select_packaged_worker(unusable));
    let waiting = settled_start(&route.daemon, invocation).await;
    assert_eq!(waiting.state, "queued");
    assert!(waiting.attempts.is_empty());
    assert!(waiting.reservations.is_empty());
    assert_eq!(counts(&route.daemon).await.0, 0);
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("finish unusable worker fixture")
        .await
        .unwrap();
}

// T-F003-005 / AC-F003-005 / REQ-AGENT-005 — Un réveil n'est jamais une autorisation : politique
// révoquée après l'attestation, le tour réveillé par la sélection ne démarre rien.
#[tokio::test]
async fn t_f003_005_revoked_policy_never_starts_on_wake() {
    let mut route = route_with_role(true).await;
    let (_, invocation) = queue_zero_call_assignment(&mut route).await;
    wait_for_assignment_observation(&route.daemon, invocation).await;
    revoke_assignment_policy(&mut route).await;
    // L'exécutable de test tient lieu de worker lançable : seul le refus du writer est regardé.
    assert!(
        route
            .daemon
            .select_packaged_worker(std::env::current_exe().unwrap())
    );
    let waiting = settled_start(&route.daemon, invocation).await;
    assert_eq!(waiting.state, "queued");
    assert!(waiting.attempts.is_empty());
    assert!(waiting.reservations.is_empty());
    assert_eq!(counts(&route.daemon).await.0, 0);
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("finish revoked policy wake fixture")
        .await
        .unwrap();
}

/// Réveille puis attend la fin du tour, sans silence : pour la mesure du coût d'un tour.
async fn timed_turn(daemon: &DaemonHandle) -> Duration {
    let state = daemon.test_runtime_state();
    let started = Instant::now();
    state.wake_scheduler();
    let (sent, mut done) = state.scheduler_progress();
    tokio::time::timeout(
        WORKER_START_DEADLINE,
        done.wait_for(|finished| *finished >= sent),
    )
    .await
    .unwrap()
    .unwrap();
    started.elapsed()
}

// Mesure (REQ-AGENT-005) : coût d'un tour sans candidat admissible. Les durées sont imprimées
// pour la remise ; les assertions ne bornent que la bonne exécution, jamais un seuil de performance.
#[tokio::test]
async fn measure_cost_of_an_automatic_turn() {
    use std::io::Write;

    fn median(samples: &mut [Duration]) -> Duration {
        samples.sort();
        samples.get(samples.len() / 2).copied().unwrap()
    }
    let executable = std::env::current_exe().unwrap();

    // Tour sans affectation en file : lectures seules, aucune transaction du writer.
    let route = route().await;
    assert!(route.daemon.select_packaged_worker(executable.clone()));
    let mut empty = Vec::new();
    for _ in 0..20 {
        empty.push(timed_turn(&route.daemon).await);
    }
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("measure empty turn")
        .await
        .unwrap();

    // Tour avec une affectation en file non admissible (politique révoquée) : une observation
    // d'éligibilité, puis la conclusion du writer, transaction sans admission.
    let mut route = route_with_role(true).await;
    let (_, invocation) = queue_zero_call_assignment(&mut route).await;
    wait_for_assignment_observation(&route.daemon, invocation).await;
    revoke_assignment_policy(&mut route).await;
    assert!(route.daemon.select_packaged_worker(executable));
    let mut one = Vec::new();
    for _ in 0..20 {
        one.push(timed_turn(&route.daemon).await);
    }
    assert_eq!(read_start(&route.daemon, invocation).await.state, "queued");
    // Terme dominant d'une file de N affectations sans attestation : 50 puis 500 observations.
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let observations = tokio::task::spawn_blocking(move || {
        [50_usize, 500].map(|count| {
            let started = Instant::now();
            for _ in 0..count {
                assert!(
                    store
                        .observe_invocation_admission_eligibility(invocation)
                        .unwrap()
                        .is_none()
                );
            }
            started.elapsed()
        })
    })
    .await
    .unwrap();
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("measure one candidate turn")
        .await
        .unwrap();

    let empty_median = median(&mut empty);
    let one_median = median(&mut one);
    let [fifty, five_hundred] = observations;
    let _ = writeln!(
        std::io::stdout().lock(),
        "MESURE tour_sans_candidat min={:?} mediane={empty_median:?} | tour_1_non_admissible min={:?} mediane={one_median:?} | observations_50={fifty:?} observations_500={five_hundred:?}",
        empty.first().unwrap(),
        one.first().unwrap()
    );
}

#[derive(Default)]
struct CoalescedObservationFault {
    /// 0 = désarmé, 1 = attend le commit `AssignTask`, 2 = piège le 1er pin d'observation, 3 = fait.
    phase: std::sync::atomic::AtomicU8,
    observation_prep_hits: std::sync::atomic::AtomicUsize,
    gate: std::sync::Mutex<(bool, bool)>,
    cv: std::sync::Condvar,
}

impl CoalescedObservationFault {
    fn arm_after_next_commit(&self) {
        self.phase.store(1, std::sync::atomic::Ordering::Release);
    }

    fn wait_entered(&self) {
        let guard = self
            .gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (guard, timeout) = self
            .cv
            .wait_timeout_while(guard, Duration::from_secs(5), |state| !state.0)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            !timeout.timed_out() && guard.0,
            "first observation attempt never reached C10aAfterPrepPin"
        );
    }

    fn release(&self) {
        let mut guard = self
            .gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.1 = true;
        drop(guard);
        self.cv.notify_all();
    }

    fn observation_prep_hits(&self) -> usize {
        self.observation_prep_hits
            .load(std::sync::atomic::Ordering::Acquire)
    }
}

impl unleash_store::CutpointObserver for CoalescedObservationFault {
    fn hit(&self, cutpoint: unleash_store::StoreCutpoint) -> Result<(), StoreError> {
        use std::sync::atomic::Ordering;
        use unleash_store::StoreCutpoint;

        match cutpoint {
            StoreCutpoint::C2AfterCommandCommit => {
                let _ = self
                    .phase
                    .compare_exchange(1, 2, Ordering::AcqRel, Ordering::Acquire);
                Ok(())
            }
            StoreCutpoint::C10aAfterPrepPin => {
                if self.phase.load(Ordering::Acquire) >= 2 {
                    self.observation_prep_hits.fetch_add(1, Ordering::AcqRel);
                }
                if self
                    .phase
                    .compare_exchange(2, 3, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    let mut guard = self
                        .gate
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.0 = true;
                    self.cv.notify_all();
                    let (_guard, timeout) = self
                        .cv
                        .wait_timeout_while(guard, Duration::from_secs(5), |state| !state.1)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    assert!(
                        !timeout.timed_out(),
                        "coalesced observation barrier was not released in time"
                    );
                    return Err(StoreError::StorageBusy(
                        "simulated transient busy during coalesced observation".to_owned(),
                    ));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

#[derive(Default)]
struct OneShotPrepPinBusy {
    /// 0 = désarmé, 1 = échoue une fois sur `C10aAfterPrepPin`, 2 = échec consommé.
    state: std::sync::atomic::AtomicU8,
    prep_hits: std::sync::atomic::AtomicUsize,
}

impl OneShotPrepPinBusy {
    fn arm(&self) {
        self.state.store(1, std::sync::atomic::Ordering::Release);
    }

    fn prep_hits(&self) -> usize {
        self.prep_hits.load(std::sync::atomic::Ordering::Acquire)
    }
}

impl unleash_store::CutpointObserver for OneShotPrepPinBusy {
    fn hit(&self, cutpoint: unleash_store::StoreCutpoint) -> Result<(), StoreError> {
        use std::sync::atomic::Ordering;
        use unleash_store::StoreCutpoint;

        if cutpoint == StoreCutpoint::C10aAfterPrepPin && self.state.load(Ordering::Acquire) >= 1 {
            self.prep_hits.fetch_add(1, Ordering::AcqRel);
            if self
                .state
                .compare_exchange(1, 2, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Err(StoreError::StorageBusy(
                    "simulated transient scheduler observation busy".to_owned(),
                ));
            }
        }
        Ok(())
    }
}

// T-F003-005 / AC-F003-005 / REQ-AGENT-005 — Un rejeu coalescé d'affectation pendant un échec
// transitoire de l'observateur réarme automatiquement une nouvelle observation au lieu de laisser
// l'invocation silencieusement bloquée sans attestation.
#[tokio::test]
async fn t_f003_005_coalesced_assignment_observation_retries_after_transient_failure() {
    let fault = Arc::new(CoalescedObservationFault::default());
    let mut route = route_with_role_and_cutpoints(
        true,
        Some(Arc::clone(&fault) as Arc<dyn unleash_store::CutpointObserver>),
    )
    .await;
    configure_assignment_policy(
        &mut route,
        Some(json!({
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_duration_seconds": 60
        })),
    )
    .await;
    fault.arm_after_next_commit();
    let receipt = route.client.send_command(&route.assign).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    let invocation: InvocationId = receipt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("invocation:")
        .unwrap()
        .parse()
        .unwrap();

    // L'essai initial est figé dans l'observation ; un rejeu coalescé arrive pendant la garde.
    let wait_fault = Arc::clone(&fault);
    blocking(move || wait_fault.wait_entered()).await;
    assert!(
        route
            .daemon
            .test_runtime_state()
            .broker_activity
            .assignment_observation_pending(invocation),
        "first observation must still own the assignment slot before coalesced replay"
    );
    let replay = route.client.send_command(&route.assign).await.unwrap();
    assert_eq!(replay.state, ReceiptState::Accepted);
    assert_eq!(replay.result_ref, receipt.result_ref);

    // Erreur transitoire au relâchement : la reprise coalescée publie l'attestation sans aide.
    fault.release();
    let snapshot = wait_for_assignment_observation(&route.daemon, invocation).await;
    assert!(
        fault.observation_prep_hits() >= 2,
        "coalesced transient failure must trigger at least one automatic retry"
    );
    assert!(!assignment_evidence(&snapshot, invocation).is_nil());
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("finish coalesced observation retry fixture")
        .await
        .unwrap();
}

// T-F003-005 / AC-F003-005 / REQ-AGENT-005 — Après redémarrage du daemon puis interruption de la
// boucle de réveil, la boucle redémarre proprement et ré-observe malgré un échec transitoire.
#[tokio::test]
async fn t_f003_005_scheduler_loop_restarts_cleanly_after_interruption_and_transient_error() {
    let mut route = route_with_role(true).await;
    let (pending, invocation) = pending_assignment(&mut route).await;
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("restart before scheduler interruption fixture")
        .await
        .unwrap();
    drop(route.daemon);

    let fault = Arc::new(OneShotPrepPinBusy::default());
    let mut config = route.config.clone();
    config.store_overrides.cutpoints =
        Some(Arc::clone(&fault) as Arc<dyn unleash_store::CutpointObserver>);
    let DaemonStartOutcome::Started(daemon) = UnleashDaemon::start(config).await.unwrap() else {
        panic!("restarted authority must start");
    };
    daemon.wait_ready().await.unwrap();
    assert!(daemon.daemon_epoch().as_u64() > pending.epoch);

    // Le pool est plein afin que le tour automatique ne tente jamais de lancer `current_exe`.
    let store = Arc::clone(&daemon.test_runtime_state().store);
    blocking(move || {
        let _ = occupy(&store);
    })
    .await;

    let directory = unleash_testkit::local_test_dir("f003-restart-unusable-worker").unwrap();
    let unusable = directory.path().join("unleash-agent-worker");
    std::fs::write(&unusable, b"not executable").unwrap();
    std::fs::set_permissions(&unusable, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(daemon.select_packaged_worker(unusable));
    settle_scheduler(&daemon, async {}).await;

    let state = daemon.test_runtime_state();
    assert!(state.scheduler_loop_active());
    assert!(state.interrupt_scheduler_loop());
    tokio::task::yield_now().await;
    assert!(!state.scheduler_loop_active());

    // Panne transitoire unique au redémarrage de la boucle : le réarmement borné ré-observe seul.
    fault.arm();
    let executable = std::env::current_exe().unwrap();
    assert!(daemon.select_packaged_worker(executable));
    let observed = wait_for_assignment_observation(&daemon, invocation).await;
    settle_scheduler(&daemon, async {}).await;
    assert!(state.scheduler_loop_active());
    assert!(
        fault.prep_hits() >= 2,
        "restarted scheduler loop must automatically retry after transient observation failure"
    );
    assert_ne!(assignment_evidence(&observed, invocation), pending.evidence);
    assert_eq!(observed.daemon_epoch, daemon.daemon_epoch());
    let (sent, done) = state.scheduler_progress();
    assert_eq!(*done.borrow(), sent);
    drop((done, state));
    let waiting = read_start(&daemon, invocation).await;
    assert_eq!(waiting.state, "queued");
    assert!(waiting.attempts.is_empty());
    assert_eq!(counts(&daemon).await.0, 5);
    daemon
        .shutdown_graceful("finish restarted scheduler loop fixture")
        .await
        .unwrap();
}
