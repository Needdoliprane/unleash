//! IPC qualification of the first task's published context and assignment.

// This module is compiled under `#[cfg(test)]`, so `clippy.toml` already permits
// `unwrap`, `expect` and `panic` here; expecting those lints would never be fulfilled.
#![expect(
    clippy::indexing_slicing,
    reason = "Assertions on isolated workflow fixtures read JSON answers by key"
)]

use std::{os::unix::fs::PermissionsExt, sync::Arc};

use serde_json::{Value, json};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_domain::{
    ActorId, AgentId, CommandId, InvocationId, MissionId, ProjectId, RequestId, Revision, RunId,
    Sha256Digest, StepId, TaskId,
};
use unleash_platform::{current_boot_identity, effective_uid};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, ProtocolVersion, QueryEnvelope,
    ReasonCode, ReceiptState, RetryClass, canonical_sha256, canonicalize_to_vec,
};
use unleash_store::{
    CallerAuthority, InitialContextPlan, PrepareObjectRequest, PreparedTaskAssignment,
    PublishObjectReferenceRequest, StoreConfig, StoreError, UnleashStore, WriteCriticality,
};
use uuid::Uuid;

use crate::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};

#[path = "../../unleash-store/tests/support/workflow_run.rs"]
pub(crate) mod workflow_run;

const WORKER: AgentId = AgentId::from_u128(0x5980);
const MISSION: MissionId = MissionId::from_u128(0x5981);
const PROFILE: Uuid = Uuid::from_u128(0x5982);
const MANIFEST: Uuid = Uuid::from_u128(0x5983);
const ROLE_WITH_POLICY: &str = "role.pinned-model-policy";
const ROLE_WITH_POLICY_VERSION: &str = "role-pinned-model-policy-v1";
const FIXTURE_SKILL: &str = "skill.fixture";
const LOCAL_CHECK_SKILL: &str = "skill.fixture.local-check";
const UNATTESTED_ROLE: &str = "role.fixture.unattested";
const UNATTESTED_WORKFLOW: &str = "workflow.fixture.unattested";
const COMPANION_RUN: RunId = RunId::from_u128(0x5f03_0080);

enum CompanionWorkflow {
    LocalCheck,
    Unattested,
}

fn seed(
    mut config: StoreConfig,
    policy_id: Option<&str>,
    skill_id: &str,
    include_unattested: bool,
) -> (CommandEnvelope, CallerAuthority, Option<Sha256Digest>) {
    config.owner_uid = effective_uid();
    current_boot_identity()
        .unwrap()
        .as_str()
        .clone_into(&mut config.boot_identity);
    let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
    let (fixture, mut command, caller) = workflow_run::prepare(
        config,
        actor,
        unleash_domain::AgentLevel::N,
        |workflow, _, _| {
            if policy_id.is_some() {
                *workflow.pointer_mut("/bindings/developer/role/id").unwrap() =
                    json!(ROLE_WITH_POLICY);
            }
            if skill_id == LOCAL_CHECK_SKILL {
                workflow["bindings"] = json!({"developer":workflow["bindings"]["developer"]});
                workflow["body"]["inputs"] = json!({});
                workflow["completion"]["success_when"] =
                    json!({"op":"eq","path":"/results/develop/outputs/checked","value":true});
            }
        },
    );
    if let Some(policy_id) = policy_id {
        let scope = json!({"kind":"project", "owner_id":command.project_id.unwrap()});
        let entry_skill = json!({"id":skill_id, "version":1, "scope":scope});
        let contract = json!({"id":"contract.fixture", "version":1, "scope":scope});
        let mut role = json!({
            "schema_version":"unleash.role.v1",
            "role_id":ROLE_WITH_POLICY,
            "version":1,
            "level":"N",
            "scope":scope,
            "entry_skill":entry_skill,
            "skills":[entry_skill],
            "contracts":[contract],
            "model_policy":{
                "policy_ref":{"id":policy_id, "version":1},
                "required_capabilities":["text"],
                "fallback_allowed":false
            }
        });
        let principal = caller.actor_id.as_str();
        if skill_id == LOCAL_CHECK_SKILL {
            role["contracts"] = json!([publish_local_check_skill(&fixture, principal, &scope)]);
            role["name"] = json!("Local check");
            role["objective"] = json!("Check the local result.");
            role["responsibilities"] = json!(["Validate the result schema."]);
            role["requested_capabilities"] = json!([]);
            role["model_policy"]["required_capabilities"] = json!([]);
            role["permission_constraints"] = json!({
                "max_scope_kind":"project","allow_cross_repository":false,"allow_delegation":false
            });
            role["scope_policy"] = json!({
                "assignment_required":true,"paths_mode":"explicit","worktree_required":false
            });
            role["context_policy"] = json!({
                "allowed_sources":["mission"],"max_input_tokens":32,"include_private_reasoning":false
            });
            role["provenance"] = json!({
                "author":principal,
                "discovery_receipt_id":format!("{ROLE_WITH_POLICY_VERSION}-discovery"),
                "derived_from":[]
            });
        }
        workflow_run::publish_fixture_version(
            &fixture,
            principal,
            "role",
            ROLE_WITH_POLICY,
            ROLE_WITH_POLICY_VERSION,
            &role,
        );
        if include_unattested {
            publish_unattested_role(&fixture, principal, role);
        }
    }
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
    let unattested = include_unattested
        .then(|| publish_unattested_workflow(&fixture, definition.parse().unwrap()));
    command.payload = serde_json::from_value(json!({
        "mission_id": MISSION, "source": {
            "kind":"workflow_version", "id":"workflow.merge-only", "version":1, "digest":definition
        },
        "purpose":"operational","selection_reason":"first assignment fixture",
    }))
    .unwrap();
    fixture.store.shutdown().unwrap();
    (command, caller, unattested)
}

fn publish_unattested_role(fixture: &workflow_run::Fixture, principal: &str, mut role: Value) {
    const ROLE_VERSION: &str = "fixture-unattested-role-v1";
    role["role_id"] = json!(UNATTESTED_ROLE);
    // The additional capability leaves the full inventory unclassified.
    role["requested_capabilities"] = json!(["registry.search"]);
    role["provenance"]["discovery_receipt_id"] = json!(format!("{ROLE_VERSION}-discovery"));
    workflow_run::publish_fixture_version(
        fixture,
        principal,
        "role",
        UNATTESTED_ROLE,
        ROLE_VERSION,
        &role,
    );
}

fn publish_unattested_workflow(
    fixture: &workflow_run::Fixture,
    local_definition: Sha256Digest,
) -> Sha256Digest {
    const WORKFLOW_VERSION: &str = "fixture.unattested-workflow:v1";
    let local_bytes = fixture
        .store
        .read_verified_object_bytes(local_definition)
        .unwrap();
    let mut definition: Value = serde_json::from_slice(&local_bytes).unwrap();
    definition["workflow_id"] = json!(UNATTESTED_WORKFLOW);
    definition["bindings"]["developer"]["role"]["id"] = json!(UNATTESTED_ROLE);
    let bytes = canonicalize_to_vec(&definition).unwrap();
    let digest = Sha256Digest::from_bytes(&bytes);
    fixture.retain_object(&bytes, "workflow_version", WORKFLOW_VERSION, "content_hash");
    fixture
        .store
        .register_workflow_version(WORKFLOW_VERSION, "published", digest)
        .unwrap();
    digest
}

fn publish_local_check_skill(
    fixture: &workflow_run::Fixture,
    principal: &str,
    scope: &Value,
) -> Value {
    const CONTRACT: &str = "contract.fixture.local-check";
    let reference = json!({"id":CONTRACT,"version":1,"scope":scope});
    let input = json!({"type":"object","properties":{},"additionalProperties":false});
    let output = json!({
        "type":"object","properties":{"checked":{"type":"boolean"}},
        "required":["checked"],"additionalProperties":false
    });
    let rule = json!({
        "id":"output-shape","validator":"json_schema","phase":"completion",
        "severity":"required","on_unknown":"block","parameters":{"target":"output"}
    });
    workflow_run::publish_fixture_version(
        fixture,
        principal,
        "contract",
        CONTRACT,
        "local-check-contract-v1",
        &json!({
            "schema_version":"unleash.contract-profile.v1","profile_id":CONTRACT,"version":1,
            "canonicalization":"RFC8785","allowed_extension_validators":[],
            "input_schema_sha256":canonical_sha256(&input).unwrap().hex(),
            "output_schema_sha256":canonical_sha256(&output).unwrap().hex(),
            "required_rules":[{"id":"output-shape",
                "sha256":canonical_sha256(&rule).unwrap().hex()}],
            "execution_versions":{
                "compiler":{"id":"workflow-compiler","version":1},
                "evaluator":{"id":"contract-evaluator","version":1},
                "validator_catalog":{"id":"validator-catalog","version":1}
            }
        }),
    );
    workflow_run::publish_fixture_version(
        fixture,
        principal,
        "skill",
        LOCAL_CHECK_SKILL,
        "local-check-skill-v1",
        &json!({
            "schema_version":"unleash.skill.v1","skill_id":LOCAL_CHECK_SKILL,"version":1,
            "scope":scope,"name":"Local check","description":"Check a local JSON result.",
            "instructions":"Return the checked flag.","input_schema":input,"output_schema":output,
            "requested_capabilities":[],"tools":[],"resources":[],
            "acl":{"read_scopes":["project"],"requested_grants":[]},
            "evaluation_policy":{"required_checks":["schema"],"judge_policy":"none"},
            "contract_profile":reference,
            "contract":{"contract_id":CONTRACT,"version":1,"rules":[rule]},
            "provenance":{"author":principal,"source_uri":null,"license":"Apache-2.0",
                "discovery_receipt_id":"local-check-skill-v1-discovery","derived_from":[]}
        }),
    );
    reference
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

async fn attach_mission_scope(client: &mut UnleashClient, create: &mut CommandEnvelope) {
    let mandate = client.send_command(&command(
        create, 0x5984, "AssignMission", MISSION.as_uuid(), 0,
        json!({"completion_policy":"mechanical","scopes":{"implementation":{"kind":"project","revision":1}}}),
    )).await.unwrap();
    let scope = mandate.result_ref.unwrap();
    create.payload.insert(
        "scope_ref".to_owned(),
        json!(scope.strip_prefix("mission-scope:").unwrap()),
    );
}

async fn start_fixture_run(client: &mut UnleashClient, create: &CommandEnvelope, id: u128) {
    client.send_command(create).await.unwrap();
    client
        .send_command(&command(
            create,
            id,
            "StartRun",
            create.aggregate_id,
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
    configure_profile_with_generation_timeout(client, create, profile_id, current, 300_000).await;
}

async fn configure_profile_with_generation_timeout(
    client: &mut UnleashClient,
    create: &CommandEnvelope,
    profile_id: Uuid,
    current: u64,
    generation_timeout_ms: u64,
) {
    client.send_command(&command(create, profile_id.as_u128() + 0x10 + u128::from(current), "SetProviderProfile", profile_id, current, json!({
        "provider_kind":"lmstudio", "dialect":{"kind":"openai_chat_completions","version":1},
        "endpoint":"http://127.0.0.1:9/v1","model":format!("workflow-fixture-local-{}", current + 1),"locality":"local_only",
        "server_management":"user_managed","auth":{"kind":"none"},"pricing":{"kind":"none_local"},
        "limits":{"max_inflight":1,"connect_timeout_ms":2000,"queue_timeout_ms":1000,
            "load_timeout_ms":180_000,"first_token_timeout_ms":60_000,"generation_timeout_ms":generation_timeout_ms},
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
    skill_id: &'static str,
}

async fn route() -> Route {
    route_with_role_policy(None).await
}

async fn route_with_role_policy(policy_id: Option<&'static str>) -> Route {
    assignment_route(policy_id, DaemonConfig::default(), FIXTURE_SKILL).await
}

async fn assignment_route(
    policy_id: Option<&'static str>,
    config: DaemonConfig,
    skill_id: &'static str,
) -> Route {
    assignment_route_with_companion(policy_id, config, skill_id, None)
        .await
        .0
}

async fn assignment_route_with_companion(
    policy_id: Option<&'static str>,
    mut config: DaemonConfig,
    skill_id: &'static str,
    companion: Option<CompanionWorkflow>,
) -> (Route, Option<CommandEnvelope>) {
    let data = unleash_testkit::local_test_dir("f003-bundle-data").unwrap();
    let rendezvous = unleash_testkit::local_test_dir("f003-bundle-rdv").unwrap();
    std::fs::set_permissions(rendezvous.path(), PermissionsExt::from_mode(0o700)).unwrap();
    config.data_root = Some(data.path().to_owned());
    config.rendezvous_dir = Some(rendezvous.path().to_owned());
    let mut seed_config = StoreConfig::new(data.path());
    if let Some(clock) = &config.store_overrides.clock {
        seed_config.clock = Arc::clone(clock);
    }
    let include_unattested = matches!(companion, Some(CompanionWorkflow::Unattested));
    let (mut create, caller, unattested) = tokio::task::spawn_blocking(move || {
        seed(seed_config, policy_id, skill_id, include_unattested)
    })
    .await
    .unwrap();
    let (daemon, mut client) = start(config.clone()).await;
    attach_mission_scope(&mut client, &mut create).await;
    start_fixture_run(&mut client, &create, 0x5985).await;
    configure_profile(&mut client, &create, PROFILE, 0).await;
    let assign = prepare_task_assignment(&daemon, &mut client, &create, WORKER, 0x5987).await;
    let older = if companion.is_some() {
        let mut older_run = command(
            &create,
            0x5f03_0080,
            "CreateRun",
            COMPANION_RUN.as_uuid(),
            0,
            Value::Object(create.payload.clone()),
        );
        if let Some(digest) = unattested {
            older_run.payload.insert(
                "source".to_owned(),
                json!({"kind":"workflow_version","id":UNATTESTED_WORKFLOW,"version":1,"digest":digest}),
            );
        }
        start_fixture_run(&mut client, &older_run, 0x5f03_0081).await;
        Some(
            prepare_task_assignment(
                &daemon,
                &mut client,
                &older_run,
                AgentId::from_u128(0x5f03_0082),
                0x5f03_0083,
            )
            .await,
        )
    } else {
        None
    };
    (
        Route {
            _data: data,
            _rendezvous: rendezvous,
            config,
            daemon,
            client,
            assign,
            caller,
            skill_id,
        },
        older,
    )
}

async fn prepare_task_assignment(
    daemon: &DaemonHandle,
    client: &mut UnleashClient,
    create: &CommandEnvelope,
    agent: AgentId,
    create_agent_id: u128,
) -> CommandEnvelope {
    let task: Uuid = daemon
        .test_runtime_state()
        .store
        .read_snapshot(|db, _| {
            let id: String = db.query_row(
                "SELECT task_id FROM tasks WHERE run_id=?1",
                [create.aggregate_id.to_string()],
                |row| row.get(0),
            )?;
            Ok(id.parse().unwrap())
        })
        .unwrap();
    client
        .send_command(&command(
            create,
            create_agent_id,
            "CreateAgent",
            agent.as_uuid(),
            0,
            json!({"mission_id":MISSION,"mission_revision":1,"task_id":task,"task_revision":1}),
        ))
        .await
        .unwrap();
    command(
        create,
        create_agent_id + 1,
        "AssignTask",
        task,
        1,
        json!({"agent_id":agent}),
    )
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
    let profile = store
        .resolve_provider_profile_snapshot(PROFILE, 1)?
        .value
        .unwrap();
    let profile_digest = profile.configuration_digest;
    let policy =
        json!({"model_policy":"allowed_bounded","locality":"local_only","fallback_allowed":false});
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
    json!({"profile_id":profile_id,"profile_version":1,"digest":result.get("configuration_digest").unwrap_or(&Value::Null)})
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
    assert_eq!(
        route
            .client
            .query(&read)
            .await
            .unwrap()
            .result
            .get("revision"),
        Some(&json!(0))
    );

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

// T-F012-002 — Le vrai writer engage une première politique modèle et son reçu.
#[expect(
    clippy::too_many_lines,
    reason = "One model policy lifecycle through IPC and restart"
)]
#[tokio::test]
async fn publishes_a_role_model_policy_through_settings() {
    let mut route = route().await;
    let project = route.assign.project_id.unwrap();
    let profile = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    let policy = json!({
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
    });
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

fn model_policy(profiles: &Value, limits: &Value) -> Value {
    json!({"operation":"publish","policy_id":"policy.fixture","allowed_profiles":profiles,
        "allowed_capabilities":["text"],"fallback_profiles":[],"limits":limits})
}

fn model_policy_bounds(calls: u64, tokens: u64, seconds: u64) -> Value {
    json!({"max_llm_calls":calls,"max_output_tokens":tokens,"max_cost_microusd":10000,
        "max_duration_seconds":seconds})
}

fn model_policy_revocation(version: u64) -> Value {
    json!({"operation":"revoke","policy_id":"policy.fixture","version":version})
}

/// Envoie un `SetSettings` de politique de modèle sur le socket, à la révision attendue.
async fn set_model_policy(
    client: &mut UnleashClient,
    base: &CommandEnvelope,
    id: u128,
    project: ProjectId,
    revision: u64,
    policy: &Value,
) -> Result<CommandReceipt, ClientError> {
    client
        .send_command(&command(
            base,
            id,
            "SetSettings",
            project.as_uuid(),
            revision,
            json!({"scope_kind":"project","scope_id":project,"patch":{"model_policy_version":policy}}),
        ))
        .await
}

fn settings_query(id: u128, project: ProjectId) -> QueryEnvelope {
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        query_type: "ReadSettings".to_owned(),
        project_id: Some(project),
        payload: serde_json::from_value(json!({"scope_kind":"project","scope_id":project}))
            .unwrap(),
    }
}

fn project_settings(project: ProjectId, policy: &Value) -> Value {
    json!({"scope_kind":"project","scope_id":project,"patch":{"model_policy_version":policy}})
}

fn is_model_conflict(result: &Result<CommandReceipt, ClientError>) -> bool {
    matches!(
        result,
        Err(ClientError::Remote(error))
            if error.reason_code == Some(ReasonCode::ModelConfigurationConflict)
    )
}

// T-F012-002 — La révocation par les réglages est un fait distinct : la version garde son
// document, son digest et son reçu de publication ; l'ensemble survit au redémarrage et au rejeu.
#[expect(
    clippy::too_many_lines,
    reason = "One revocation lifecycle through IPC and restart"
)]
#[tokio::test]
async fn revokes_a_published_model_policy_version_through_settings() {
    let mut route = route().await;
    let project = route.assign.project_id.unwrap();
    let profile = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    let read = settings_query(0x59d1, project);
    let allowed = json!([profile]);
    let first = set_model_policy(
        &mut route.client,
        &route.assign,
        0x59d0,
        project,
        0,
        &model_policy(&allowed, &model_policy_bounds(1, 128, 60)),
    )
    .await
    .unwrap();
    let second = set_model_policy(
        &mut route.client,
        &route.assign,
        0x59d4,
        project,
        1,
        &model_policy(&allowed, &model_policy_bounds(2, 256, 120)),
    )
    .await
    .unwrap();
    let revoked = set_model_policy(
        &mut route.client,
        &route.assign,
        0x59d5,
        project,
        2,
        &model_policy_revocation(1),
    )
    .await
    .unwrap();

    let published = route.client.query(&read).await.unwrap().result;
    let [retained, active] = published["model_policy_versions"]
        .as_array()
        .unwrap()
        .as_slice()
    else {
        panic!("expected the two published policy versions");
    };
    assert_eq!(published["revision"], json!(3));
    // Un `Value` re-décodé trie ses clés : le contrat est l'ensemble exact des champs.
    let mut fields: Vec<&str> = retained
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    fields.sort_unstable();
    assert_eq!(
        fields,
        [
            "allowed_capabilities",
            "allowed_profiles",
            "command_receipt_id",
            "digest",
            "fallback_profiles",
            "limits",
            "policy_id",
            "policy_version_ref",
            "principal_id",
            "revocation",
            "version",
        ]
    );
    assert_eq!(retained["version"], json!(1));
    assert_eq!(retained["command_receipt_id"], json!(first.receipt_id));
    assert_eq!(
        retained["revocation"],
        json!({"principal_id":route.caller.actor_id,
            "command_receipt_id":revoked.receipt_id})
    );
    assert_eq!(active["version"], json!(2));
    assert_eq!(active["command_receipt_id"], json!(second.receipt_id));
    assert_eq!(active["revocation"], Value::Null);
    assert_eq!(
        second.result_ref,
        active["policy_version_ref"].as_str().map(ToOwned::to_owned)
    );
    assert_eq!(
        revoked.result_ref,
        retained["policy_version_ref"]
            .as_str()
            .map(|reference| format!("{reference}:revoked"))
    );

    // La révocation répétée est refusée sans rien engager.
    let duplicate = set_model_policy(
        &mut route.client,
        &route.assign,
        0x59d6,
        project,
        3,
        &model_policy_revocation(1),
    )
    .await;
    assert!(is_model_conflict(&duplicate));
    assert_eq!(route.client.query(&read).await.unwrap().result, published);

    drop(route.client);
    route
        .daemon
        .shutdown_graceful("restart model policy revocation fixture")
        .await
        .unwrap();
    drop(route.daemon);
    let (daemon, mut client) = start(route.config).await;
    let mut retransmitted = command(
        &route.assign,
        0x59d5,
        "SetSettings",
        project.as_uuid(),
        2,
        project_settings(project, &model_policy_revocation(1)),
    );
    retransmitted.request_id = RequestId::from_u128(0x59d7);
    assert_eq!(client.send_command(&retransmitted).await.unwrap(), revoked);
    assert_eq!(client.query(&read).await.unwrap().result, published);
    drop(client);
    daemon
        .shutdown_graceful("finish model policy revocation fixture")
        .await
        .unwrap();
}

/// Une route dont la politique de modèle `policy.fixture` n'a encore rien publié.
async fn unpublished_model_policy() -> (Route, ProjectId, Value, QueryEnvelope, CommandEnvelope) {
    let mut route = route().await;
    let project = route.assign.project_id.unwrap();
    let profile = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    let read = settings_query(0x59e9, project);
    let publish = command(
        &route.assign,
        0x59e0,
        "SetSettings",
        project.as_uuid(),
        0,
        project_settings(
            project,
            &model_policy(&json!([profile]), &model_policy_bounds(1, 128, 60)),
        ),
    );
    (route, project, profile, read, publish)
}

// T-F012-002 — Un acteur sans preuve administrative ne publie pas, et la portée du patch doit
// être celle de l'enveloppe.
#[tokio::test]
async fn refuses_a_model_policy_without_edition_right_or_outside_the_envelope_scope() {
    let (mut route, _project, _profile, read, publish) = unpublished_model_policy().await;

    // Acteur sans droit d'édition : la preuve administrative manque.
    let mut plain_client = UnleashClient::connect(
        ClientConfig::new(
            route.daemon.socket_path().to_owned(),
            ClientKind::Cli,
            "0.1.0",
        )
        .without_admin_credential(),
    )
    .await
    .unwrap();
    assert!(matches!(
        plain_client.send_command(&publish).await,
        Err(ClientError::Remote(error)) if error.code == ErrorCode::CapabilityDenied
    ));
    drop(plain_client);

    // Portée du patch incompatible avec l'enveloppe : réglages utilisateur sous un projet.
    let mut crossed = publish.clone();
    crossed.command_id = CommandId::from_u128(0x59e1);
    crossed.payload = json!({"scope_kind":"user","scope_id":"default",
        "patch":{"model_policy_version":publish.payload["patch"]["model_policy_version"]}})
    .as_object()
    .unwrap()
    .clone();
    assert!(matches!(
        route.client.send_command(&crossed).await,
        Err(ClientError::Remote(error)) if error.code == ErrorCode::InvalidArgument
    ));

    let settings = route.client.query(&read).await.unwrap().result;
    assert_eq!(settings["revision"], json!(0));
    assert_eq!(settings["model_policy_versions"], json!([]));
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("finish refused model policy fixture")
        .await
        .unwrap();
}

// T-F012-002 — Un patch fermé hors contrat est refusé sans écho de la valeur ; une référence
// incohérente avec l'état est un conflit de configuration ; rien n'est engagé.
#[tokio::test]
async fn refuses_a_model_policy_patch_outside_the_closed_contract_or_incoherent_with_state() {
    let (mut route, project, profile, read, publish) = unpublished_model_policy().await;

    // Champs que la publication n'admet pas : refusés même ajoutés par le client.
    for (id, field, value) in [
        (0x59e2, "version", json!(1)),
        (0x59e3, "principal_id", json!("DO_NOT_ECHO")),
    ] {
        let mut invalid = publish.clone();
        invalid.command_id = CommandId::from_u128(id);
        invalid.payload["patch"]["model_policy_version"][field] = value;
        assert!(
            matches!(
                route.client.send_command(&invalid).await,
                Err(ClientError::Remote(error))
                    if error.code == ErrorCode::InvalidArgument
                        && !error.message.contains("DO_NOT_ECHO")
            ),
            "accepted {field}"
        );
    }
    for (id, path, value) in [
        (0x59e4, "/limits/max_cost_microusd", json!(-1)),
        (0x59e5, "/allowed_profiles/0/profile_version", json!(0)),
        (0x59e7, "/policy_id", json!("DO_NOT_ECHO policy")),
    ] {
        let mut invalid = publish.clone();
        invalid.command_id = CommandId::from_u128(id);
        *invalid.payload["patch"]["model_policy_version"]
            .pointer_mut(path)
            .unwrap() = value;
        assert!(
            matches!(
                route.client.send_command(&invalid).await,
                Err(ClientError::Remote(error))
                    if error.code == ErrorCode::InvalidArgument
                        && !error.message.contains("DO_NOT_ECHO")
            ),
            "accepted {path}"
        );
    }

    // Références incohérentes avec l'état : digest divergent, repli hors liste, version absente.
    let mut divergent = publish.clone();
    divergent.command_id = CommandId::from_u128(0x59e8);
    divergent.payload["patch"]["model_policy_version"]["allowed_profiles"][0]["digest"] =
        json!(Sha256Digest::from_bytes(b"other fixture version"));
    assert!(is_model_conflict(
        &route.client.send_command(&divergent).await
    ));
    let mut widened = publish.clone();
    widened.command_id = CommandId::from_u128(0x59ea);
    widened.payload["patch"]["model_policy_version"]["fallback_profiles"] =
        json!([{"profile_id":PROFILE,"profile_version":2,"digest":profile["digest"]}]);
    assert!(is_model_conflict(
        &route.client.send_command(&widened).await
    ));
    let missing = set_model_policy(
        &mut route.client,
        &route.assign,
        0x59eb,
        project,
        0,
        &model_policy_revocation(1),
    )
    .await;
    assert!(is_model_conflict(&missing));

    let settings = route.client.query(&read).await.unwrap().result;
    assert_eq!(settings["revision"], json!(0));
    assert_eq!(settings["model_policy_versions"], json!([]));
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("finish refused model policy fixture")
        .await
        .unwrap();
}

// T-F012-002 — Une même commande engage une préférence de skill et une politique de modèle sous
// une seule révision et un seul reçu.
#[tokio::test]
async fn commits_a_skill_preference_and_a_model_policy_in_one_settings_command() {
    let mut route = route().await;
    let project = route.assign.project_id.unwrap();
    let scope = json!({"kind":"project","owner_id":project});
    let skill = json!({"skill_id":"skill.fixture","skill_version":1,"skill_scope":scope});
    let profile = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    let composed = command(
        &route.assign,
        0x59f0,
        "SetSettings",
        project.as_uuid(),
        0,
        json!({"scope_kind":"project","scope_id":project,"patch":{
            "model_selection_binding":{"operation":"upsert","configuration_scope":scope,
                "skill_ref":skill,"preferred_profile_ref":profile},
            "model_policy_version":model_policy(
                &json!([profile]),
                &model_policy_bounds(1, 128, 60),
            )
        }}),
    );
    let read = settings_query(0x59f1, project);

    let receipt = route.client.send_command(&composed).await.unwrap();

    assert_eq!(receipt.state, ReceiptState::Accepted);
    assert_eq!(receipt.new_revision, Revision::new(1));
    assert!(
        receipt
            .result_ref
            .as_deref()
            .unwrap()
            .starts_with("model-selection-binding:")
    );
    let settings = route.client.query(&read).await.unwrap().result;
    let [binding] = settings["model_selection_bindings"]
        .as_array()
        .unwrap()
        .as_slice()
    else {
        panic!("expected one binding in the composed command");
    };
    assert_eq!(binding["state"], "active");
    assert_eq!(binding["command_receipt_id"], json!(receipt.receipt_id));
    let [policy] = settings["model_policy_versions"]
        .as_array()
        .unwrap()
        .as_slice()
    else {
        panic!("expected one model policy version in the composed command");
    };
    assert_eq!(policy["version"], json!(1));
    assert_eq!(policy["command_receipt_id"], json!(receipt.receipt_id));
    assert_eq!(policy["allowed_profiles"], json!([profile]));
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("finish composed settings fixture")
        .await
        .unwrap();
}

async fn publish_policy_for_assignment(
    route: &mut Route,
    id: u128,
    revision: u64,
    policy_id: &str,
    profile: &Value,
) -> CommandReceipt {
    publish_policy_version(
        route,
        id,
        revision,
        policy_id,
        &json!([profile]),
        &json!({
            "max_llm_calls":1,
            "max_output_tokens":128,
            "max_cost_microusd":10000,
            "max_duration_seconds":60
        }),
    )
    .await
}

/// Publie par le socket une version de politique de modèle : `profiles` autorisés, sans repli.
async fn publish_policy_version(
    route: &mut Route,
    id: u128,
    revision: u64,
    policy_id: &str,
    profiles: &Value,
    limits: &Value,
) -> CommandReceipt {
    let project = route.assign.project_id.unwrap();
    let publish = command(
        &route.assign,
        id,
        "SetSettings",
        project.as_uuid(),
        revision,
        json!({
            "scope_kind":"project",
            "scope_id":project,
            "patch":{"model_policy_version":{
                "operation":"publish",
                "policy_id":policy_id,
                "allowed_profiles":profiles,
                "allowed_capabilities":["text"],
                "fallback_profiles":[],
                "limits":limits
            }}
        }),
    );
    let receipt = route.client.send_command(&publish).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    assert_eq!(receipt.new_revision, Revision::new(revision + 1));
    receipt
}

async fn assert_materialized_bundle(
    daemon: &DaemonHandle,
    assign: &CommandEnvelope,
    observed: &Value,
    preferred: &Value,
    publication: &CommandReceipt,
    publisher: &ActorId,
) -> (Sha256Digest, Sha256Digest) {
    assert_eq!(observed.get("agent_id"), Some(&json!(WORKER)));
    assert_eq!(observed.get("state"), Some(&json!("queued")));
    assert_eq!(observed.get("attempts"), Some(&json!([])));
    let bundle_hash: Sha256Digest = observed
        .get("effective_bundle_hash")
        .and_then(Value::as_str)
        .unwrap()
        .parse()
        .unwrap();
    let manifest_id: Uuid = observed
        .get("context_manifest_id")
        .and_then(Value::as_str)
        .unwrap()
        .parse()
        .unwrap();
    assert!(!manifest_id.is_nil());
    let store = Arc::clone(&daemon.test_runtime_state().store);
    let assign = assign.clone();
    let (bundle, context, context_hash, expected) = tokio::task::spawn_blocking(move || {
        let expected = facts(&store, &assign);
        let context_hash = store
            .read_snapshot(|db, _| {
                let digest: String = db.query_row(
                    "SELECT content_hash FROM context_manifests
                     WHERE manifest_id=?1 AND session_id=?2",
                    rusqlite::params![manifest_id.to_string(), &expected.session],
                    |row| row.get(0),
                )?;
                Ok(digest.parse::<Sha256Digest>().unwrap())
            })
            .unwrap();
        let bundle: Value =
            serde_json::from_slice(&store.read_verified_object_bytes(bundle_hash).unwrap())
                .unwrap();
        let context: Value =
            serde_json::from_slice(&store.read_verified_object_bytes(context_hash).unwrap())
                .unwrap();
        (bundle, context, context_hash, expected)
    })
    .await
    .unwrap();
    assert_eq!(
        bundle.get("role_version_id"),
        Some(&json!(ROLE_WITH_POLICY_VERSION))
    );
    assert_eq!(
        bundle.get("trigger_event_id"),
        Some(&json!(expected.trigger))
    );
    assert_eq!(
        bundle.get("requested_model_profile_digest"),
        Some(preferred.get("digest").unwrap())
    );
    let policy = bundle.get("role_model_policy").unwrap();
    assert_eq!(
        policy.get("policy_version_ref").and_then(Value::as_str),
        Some(publication.result_ref.as_deref().unwrap())
    );
    assert_eq!(
        policy.get("command_receipt_id"),
        Some(&json!(publication.receipt_id))
    );
    assert_eq!(policy.get("principal_id"), Some(&json!(publisher)));
    assert_eq!(
        bundle.get("initial_context_manifest_id"),
        Some(&json!(manifest_id))
    );
    assert_eq!(observed.get("session_id"), Some(&json!(expected.session)));
    assert_eq!(bundle.get("session_id"), observed.get("session_id"));
    assert_eq!(context.get("session_id"), observed.get("session_id"));
    assert_eq!(context.get("base_session_revision"), Some(&json!(0)));
    assert_eq!(context.get("parent_manifest_id"), Some(&Value::Null));
    assert!(context.get("entries").and_then(Value::as_array).is_some());
    (bundle_hash, context_hash)
}

async fn select_assignment_profile(route: &mut Route, id: u128, revision: u64, profile: &Value) {
    let project = route.assign.project_id.unwrap();
    let scope = json!({"kind":"project","owner_id":project});
    let select = command(
        &route.assign,
        id,
        "SetSettings",
        project.as_uuid(),
        revision,
        json!({
            "scope_kind":"project",
            "scope_id":project,
            "patch":{"model_selection_binding":{
                "operation":"upsert",
                "configuration_scope":scope,
                "skill_ref":{"skill_id":route.skill_id,"skill_version":1,"skill_scope":scope},
                "preferred_profile_ref":profile
            }}
        }),
    );
    let preference = route.client.send_command(&select).await.unwrap();
    assert_eq!(preference.state, ReceiptState::Accepted);
    assert_eq!(preference.new_revision, Revision::new(revision + 1));
}

async fn assert_assignment_policy_conflict(route: &mut Route, id: u128) {
    let mut rejected = route.assign.clone();
    rejected.request_id = RequestId::from_u128(id);
    rejected.command_id = CommandId::from_u128(id);
    let denied = route.client.send_command(&rejected).await;
    assert!(
        matches!(&denied, Err(ClientError::Remote(error))
            if error.code == ErrorCode::ContractViolation
                && error.reason_code == Some(ReasonCode::ModelConfigurationConflict)),
        "la politique du rôle doit bloquer l'affectation : {denied:?}"
    );
}

// T-F012-002 (publication de la politique modèle) / T-F003-002 — REQ-MODEL-002, REQ-AGENT-002.
// Le daemon matérialise le bundle et le contexte de l'affectation.
#[tokio::test]
async fn assign_task_materializes_a_bundle_from_the_pinned_role_policy() {
    const POLICY: &str = "policy.first-task";
    const OTHER_PROFILE: Uuid = Uuid::from_u128(0x5a00);
    let mut route = route_with_role_policy(Some(POLICY)).await;
    let project = route.assign.project_id.unwrap();
    let preferred = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    select_assignment_profile(&mut route, 0x5a01, 0, &preferred).await;
    assert_assignment_policy_conflict(&mut route, 0x5a02).await;

    let v1 = publish_policy_for_assignment(&mut route, 0x5a03, 1, POLICY, &preferred).await;
    assert!(
        v1.result_ref
            .as_deref()
            .unwrap()
            .starts_with("model-policy:policy.first-task:1:sha256:")
    );
    configure_profile(&mut route.client, &route.assign, OTHER_PROFILE, 0).await;
    let other = configured_profile_reference(&mut route.client, &route.assign, OTHER_PROFILE).await;
    let v2 = publish_policy_for_assignment(&mut route, 0x5a04, 2, POLICY, &other).await;
    assert!(
        v2.result_ref
            .as_deref()
            .unwrap()
            .starts_with("model-policy:policy.first-task:2:sha256:")
    );
    select_assignment_profile(&mut route, 0x5a07, 3, &other).await;
    assert_assignment_policy_conflict(&mut route, 0x5a08).await;
    select_assignment_profile(&mut route, 0x5a09, 4, &preferred).await;

    // Le test n'écrit ni contexte initial, ni bundle, ni preuve d'admission.
    let receipt = route.client.send_command(&route.assign).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    assert_eq!(receipt.new_revision, Revision::new(2));
    let invocation = receipt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("invocation:")
        .unwrap();
    let query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x5a05),
        query_type: "GetInvocation".to_owned(),
        project_id: Some(project),
        payload: serde_json::from_value(json!({"invocation_id":invocation})).unwrap(),
    };
    let observed = route.client.query(&query).await.unwrap().result;
    assert_eq!(observed.get("invocation_id"), Some(&json!(invocation)));
    let documents = assert_materialized_bundle(
        &route.daemon,
        &route.assign,
        &observed,
        &preferred,
        &v1,
        &route.caller.actor_id,
    )
    .await;

    let first_epoch = route.daemon.daemon_epoch();
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("restart policy-bound assignment fixture")
        .await
        .unwrap();
    drop(route.daemon);
    let (daemon, mut client) = start(route.config).await;
    assert!(daemon.daemon_epoch().as_u64() > first_epoch.as_u64());
    route.assign.request_id = RequestId::from_u128(0x5a06);
    assert_eq!(client.send_command(&route.assign).await.unwrap(), receipt);
    let recovered = client.query(&query).await.unwrap().result;
    assert_eq!(recovered, observed);
    let recovered_documents = assert_materialized_bundle(
        &daemon,
        &route.assign,
        &recovered,
        &preferred,
        &v1,
        &route.caller.actor_id,
    )
    .await;
    assert_eq!(recovered_documents, documents);
    drop(client);
    daemon
        .shutdown_graceful("finish policy-bound assignment fixture")
        .await
        .unwrap();
}

/// Termine une route : client fermé, démon arrêté.
async fn finish(route: Route) {
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("finish role model policy fixture")
        .await
        .unwrap();
}

/// (bundles effectifs, invocations, manifestes de contexte) du carnet.
async fn ledger_counts(route: &Route) -> (i64, i64, i64) {
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    tokio::task::spawn_blocking(move || {
        store
            .read_snapshot(|db, _| {
                Ok(db.query_row(
                    "SELECT (SELECT COUNT(*) FROM effective_bundles),
                            (SELECT COUNT(*) FROM invocations),
                            (SELECT COUNT(*) FROM context_manifests)",
                    [],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    },
                )?)
            })
            .unwrap()
    })
    .await
    .unwrap()
}

/// (agents, état, révision) : nombre d'agents du carnet et état de la tâche donnée.
async fn agents_and_task_state(route: &Route, task: Uuid) -> (i64, String, i64) {
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    tokio::task::spawn_blocking(move || {
        store
            .read_snapshot(|db, _| {
                Ok(db.query_row(
                    "SELECT (SELECT COUNT(*) FROM agents),t.state,t.revision
                       FROM tasks t WHERE t.task_id=?1",
                    [task.to_string()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?)
            })
            .unwrap()
    })
    .await
    .unwrap()
}

async fn read_policy_settings(route: &mut Route, id: u128) -> Value {
    let project = route.assign.project_id.unwrap();
    route
        .client
        .query(&settings_query(id, project))
        .await
        .unwrap()
        .result
}

/// Révoque par le socket la version 1 de `policy`, à la révision attendue des réglages.
async fn revoke_pinned_policy(
    route: &mut Route,
    id: u128,
    revision: u64,
    policy: &str,
) -> CommandReceipt {
    let project = route.assign.project_id.unwrap();
    set_model_policy(
        &mut route.client,
        &route.assign,
        id,
        project,
        revision,
        &json!({"operation":"revoke","policy_id":policy,"version":1}),
    )
    .await
    .unwrap()
}

/// Une route dont le rôle épingle `policy`, publié en version 1 pour le seul `PROFILE`,
/// que préfère le skill principal. Les réglages du projet en sont à la révision 2.
async fn pinned_policy_route(policy: &'static str, first: u128) -> (Route, CommandReceipt) {
    let mut route = route_with_role_policy(Some(policy)).await;
    let preferred = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    select_assignment_profile(&mut route, first, 0, &preferred).await;
    let publication =
        publish_policy_for_assignment(&mut route, first + 1, 1, policy, &preferred).await;
    (route, publication)
}

async fn local_check_admission_route() -> Route {
    local_check_admission_with_companion(DaemonConfig::default(), None)
        .await
        .0
}

async fn local_check_admission_with_companion(
    config: DaemonConfig,
    companion: Option<CompanionWorkflow>,
) -> (Route, Option<CommandEnvelope>) {
    const POLICY: &str = "policy.local-check-admission";
    let (mut route, older) =
        assignment_route_with_companion(Some(POLICY), config, LOCAL_CHECK_SKILL, companion).await;
    let preferred = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    select_assignment_profile(&mut route, 0x5f03_0070, 0, &preferred).await;
    publish_policy_version(
        &mut route,
        0x5f03_0071,
        1,
        POLICY,
        &json!([preferred]),
        &json!({
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_duration_seconds": 60,
        }),
    )
    .await;
    configure_profile(&mut route.client, &route.assign, PROFILE, 1).await;
    (route, older)
}

fn invocation_query(id: u128, project: ProjectId, invocation: &str) -> QueryEnvelope {
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        query_type: "GetInvocation".to_owned(),
        project_id: Some(project),
        payload: serde_json::from_value(json!({"invocation_id":invocation})).unwrap(),
    }
}

/// Envoie l'`AssignTask` de la route puis rend l'invocation et sa projection.
async fn assigned_invocation(route: &mut Route, query_id: u128) -> (String, Value) {
    let receipt = route.client.send_command(&route.assign).await.unwrap();
    read_assigned_invocation(route, query_id, &receipt).await
}

/// Engage l'affectation par le Store pour isoler l'observateur dans le banc.
async fn assigned_invocation_in_store(route: &mut Route, query_id: u128) -> (String, Value) {
    let assign = route.assign.clone();
    commit_queued_assignment(route, assign, query_id).await
}

async fn commit_queued_assignment(
    route: &mut Route,
    command: CommandEnvelope,
    query_id: u128,
) -> (String, Value) {
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let caller = route.caller.clone();
    let outcome = tokio::task::spawn_blocking(move || store.assign_published_task(command, caller))
        .await
        .unwrap()
        .unwrap();
    let unleash_store::CommitOutcome::Committed(receipt) = outcome else {
        panic!("the fixture must commit a new assignment");
    };
    read_assigned_invocation(route, query_id, &receipt).await
}

async fn read_assigned_invocation(
    route: &mut Route,
    query_id: u128,
    receipt: &CommandReceipt,
) -> (String, Value) {
    let project = route.assign.project_id.unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    let invocation = receipt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("invocation:")
        .unwrap()
        .to_owned();
    let observed = route
        .client
        .query(&invocation_query(query_id, project, &invocation))
        .await
        .unwrap()
        .result;
    (invocation, observed)
}

async fn stored_document(daemon: &DaemonHandle, hash: &str) -> Value {
    let store = Arc::clone(&daemon.test_runtime_state().store);
    let hash: Sha256Digest = hash.parse().unwrap();
    tokio::task::spawn_blocking(move || {
        serde_json::from_slice(&store.read_verified_object_bytes(hash).unwrap()).unwrap()
    })
    .await
    .unwrap()
}

/// L'invocation est-elle candidate à l'admission ? Un ordonnancement sans preuve d'éligibilité
/// n'admet rien et n'occupe aucune place du pool global.
fn admission_candidate(store: &UnleashStore, id: InvocationId) -> bool {
    use unleash_store::{AdmissionOutcome, AdmissionUnit};

    let pool = store.global_execution_pool_id().unwrap();
    let snapshot = store.execution_admission_snapshot(pool).unwrap();
    let candidate = snapshot
        .queued
        .iter()
        .any(|entry| entry.unit == AdmissionUnit::Invocation(id));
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
    candidate
}

/// Copie une ligne du carnet sous une nouvelle clé, en remplaçant les colonnes indiquées.
fn copy_row(
    tx: &rusqlite::Transaction<'_>,
    table: &str,
    key: &str,
    from: &str,
    to: &str,
    replacements: &[(&str, &str)],
) -> Result<(), StoreError> {
    let mut columns = Vec::new();
    {
        let mut info = tx.prepare(&format!("PRAGMA table_info({table})"))?;
        let mut rows = info.query([])?;
        while let Some(row) = rows.next()? {
            columns.push(row.get::<_, String>(1)?);
        }
    }
    let names = columns
        .iter()
        .map(|column| format!("\"{column}\""))
        .collect::<Vec<_>>()
        .join(",");
    let mut values: Vec<rusqlite::types::Value> = {
        let mut select = tx.prepare(&format!("SELECT {names} FROM {table} WHERE \"{key}\"=?1"))?;
        let mut rows = select.query([from])?;
        let row = rows.next()?.expect("the copied ledger row exists");
        (0..columns.len())
            .map(|index| row.get(index))
            .collect::<Result<Vec<_>, rusqlite::Error>>()?
    };
    for (column, replacement) in replacements.iter().chain(std::iter::once(&(key, to))) {
        let index = columns
            .iter()
            .position(|name| name == column)
            .expect("the replaced column exists");
        values[index] = rusqlite::types::Value::Text((*replacement).to_owned());
    }
    let marks = std::iter::repeat_n("?", columns.len())
        .collect::<Vec<_>>()
        .join(",");
    tx.execute(
        &format!("INSERT INTO {table}({names}) VALUES({marks})"),
        rusqlite::params_from_iter(values),
    )?;
    Ok(())
}

/// Carnet hérité (REQ-MODEL-018) : un second run de la mission, engagé sous la définition du
/// run en cours portant `model_policy=forbidden`, et sa tâche d'agent matérielle par un démon
/// antérieur au refus d'activation. Écrit directement dans le carnet durable, comme ce démon
/// l'a fait ; rend l'identité de la tâche.
async fn legacy_forbidden_task(route: &Route) -> Uuid {
    const VERSION: &str = "fixture.forbidden-workflow:v1";
    let run = RunId::from_u128(0x5ac0);
    let step = StepId::from_u128(0x5ac1);
    let task = TaskId::from_u128(0x5ac2);
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let assign = route.assign.clone();
    tokio::task::spawn_blocking(move || {
        let content_hash: String = store
            .read_snapshot(|db, _| {
                Ok(db.query_row(
                    "SELECT v.content_hash FROM workflow_runs r
                       JOIN workflow_versions v ON v.workflow_version_id=r.workflow_version_id
                      WHERE r.run_id=?1",
                    [workflow_run::RUN.to_string()],
                    |row| row.get(0),
                )?)
            })
            .unwrap();
        let mut definition: Value = serde_json::from_slice(
            &store
                .read_verified_object_bytes(content_hash.parse().unwrap())
                .unwrap(),
        )
        .unwrap();
        definition
            .as_object_mut()
            .unwrap()
            .insert("model_policy".to_owned(), json!("forbidden"));
        let bytes = canonicalize_to_vec(&definition).unwrap();
        let forbidden = Sha256Digest::from_bytes(&bytes);
        let object = store
            .prepare_object(PrepareObjectRequest {
                object_hash: forbidden,
                byte_length: bytes.len().try_into().unwrap(),
                media_type: "application/json".to_owned(),
                owner_kind: "workflow_version".to_owned(),
                owner_id: VERSION.to_owned(),
            })
            .unwrap();
        store.write_prepared_object_bytes(&object, &bytes).unwrap();
        store
            .publish_object_reference(PublishObjectReferenceRequest {
                pin_id: object.pin_id,
                object_hash: forbidden,
                object_generation: object.object_generation,
                owner_kind: "workflow_version".to_owned(),
                owner_id: VERSION.to_owned(),
                source_field: "content_hash".to_owned(),
            })
            .unwrap();
        store
            .register_workflow_version(VERSION, "published", forbidden)
            .unwrap();
        let source = facts(&store, &assign);
        let (run_id, step_id, task_id) = (run.to_string(), step.to_string(), task.to_string());
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                copy_row(
                    tx,
                    "workflow_runs",
                    "run_id",
                    &workflow_run::RUN.to_string(),
                    &run_id,
                    &[("workflow_version_id", VERSION)],
                )?;
                copy_row(
                    tx,
                    "step_instances",
                    "step_id",
                    &source.step,
                    &step_id,
                    &[("run_id", run_id.as_str())],
                )?;
                copy_row(
                    tx,
                    "tasks",
                    "task_id",
                    &assign.aggregate_id.to_string(),
                    &task_id,
                    &[("run_id", run_id.as_str()), ("step_id", step_id.as_str())],
                )?;
                Ok(())
            })
            .unwrap();
        task.as_uuid()
    })
    .await
    .unwrap()
}

// T-F012-002 / REQ-MODEL-002 — Les plafonds du bundle sont l'intersection du profil configuré
// et de la politique de rôle publiée : aucun ne dépasse la borne de la politique, et la borne
// la plus serrée l'emporte.
#[tokio::test]
async fn bundle_limits_intersect_the_configured_profile_with_the_pinned_policy() {
    const TIGHT_PROFILE: Uuid = Uuid::from_u128(0x5a60);
    let bounds = json!({"max_llm_calls":4,"max_output_tokens":4096,"max_cost_microusd":250_000,
        "max_duration_seconds":30});
    // Le profil de la route tolère 300 s de génération ; la politique n'en admet que 30.
    assert_bundle_limits(0x5a61, PROFILE, 300_000, 30, &bounds).await;
    // Un profil plus serré que la politique l'emporte : 10 s.
    assert_bundle_limits(0x5a68, TIGHT_PROFILE, 10_000, 10, &bounds).await;
}

async fn assert_bundle_limits(
    first: u128,
    profile: Uuid,
    generation_timeout_ms: u64,
    expected_seconds: u64,
    bounds: &Value,
) {
    const POLICY: &str = "policy.limits";
    let mut route = route_with_role_policy(Some(POLICY)).await;
    if profile != PROFILE {
        configure_profile_with_generation_timeout(
            &mut route.client,
            &route.assign,
            profile,
            0,
            generation_timeout_ms,
        )
        .await;
    }
    let preferred = configured_profile_reference(&mut route.client, &route.assign, profile).await;
    select_assignment_profile(&mut route, first, 0, &preferred).await;
    publish_policy_version(
        &mut route,
        first + 1,
        1,
        POLICY,
        &json!([preferred]),
        bounds,
    )
    .await;
    let (_, observed) = assigned_invocation(&mut route, first + 2).await;
    let hash = observed["effective_bundle_hash"].as_str().unwrap();
    let bundle = stored_document(&route.daemon, hash).await;
    assert_eq!(bundle["role_model_policy"]["limits"], *bounds);
    let limits = &bundle["limits"];
    for field in ["max_llm_calls", "max_output_tokens", "max_cost_microusd"] {
        assert_eq!(limits[field], bounds[field], "{field}");
    }
    assert_eq!(limits["max_duration_seconds"], json!(expected_seconds));
    finish(route).await;
}

// T-F012-002 / REQ-MODEL-002 — Une révocation conserve le reçu et l'historique, puis refuse
// toute nouvelle affectation de cette version avant tout bundle et toute invocation.
#[tokio::test]
async fn revoked_role_policy_version_refuses_assignment_before_bundle_and_invocation() {
    const POLICY: &str = "policy.revocable";
    let (mut route, publication) = pinned_policy_route(POLICY, 0x5a80).await;
    let revocation = revoke_pinned_policy(&mut route, 0x5a82, 2, POLICY).await;

    // Reçu et contenu historique conservés : la publication garde son auteur et son reçu.
    let settings = read_policy_settings(&mut route, 0x5a83).await;
    let [retained] = settings["model_policy_versions"]
        .as_array()
        .unwrap()
        .as_slice()
    else {
        panic!("the revoked version stays in the settings history");
    };
    assert_eq!(
        retained["policy_version_ref"],
        json!(publication.result_ref.as_deref().unwrap())
    );
    assert_eq!(
        retained["command_receipt_id"],
        json!(publication.receipt_id)
    );
    assert_eq!(retained["principal_id"], json!(route.caller.actor_id));
    assert_eq!(
        retained["revocation"]["command_receipt_id"],
        json!(revocation.receipt_id)
    );
    assert_eq!(
        retained["revocation"]["principal_id"],
        json!(route.caller.actor_id)
    );

    assert_assignment_policy_conflict(&mut route, 0x5a84).await;
    assert_eq!(ledger_counts(&route).await, (0, 0, 0));
    assert_eq!(
        agents_and_task_state(&route, route.assign.aggregate_id).await,
        (1, "ready".to_owned(), 1)
    );
    finish(route).await;
}

// T-F012-002 / REQ-MODEL-002 — Une invocation mise en file avant la révocation n'est jamais
// dispatchée ensuite : refus certain, sans issue inconnue ni relance.
#[tokio::test]
async fn revoked_role_policy_version_never_dispatches_its_queued_invocation() {
    const POLICY: &str = "policy.revoked-queued";
    let (mut route, _publication) = pinned_policy_route(POLICY, 0x5aa0).await;
    let project = route.assign.project_id.unwrap();
    let (invocation, before) = assigned_invocation(&mut route, 0x5aa2).await;
    assert_eq!(before["state"], json!("queued"));
    let id: InvocationId = invocation.parse().unwrap();
    let candidate = move |store: &UnleashStore| admission_candidate(store, id);
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    assert!(
        tokio::task::spawn_blocking(move || candidate(&store))
            .await
            .unwrap(),
        "the invocation is admissible while its policy version is active"
    );

    revoke_pinned_policy(&mut route, 0x5aa3, 2, POLICY).await;
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    assert!(
        !tokio::task::spawn_blocking(move || candidate(&store))
            .await
            .unwrap(),
        "a revoked version is never dispatched"
    );
    let after = route
        .client
        .query(&invocation_query(0x5aa4, project, &invocation))
        .await
        .unwrap()
        .result;
    assert_eq!(after["state"], json!("queued"));
    assert_eq!(after["attempts"], json!([]));
    finish(route).await;
}

// T-F012-018 / REQ-MODEL-018 — Un run sous `model_policy=forbidden` refuse l'affectation et la
// création d'agent depuis sa tâche avant tout effet, même pour une tâche matérialisée avant le
// refus d'activation.
#[tokio::test]
async fn forbidden_run_refuses_task_assignment_and_agent_creation_before_any_effect() {
    const OTHER_AGENT: AgentId = AgentId::from_u128(0x5ab0);
    let mut route = route().await;
    let task = legacy_forbidden_task(&route).await;
    let refused = [
        command(
            &route.assign,
            0x5ab1,
            "CreateAgent",
            OTHER_AGENT.as_uuid(),
            0,
            json!({"mission_id":MISSION,"mission_revision":1,"task_id":task,"task_revision":1}),
        ),
        command(
            &route.assign,
            0x5ab2,
            "AssignTask",
            task,
            1,
            json!({"agent_id":WORKER}),
        ),
    ];
    for envelope in &refused {
        assert!(
            matches!(
                route.client.send_command(envelope).await,
                Err(ClientError::Remote(error))
                    if error.code == ErrorCode::CapabilityDenied
                        && error.reason_code == Some(ReasonCode::ModelCallsForbidden)
                        && error.retry_class == RetryClass::Never
            ),
            "{envelope:?}"
        );
    }
    assert_eq!(ledger_counts(&route).await, (0, 0, 0));
    assert_eq!(
        agents_and_task_state(&route, task).await,
        (1, "ready".to_owned(), 1)
    );
    finish(route).await;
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
    assert_eq!(
        route
            .client
            .query(&read)
            .await
            .unwrap()
            .result
            .get("revision"),
        Some(&json!(0))
    );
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
            .cloned()
            .unwrap_or(Value::Null),
        json!(route.assign.project_id)
    );
    assert_eq!(binding["preferred_profile_ref"], user_profile);
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("finish user settings fixture")
        .await
        .unwrap();
}

// T-F003-002 — Bundle épinglé, mise en file et relecture avant admission.
#[tokio::test]
async fn queues_the_first_task_from_start_run_and_recovers_its_receipt() {
    let mut route = local_check_admission_route().await;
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
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let receipt_id = receipt.receipt_id;
    let invocation = result.to_owned();
    let hash = tokio::task::spawn_blocking(move || {
        store
            .read_snapshot(|db, _| {
                Ok(db.query_row(
                    "SELECT json_extract(payload_json, '$.effective_bundle_hash')
                     FROM events WHERE event_type='InvocationQueued' AND aggregate_type='invocation'
                       AND aggregate_id=?1 AND causation_receipt_id=?2",
                    rusqlite::params![invocation, receipt_id.to_string()],
                    |row| row.get::<_, String>(0),
                )?)
            })
            .unwrap()
    })
    .await
    .unwrap();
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

// T-F003-005 — Le reçu IPC déclenche la preuve d'éligibilité pour l'invocation affectée.
#[tokio::test]
async fn t_f003_005_assignment_ipc_publishes_eligibility_for_its_queued_invocation() {
    use std::time::{Duration, Instant};
    use unleash_store::AdmissionUnit;

    const POLICY: &str = "policy.admission-after-assignment";
    const OBSERVATION_TIMEOUT: Duration = Duration::from_secs(3);
    let mut route = route_with_role_policy(Some(POLICY)).await;
    let preferred = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    select_assignment_profile(&mut route, 0x5f03_0030, 0, &preferred).await;
    let limits = json!({
        "max_llm_calls": 0,
        "max_output_tokens": 0,
        "max_cost_microusd": 0,
        "max_duration_seconds": 60,
    });
    let publication = publish_policy_version(
        &mut route,
        0x5f03_0031,
        1,
        POLICY,
        &json!([preferred]),
        &limits,
    )
    .await;

    let (invocation, queued) = assigned_invocation(&mut route, 0x5f03_0032).await;
    assert_eq!(queued["state"], "queued");
    let id: InvocationId = invocation.parse().unwrap();
    let bundle_hash = queued["effective_bundle_hash"].as_str().unwrap();
    let bundle = stored_document(&route.daemon, bundle_hash).await;
    assert_eq!(bundle["limits"], limits);
    assert_eq!(
        bundle["role_model_policy"]["policy_version_ref"],
        json!(publication.result_ref.as_deref().unwrap())
    );
    assert_eq!(
        bundle["effective_model_policy"]["preferred_profile_ref"],
        preferred
    );

    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let (candidate, observations) = tokio::task::spawn_blocking(move || {
        let pool = store.global_execution_pool_id().unwrap();
        let deadline = Instant::now() + OBSERVATION_TIMEOUT;
        loop {
            let snapshot = store.execution_admission_snapshot(pool).unwrap();
            let candidate = snapshot
                .queued
                .into_iter()
                .find(|entry| entry.unit == AdmissionUnit::Invocation(id));
            let remaining = deadline.saturating_duration_since(Instant::now());
            if candidate
                .as_ref()
                .is_some_and(|entry| entry.eligibility_evidence.is_some())
                || remaining.is_zero()
            {
                break (candidate, snapshot.token.observations);
            }
            std::thread::sleep(remaining.min(Duration::from_millis(20)));
        }
    })
    .await
    .unwrap();
    finish(route).await;

    assert!(
        candidate
            .as_ref()
            .is_some_and(|entry| entry.eligibility_evidence.is_some()),
        "AssignTask yielded no eligibility evidence for {id} after {OBSERVATION_TIMEOUT:?}. Final scheduler candidate {candidate:?}, observation revision {observations}"
    );
}

// T-F003-005 — Le reçu arrive pendant l'observation, qui garde le permis IPC.
#[tokio::test]
async fn t_f003_005_assignment_observation_holds_its_ipc_mutation_permit() {
    use std::time::Duration;
    use unleash_store::{CutpointObserver, StoreCutpoint};
    use unleash_testkit::{Cutpoint, CutpointBarrier, CutpointController};

    struct PreparationCutpoint(CutpointController);

    impl CutpointObserver for PreparationCutpoint {
        fn hit(&self, point: StoreCutpoint) -> Result<(), StoreError> {
            if point == StoreCutpoint::C10aAfterPrepPin {
                self.0
                    .hit(Cutpoint::C10a)
                    .map_err(|error| StoreError::CutpointInjected {
                        cutpoint: Cutpoint::C10a.as_str().to_owned(),
                        message: error.to_string(),
                    })?;
            }
            Ok(())
        }
    }

    struct ReleaseObservationPause(Arc<CutpointBarrier>);

    impl Drop for ReleaseObservationPause {
        fn drop(&mut self) {
            self.0.release();
        }
    }

    const POLICY: &str = "policy.assignment-observation-backpressure";
    const WAIT: Duration = Duration::from_secs(3);
    let cutpoints = CutpointController::new();
    let config = DaemonConfig {
        max_in_flight_mutations: 1,
        store_overrides: crate::StoreOverrides {
            cutpoints: Some(Arc::new(PreparationCutpoint(cutpoints.clone()))),
            ..crate::StoreOverrides::default()
        },
        ..DaemonConfig::default()
    };
    let mut route = assignment_route(Some(POLICY), config, FIXTURE_SKILL).await;
    let preferred = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    select_assignment_profile(&mut route, 0x5f03_0040, 0, &preferred).await;
    publish_policy_version(
        &mut route,
        0x5f03_0041,
        1,
        POLICY,
        &json!([preferred]),
        &json!({
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_duration_seconds": 60,
        }),
    )
    .await;

    // AssignTask prepares the context and bundle before the observer prepares its evidence.
    let observation_hit = cutpoints.hit_count(Cutpoint::C10a) + 3;
    let pause = ReleaseObservationPause(
        cutpoints
            .arm_barrier_on_hit(Cutpoint::C10a, observation_hit, Duration::from_secs(10))
            .unwrap(),
    );
    let receipt = tokio::time::timeout(WAIT, route.client.send_command(&route.assign))
        .await
        .expect("AssignTask must answer independently of the paused observation")
        .unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    let barrier = Arc::clone(&pause.0);
    tokio::task::spawn_blocking(move || barrier.wait_arrived(1, WAIT))
        .await
        .unwrap()
        .expect("the observation must reach its preparation cutpoint");

    let while_paused = tokio::time::timeout(WAIT, route.client.send_command(&route.assign)).await;
    drop(pause);

    let semaphore = Arc::clone(&route.daemon.test_runtime_state().in_flight_mutations);
    let released = tokio::time::timeout(WAIT, semaphore.acquire_owned())
        .await
        .expect("finishing the observation must release the mutation permit")
        .unwrap();
    drop(released);
    let replay = tokio::time::timeout(WAIT, route.client.send_command(&route.assign))
        .await
        .unwrap()
        .unwrap();
    finish(route).await;

    let while_paused = while_paused.expect("a saturated mutation must answer without waiting");
    assert!(
        matches!(&while_paused, Err(ClientError::Remote(error))
            if error.code == ErrorCode::ResourceBusy
                && error.reason_code == Some(ReasonCode::Backpressure)),
        "the paused observation must retain the IPC permit, got {while_paused:?}"
    );
    assert_eq!(replay, receipt);
}

// T-F003-005 — La politique publiée à zéro appel rend les quotas fournisseur inapplicables.
#[tokio::test]
async fn t_f003_005_observes_eligibility_of_the_exact_queued_assignment() {
    use unleash_store::AdmissionUnit;

    const POLICY: &str = "policy.observed-eligibility";
    let mut route = route_with_role_policy(Some(POLICY)).await;
    let preferred = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    select_assignment_profile(&mut route, 0x5f03_0010, 0, &preferred).await;
    let bounds = json!({
        "max_llm_calls": 0,
        "max_output_tokens": 0,
        "max_cost_microusd": 0,
        "max_duration_seconds": 60,
    });
    let publication = publish_policy_version(
        &mut route,
        0x5f03_0011,
        1,
        POLICY,
        &json!([preferred]),
        &bounds,
    )
    .await;
    let (invocation, queued) = assigned_invocation_in_store(&mut route, 0x5f03_0012).await;
    assert_eq!(queued["state"], "queued");
    let id: InvocationId = invocation.parse().unwrap();
    let unit = AdmissionUnit::Invocation(id);
    let bundle_hash = queued["effective_bundle_hash"].as_str().unwrap();
    let bundle = stored_document(&route.daemon, bundle_hash).await;
    assert_eq!(bundle["limits"], bounds);
    assert_eq!(
        bundle["requested_model_profile_digest"],
        preferred["digest"]
    );
    assert_eq!(
        bundle["role_model_policy"]["policy_version_ref"],
        json!(publication.result_ref.as_deref().unwrap())
    );
    // La version 2 reste disponible pendant la vérification de la version 1 épinglée.
    configure_profile(&mut route.client, &route.assign, PROFILE, 1).await;
    let before = queued_observation_snapshot(&route.daemon, id).await;
    let initial = before
        .queued
        .iter()
        .find(|entry| entry.unit == unit)
        .unwrap();
    assert_eq!(initial.eligibility_evidence, None);

    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let profile_digest: Sha256Digest = preferred["digest"].as_str().unwrap().parse().unwrap();
    assert_eligibility_requires_pinned_profile_object(&route.daemon, &store, id, profile_digest)
        .await;
    let blocked = queued_observation_snapshot(&route.daemon, id).await;
    assert_eq!(blocked.token.observations, before.token.observations);

    let evidence: Option<Uuid> = route
        .daemon
        .observe_invocation_admission_eligibility(id)
        .await
        .unwrap();
    let evidence = evidence.expect("the restored exact profile and active policy are observable");
    let after = queued_observation_snapshot(&route.daemon, id).await;
    let confirmed = after
        .queued
        .iter()
        .find(|entry| entry.unit == unit)
        .unwrap();
    assert_eq!(confirmed.revision, initial.revision);
    assert_eq!(confirmed.eligibility_evidence, Some(evidence));
    assert!(after.token.observations.as_u64() > blocked.token.observations.as_u64());
    drop(store);
    let proof = eligibility_document(&route.daemon, &after, id, evidence).await;
    assert_eq!(proof["invocation_id"], json!(id));
    assert_eq!(proof["effective_bundle_hash"], json!(bundle_hash));
    for field in [
        "requested_model_profile_version_id",
        "requested_model_profile_digest",
        "allowed_model_policy_hash",
    ] {
        assert_eq!(proof[field], bundle[field]);
    }

    revoke_pinned_policy(&mut route, 0x5f03_0013, 2, POLICY).await;
    let revoked: Option<Uuid> = route
        .daemon
        .observe_invocation_admission_eligibility(id)
        .await
        .unwrap();
    assert_eq!(revoked, None);
    let blocked = queued_observation_snapshot(&route.daemon, id).await;
    assert_eq!(blocked.token.observations, after.token.observations);
    assert!(
        !blocked
            .queued
            .iter()
            .any(|entry| entry.unit == unit && entry.eligibility_evidence.is_some())
    );
    finish(route).await;
}

async fn assert_eligibility_requires_pinned_profile_object(
    daemon: &DaemonHandle,
    store: &UnleashStore,
    id: InvocationId,
    profile_digest: Sha256Digest,
) {
    let record = store.object_record(profile_digest).unwrap();
    let path = store.config().artifacts_dir.join(record.relative_path);
    let withheld = path.with_extension("withheld");
    std::fs::rename(&path, &withheld).unwrap();
    let unavailable = daemon.observe_invocation_admission_eligibility(id).await;
    std::fs::rename(&withheld, &path).unwrap();
    let unavailable: Option<Uuid> = unavailable.unwrap();
    assert_eq!(unavailable, None);
}

// T-F003-005 — Le snapshot écarte une preuve dont le profil n'est plus retenu.
#[tokio::test]
async fn t_f003_005_scheduler_rejects_proof_after_profile_reference_retirement() {
    use unleash_store::AdmissionUnit;

    const POLICY: &str = "policy.retained-eligibility";
    let mut route = route_with_role_policy(Some(POLICY)).await;
    let preferred = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    select_assignment_profile(&mut route, 0x5f03_0020, 0, &preferred).await;
    publish_policy_version(
        &mut route,
        0x5f03_0021,
        1,
        POLICY,
        &json!([preferred]),
        &json!({
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_duration_seconds": 60,
        }),
    )
    .await;
    let (invocation, queued) = assigned_invocation_in_store(&mut route, 0x5f03_0022).await;
    let id: InvocationId = invocation.parse().unwrap();
    let unit = AdmissionUnit::Invocation(id);
    let bundle_hash = queued["effective_bundle_hash"].as_str().unwrap();
    let bundle = stored_document(&route.daemon, bundle_hash).await;
    let profile_digest: Sha256Digest = bundle["requested_model_profile_digest"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let evidence = route
        .daemon
        .observe_invocation_admission_eligibility(id)
        .await
        .unwrap()
        .expect("the assigned profile is retained before the fixture change");
    let before = queued_observation_snapshot(&route.daemon, id).await;
    let observed = before
        .queued
        .iter()
        .find(|entry| entry.unit == unit)
        .unwrap();
    assert_eq!(observed.eligibility_evidence, Some(evidence));

    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    tokio::task::spawn_blocking(move || {
        // AssignTask creates this reference without returning a producer handle.
        let retired = store
            .execute_in_writer_tx(WriteCriticality::Normal, move |db, _| {
                Ok(db.execute(
                    "UPDATE object_references
                        SET state='tombstone',tombstone_reason='assignment profile reference retired'
                      WHERE owner_kind='invocation' AND owner_id=?1
                        AND source_field='requested_model_profile_version_id'
                        AND object_hash=?2 AND state='live'",
                    rusqlite::params![invocation, profile_digest.to_string()],
                )?)
            })
            .unwrap();
        assert_eq!(retired, 1);
        drop(store.read_verified_object_bytes(profile_digest).unwrap());
    })
    .await
    .unwrap();

    let after = queued_observation_snapshot(&route.daemon, id).await;
    finish(route).await;
    let applicable = after
        .queued
        .iter()
        .find(|entry| entry.unit == unit)
        .and_then(|entry| entry.eligibility_evidence);
    assert_eq!(
        applicable, None,
        "eligibility survived profile reference retirement (source revision {} -> {})",
        before.source_revision, after.source_revision
    );
}

async fn queued_observation_snapshot(
    daemon: &DaemonHandle,
    id: InvocationId,
) -> unleash_store::ExecutionAdmissionSnapshot {
    let store = Arc::clone(&daemon.test_runtime_state().store);
    tokio::task::spawn_blocking(move || {
        let pool = store.global_execution_pool_id().unwrap();
        assert_eq!(
            store
                .read_snapshot(|db, _| Ok(invocation_admission_counts(db, id, pool)?))
                .unwrap(),
            ("queued".to_owned(), 0, 0, 0)
        );
        store.execution_admission_snapshot(pool).unwrap()
    })
    .await
    .unwrap()
}

async fn eligibility_document(
    daemon: &DaemonHandle,
    snapshot: &unleash_store::ExecutionAdmissionSnapshot,
    id: InvocationId,
    evidence: Uuid,
) -> Value {
    let candidate = snapshot
        .queued
        .iter()
        .find(|candidate| candidate.unit == unleash_store::AdmissionUnit::Invocation(id))
        .unwrap();
    let binding = format!(
        "execution-eligibility:v1:agent_invocation:{id}:{}:{}:{}:{}",
        candidate.revision,
        snapshot.authority_generation,
        snapshot.daemon_epoch,
        snapshot.source_revision
    );
    let hash: String = daemon
        .test_runtime_state()
        .store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT e.object_hash FROM evidence e
                 JOIN admission_eligibility_observations a USING(evidence_id)
                 JOIN object_references r ON r.object_hash=e.object_hash
                       AND r.owner_kind='evidence' AND r.owner_id=e.evidence_id AND r.state='live'
                 WHERE e.evidence_id=?1 AND e.snapshot_ref=?2 AND e.kind='observation'
                       AND a.urgency='ordinary'",
                rusqlite::params![evidence.to_string(), binding],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    stored_document(daemon, &hash).await
}

async fn assert_empty_effect_observation(
    route: &Route,
    snapshot: &unleash_store::ExecutionAdmissionSnapshot,
    id: InvocationId,
    evidence: Uuid,
    bundle_hash: &str,
) {
    let bundle = stored_document(&route.daemon, bundle_hash).await;
    let project = route.assign.project_id.unwrap();
    assert_eq!(
        bundle["model_selection_binding"]["skill_ref"],
        json!({"skill_id":LOCAL_CHECK_SKILL,"skill_version":1,
            "skill_scope":{"kind":"project","owner_id":project}})
    );
    assert_eq!(
        bundle["contract_version_ids"],
        json!(["local-check-contract-v1"])
    );
    let proof = eligibility_document(&route.daemon, snapshot, id, evidence).await;
    assert_eq!(proof["invocation_id"], json!(id));
    assert_eq!(proof["effective_bundle_hash"], json!(bundle_hash));
    assert_eq!(
        proof.get("billable_effects"),
        Some(&json!([])),
        "the retained observation must attest the empty billable effect list"
    );
}

// T-F003-005 — Tour nominal avec l'observation d'éligibilité retenue.
#[tokio::test]
async fn t_f003_005_daemon_turn_admits_the_queued_assignment() {
    use crate::execution_scheduler::ExecutionSchedulingInputs;
    use unleash_store::{AdmissionOutcome, AdmissionUnit};

    let mut route = local_check_admission_route().await;
    let (invocation, queued) = assigned_invocation_in_store(&mut route, 0x5f03_0005).await;
    assert_eq!(queued["state"], "queued");
    let id: InvocationId = invocation.parse().unwrap();
    let unit = AdmissionUnit::Invocation(id);
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let setup_store = Arc::clone(&store);
    let (pool, token) = tokio::task::spawn_blocking(move || {
        let pool = setup_store.global_execution_pool_id().unwrap();
        let before = setup_store.execution_admission_snapshot(pool).unwrap();
        let snapshot = observe_queued_assignment(&setup_store, &before, id);
        assert!(!snapshot.pool.admissions_frozen);
        assert!(snapshot.pool.current_occupation < snapshot.pool.effective_limit);
        assert_eq!(
            setup_store
                .read_snapshot(|db, _| Ok(invocation_admission_counts(db, id, pool)?))
                .unwrap(),
            ("queued".to_owned(), 0, 0, 0)
        );
        (pool, snapshot.token)
    })
    .await
    .unwrap();

    let mut inputs = ExecutionSchedulingInputs::default();
    inputs.budgets.insert(unit, Vec::new());
    let outcome: AdmissionOutcome = route
        .daemon
        .run_invocation_admission_turn(pool, token, inputs)
        .await
        .unwrap();
    let AdmissionOutcome::Admitted(commit) = outcome else {
        panic!("the ready invocation should be admitted in the available slot");
    };
    assert_eq!(commit.unit, unit);
    let _ = admitted_invocation_event_payload(store, id, pool, &commit).await;
    finish(route).await;
}

// T-F003-005 — Relie la preuve publiée après AssignTask au tour explicite du banc.
#[tokio::test]
async fn t_f003_005_daemon_turn_admits_ipc_observed_assignment() {
    use std::time::Duration;

    use crate::execution_scheduler::ExecutionSchedulingInputs;
    use unleash_store::{AdmissionOutcome, AdmissionUnit};

    const POLICY: &str = "policy.observed-admission-turn";
    const OBSERVATION_TIMEOUT: Duration = Duration::from_secs(3);
    let mut route =
        assignment_route(Some(POLICY), DaemonConfig::default(), LOCAL_CHECK_SKILL).await;
    let preferred = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    select_assignment_profile(&mut route, 0x5f03_0050, 0, &preferred).await;
    publish_policy_version(
        &mut route,
        0x5f03_0051,
        1,
        POLICY,
        &json!([preferred]),
        &json!({
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_duration_seconds": 60,
        }),
    )
    .await;

    let (invocation, queued) = assigned_invocation(&mut route, 0x5f03_0052).await;
    assert_eq!(queued["state"], "queued");
    assert_eq!(queued["attempts"], json!([]));
    let id: InvocationId = invocation.parse().unwrap();
    let unit = AdmissionUnit::Invocation(id);
    let (snapshot, evidence) = tokio::time::timeout(OBSERVATION_TIMEOUT, async {
        let mut poll = tokio::time::interval(Duration::from_millis(20));
        loop {
            poll.tick().await;
            let snapshot = queued_observation_snapshot(&route.daemon, id).await;
            let evidence = snapshot
                .queued
                .iter()
                .find(|candidate| candidate.unit == unit && candidate.queued_at.is_some())
                .and_then(|candidate| candidate.eligibility_evidence);
            if let Some(evidence) = evidence {
                break (snapshot, evidence);
            }
        }
    })
    .await
    .expect("AssignTask must publish eligibility for its queued invocation");
    let pool = snapshot.pool.pool_id;
    assert!(!snapshot.pool.admissions_frozen);
    assert!(snapshot.pool.current_occupation < snapshot.pool.effective_limit);

    let bundle_hash = queued["effective_bundle_hash"].as_str().unwrap();
    assert_empty_effect_observation(&route, &snapshot, id, evidence, bundle_hash).await;
    let mut inputs = ExecutionSchedulingInputs::default();
    inputs.budgets.insert(unit, Vec::new());
    let outcome = route
        .daemon
        .run_invocation_admission_turn(pool, snapshot.token, inputs)
        .await
        .unwrap();
    let AdmissionOutcome::Admitted(commit) = outcome else {
        panic!("the tracked turn must admit the observed invocation");
    };
    assert_eq!(commit.unit, unit);
    let attempt_id = commit.attempt_id.unwrap();
    let project = route.assign.project_id.unwrap();
    let projection = route
        .client
        .query(&invocation_query(0x5f03_0053, project, &invocation))
        .await
        .unwrap()
        .result;
    assert_eq!(projection["invocation_id"], json!(id));
    assert_eq!(projection["state"], "admitted");
    let [attempt] = projection["attempts"].as_array().unwrap().as_slice() else {
        panic!("GetInvocation must expose exactly one attempt");
    };
    assert_eq!(attempt["attempt_id"], json!(attempt_id));
    assert_eq!(attempt["ordinal"], 1);
    assert_eq!(attempt["state"], "admitted");

    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let payload = admitted_invocation_event_payload(store, id, pool, &commit).await;
    assert_eq!(payload["eligibility_evidence_id"], json!(evidence));
    finish(route).await;
}

// T-F003-005 — Un plan vide exige une preuve d'absence d'effet facturable.
#[tokio::test]
async fn t_f003_005_daemon_turn_refuses_unattested_empty_effect_budget() {
    use crate::execution_scheduler::ExecutionSchedulingInputs;
    use crate::worker_launch::WorkerLaunchError;
    use unleash_store::AdmissionUnit;

    const POLICY: &str = "policy.unattested-empty-effect-budget";
    let mut route = route_with_role_policy(Some(POLICY)).await;
    let preferred = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    select_assignment_profile(&mut route, 0x5f03_0060, 0, &preferred).await;
    let bounds = json!({
        "max_llm_calls": 0,
        "max_output_tokens": 0,
        "max_cost_microusd": 0,
        "max_duration_seconds": 60,
    });
    publish_policy_version(
        &mut route,
        0x5f03_0061,
        1,
        POLICY,
        &json!([preferred]),
        &bounds,
    )
    .await;
    let (invocation, queued) = assigned_invocation_in_store(&mut route, 0x5f03_0062).await;
    assert_eq!(queued["state"], "queued");
    assert_eq!(queued["attempts"], json!([]));
    let id: InvocationId = invocation.parse().unwrap();
    let unit = AdmissionUnit::Invocation(id);
    let bundle_hash = queued["effective_bundle_hash"].as_str().unwrap();
    let bundle = stored_document(&route.daemon, bundle_hash).await;
    assert_eq!(bundle["limits"], bounds);

    let evidence = route
        .daemon
        .observe_invocation_admission_eligibility(id)
        .await
        .unwrap()
        .expect("the invocation is eligible before budgeting its effects");
    let snapshot = queued_observation_snapshot(&route.daemon, id).await;
    let pool = snapshot.pool.pool_id;
    assert!(!snapshot.pool.admissions_frozen);
    assert!(snapshot.pool.current_occupation < snapshot.pool.effective_limit);
    let [candidate] = snapshot.queued.as_slice() else {
        panic!("the fixture must queue exactly one candidate");
    };
    assert_eq!(candidate.unit, unit);
    assert!(candidate.queued_at.is_some());
    assert_eq!(candidate.eligibility_evidence, Some(evidence));

    // Zéro appel modèle et une liste vide laissent les effets métier sans preuve.
    let mut inputs = ExecutionSchedulingInputs::default();
    inputs.budgets.insert(unit, Vec::new());
    let outcome = route
        .daemon
        .run_invocation_admission_turn(pool, snapshot.token, inputs)
        .await;

    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let (counts, reservations) = tokio::task::spawn_blocking(move || {
        store
            .read_snapshot(|db, _| {
                let counts = invocation_admission_counts(db, id, pool)?;
                let reservations: (i64, i64) = db.query_row(
                    "SELECT (SELECT COUNT(*) FROM capacity_reservations
                             WHERE owner_type = 'agent_invocation' AND owner_id = ?1),
                            (SELECT COUNT(*) FROM budget_reservations
                             JOIN actions USING(action_id) WHERE actions.invocation_id = ?1)",
                    [id.to_string()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                Ok((counts, reservations))
            })
            .unwrap()
    })
    .await
    .unwrap();
    finish(route).await;
    assert_eq!(
        counts,
        ("queued".to_owned(), 0, 0, 0),
        "unattested empty plan committed an admission: {outcome:?}"
    );
    assert_eq!(reservations, (0, 0));
    assert!(
        matches!(
            &outcome,
            Err(WorkerLaunchError::Admission(
                StoreError::EvidenceUnavailable(_)
            ))
        ),
        "expected missing effects evidence, got {outcome:?}"
    );
}

struct QueuedAssignmentObservation {
    invocation: InvocationId,
    evidence: Uuid,
    bundle_hash: String,
}

struct ObservedAssignmentPair {
    route: Route,
    older: QueuedAssignmentObservation,
    ready: QueuedAssignmentObservation,
    snapshot: unleash_store::ExecutionAdmissionSnapshot,
}

async fn observed_assignment_pair(companion: CompanionWorkflow) -> ObservedAssignmentPair {
    use unleash_domain::AdmissionClass;
    use unleash_store::AdmissionUnit;

    let clock = unleash_testkit::ManualClock::default();
    let config = DaemonConfig {
        store_overrides: crate::StoreOverrides {
            clock: Some(Arc::new(clock.clone())),
            ..crate::StoreOverrides::default()
        },
        ..DaemonConfig::default()
    };
    let (mut route, older_command) =
        local_check_admission_with_companion(config, Some(companion)).await;
    let (older, older_projection) =
        commit_queued_assignment(&mut route, older_command.unwrap(), 0x5f03_0085).await;
    clock.advance_ms(1);
    let (ready, ready_projection) = assigned_invocation_in_store(&mut route, 0x5f03_0086).await;
    assert_eq!(ready_projection["state"], "queued");
    assert_eq!(ready_projection["attempts"], json!([]));
    let older: InvocationId = older.parse().unwrap();
    let ready: InvocationId = ready.parse().unwrap();
    let older_unit = AdmissionUnit::Invocation(older);
    let ready_unit = AdmissionUnit::Invocation(ready);
    let before = queued_observation_snapshot(&route.daemon, older).await;
    let observed_store = Arc::clone(&route.daemon.test_runtime_state().store);
    let snapshot = tokio::task::spawn_blocking(move || {
        let after_older = observe_queued_assignment(&observed_store, &before, older);
        let after_ready = observe_queued_assignment(&observed_store, &after_older, ready);
        if after_older.source_revision == after_ready.source_revision {
            after_ready
        } else {
            // Renew via the observer. The first document is already live in the CAS.
            let renewed = observe_queued_assignment(&observed_store, &after_ready, older);
            assert_eq!(renewed.source_revision, after_ready.source_revision);
            renewed
        }
    })
    .await
    .unwrap();
    let [left, right] = snapshot.queued.as_slice() else {
        panic!("the fixture must queue exactly these two assignments");
    };
    let (first, second) = if left.unit == older_unit {
        (left, right)
    } else {
        (right, left)
    };
    assert_eq!((first.unit, second.unit), (older_unit, ready_unit));
    assert_eq!(first.project_id, second.project_id);
    assert_eq!(
        (first.class, second.class),
        (AdmissionClass::Work, AdmissionClass::Work)
    );
    assert!(first.queued_at.unwrap() < second.queued_at.unwrap());
    assert!(!snapshot.pool.admissions_frozen);
    assert_eq!(snapshot.pool.current_occupation, 0);
    assert!(snapshot.pool.effective_limit > 0);

    ObservedAssignmentPair {
        route,
        older: QueuedAssignmentObservation {
            invocation: older,
            evidence: first.eligibility_evidence.unwrap(),
            bundle_hash: older_projection["effective_bundle_hash"]
                .as_str()
                .unwrap()
                .to_owned(),
        },
        ready: QueuedAssignmentObservation {
            invocation: ready,
            evidence: second.eligibility_evidence.unwrap(),
            bundle_hash: ready_projection["effective_bundle_hash"]
                .as_str()
                .unwrap()
                .to_owned(),
        },
        snapshot,
    }
}

// T-F003-005 — Une affectation sans inventaire ne doit pas bloquer la suivante.
#[tokio::test]
async fn t_f003_005_daemon_turn_skips_unattested_assignment_for_ready_assignment() {
    let ObservedAssignmentPair {
        route,
        older,
        ready,
        snapshot,
    } = observed_assignment_pair(CompanionWorkflow::Unattested).await;
    let proof =
        eligibility_document(&route.daemon, &snapshot, older.invocation, older.evidence).await;
    assert_eq!(proof["invocation_id"], json!(older.invocation));
    assert_eq!(proof["effective_bundle_hash"], json!(older.bundle_hash));
    assert!(proof.get("billable_effects").is_none());
    assert_empty_effect_observation(
        &route,
        &snapshot,
        ready.invocation,
        ready.evidence,
        &ready.bundle_hash,
    )
    .await;
    assert_pair_admission(route, &snapshot, older.invocation, &ready).await;
}

// T-F003-005 — Retirer un manifeste invalide l'admission de son seul propriétaire.
#[tokio::test]
async fn t_f003_005_daemon_turn_skips_assignment_with_retired_plan_reference() {
    let ObservedAssignmentPair {
        route,
        older,
        ready,
        snapshot: before,
    } = observed_assignment_pair(CompanionWorkflow::LocalCheck).await;
    for assignment in [&older, &ready] {
        assert_empty_effect_observation(
            &route,
            &before,
            assignment.invocation,
            assignment.evidence,
            &assignment.bundle_hash,
        )
        .await;
    }
    retire_companion_plan_reference(&route.daemon).await;
    let after = queued_observation_snapshot(&route.daemon, older.invocation).await;
    assert_eq!(after.token, before.token);
    assert_eq!(after.queued, before.queued);
    assert_pair_admission(route, &after, older.invocation, &ready).await;
}

async fn retire_companion_plan_reference(daemon: &DaemonHandle) {
    let store = Arc::clone(&daemon.test_runtime_state().store);
    tokio::task::spawn_blocking(move || {
        // CreateRun does not expose the producer handle for its manifest reference.
        let (retired, ready_hash) = store
            .execute_in_writer_tx(WriteCriticality::Normal, |db, _| {
                let live_plan = |run: RunId| -> rusqlite::Result<(String, String)> {
                    db.query_row(
                        "SELECT r.reference_id, w.effective_bundle_hash FROM workflow_runs w
                         JOIN object_references r
                           ON r.owner_kind='workflow_run' AND r.owner_id=w.run_id
                          AND r.source_field='effective_bundle_hash' AND r.state='live'
                          AND r.object_hash=w.effective_bundle_hash
                         JOIN object_records o ON o.object_hash=r.object_hash AND o.state='live'
                         WHERE w.run_id=?1",
                        [run.to_string()],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                };
                let (older_ref, older_hash) = live_plan(COMPANION_RUN)?;
                let ready = live_plan(workflow_run::RUN)?;
                let retired = db.execute(
                    "UPDATE object_references
                     SET state='tombstone', tombstone_reason='run plan reference retired'
                     WHERE reference_id=?1 AND owner_kind='workflow_run' AND owner_id=?2
                       AND source_field='effective_bundle_hash' AND object_hash=?3 AND state='live'",
                    rusqlite::params![older_ref, COMPANION_RUN.to_string(), older_hash],
                )?;
                assert_eq!(live_plan(workflow_run::RUN)?, ready);
                Ok((retired, ready.1))
            })
            .unwrap();
        assert_eq!(retired, 1);
        drop(store.read_verified_object_bytes(ready_hash.parse().unwrap()).unwrap());
    })
    .await
    .unwrap();
}

async fn assert_pair_admission(
    route: Route,
    snapshot: &unleash_store::ExecutionAdmissionSnapshot,
    older: InvocationId,
    ready: &QueuedAssignmentObservation,
) {
    use crate::execution_scheduler::ExecutionSchedulingInputs;
    use unleash_store::{AdmissionOutcome, AdmissionUnit};

    let pool = snapshot.pool.pool_id;
    let older_unit = AdmissionUnit::Invocation(older);
    let ready_unit = AdmissionUnit::Invocation(ready.invocation);
    let mut inputs = ExecutionSchedulingInputs::default();
    inputs.budgets.insert(older_unit, Vec::new());
    inputs.budgets.insert(ready_unit, Vec::new());
    let outcome = route
        .daemon
        .run_invocation_admission_turn(pool, snapshot.token, inputs)
        .await;
    let Ok(AdmissionOutcome::Admitted(commit)) = outcome else {
        finish(route).await;
        panic!("the turn must admit the later assignment with evidence: {outcome:?}");
    };
    assert_eq!(commit.unit, ready_unit);
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let payload =
        admitted_invocation_event_payload(Arc::clone(&store), ready.invocation, pool, &commit)
            .await;
    assert_eq!(payload["eligibility_evidence_id"], json!(ready.evidence));
    assert_eq!(payload["lease_id"], json!(commit.lease.lease_id));
    assert_skipped_assignment_resources(store, older, ready.invocation, pool, &commit).await;
    finish(route).await;
}

async fn assert_skipped_assignment_resources(
    store: Arc<UnleashStore>,
    older: InvocationId,
    ready: InvocationId,
    pool: unleash_domain::PoolId,
    commit: &unleash_store::AdmissionCommit,
) {
    let lease_id = commit.lease.lease_id;
    tokio::task::spawn_blocking(move || {
        store
            .read_snapshot(|db, _| {
                // The third counter is the shared pool occupation, including the later unit.
                assert_eq!(
                    invocation_admission_counts(db, older, pool)?,
                    ("queued".to_owned(), 0, 1, 0)
                );
                let mut query = db.prepare(
                    "SELECT owner_id, lease_id, state FROM resource_leases
                     WHERE resource_kind = 'execution' AND owner_type = 'agent_invocation'
                       AND owner_id IN (?1, ?2)",
                )?;
                let leases = query
                    .query_map(
                        rusqlite::params![older.to_string(), ready.to_string()],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                            ))
                        },
                    )?
                    .collect::<Result<Vec<_>, _>>()?;
                assert_eq!(
                    leases,
                    [(ready.to_string(), lease_id.to_string(), "held".to_owned())]
                );
                let counts: (i64, i64, i64, i64) = db.query_row(
                    "SELECT (SELECT COUNT(*) FROM capacity_reservations
                             WHERE owner_type = 'agent_invocation' AND owner_id = ?1),
                            (SELECT COUNT(*) FROM capacity_reservations
                             WHERE owner_type = 'agent_invocation' AND owner_id = ?2),
                            (SELECT COUNT(*) FROM budget_reservations),
                            (SELECT COUNT(*) FROM events
                             WHERE aggregate_type = 'invocation' AND aggregate_id = ?1)",
                    rusqlite::params![older.to_string(), ready.to_string()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )?;
                assert_eq!(counts, (0, 1, 0, 1));
                Ok(())
            })
            .unwrap();
    })
    .await
    .unwrap();
}

/// Relit ensemble la tentative, sa place et l'événement engagé au curseur annoncé.
async fn admitted_invocation_event_payload(
    store: Arc<UnleashStore>,
    id: InvocationId,
    pool: unleash_domain::PoolId,
    commit: &unleash_store::AdmissionCommit,
) -> Value {
    let attempt_id = commit.attempt_id.unwrap();
    let reservation_id = commit.reservation_id;
    let cursor = commit.event_cursor;
    tokio::task::spawn_blocking(move || {
        store
            .read_snapshot(|db, _| {
                assert_eq!(
                    invocation_admission_counts(db, id, pool)?,
                    ("admitted".to_owned(), 1, 1, 1)
                );
                let (stream, sequence, payload): (String, i64, String) = db.query_row(
                    "SELECT e.stream_id, e.sequence, e.payload_json
                     FROM invocation_attempts a
                     JOIN execution_reservation_owners o
                         ON o.invocation_id = a.invocation_id AND o.attempt_id = a.attempt_id
                     JOIN capacity_reservations r ON r.reservation_id = o.reservation_id
                     JOIN events e ON e.aggregate_id = a.invocation_id
                     WHERE a.invocation_id = ?1 AND a.attempt_id = ?2
                       AND a.ordinal = 1 AND a.state = 'admitted' AND a.process_id IS NULL
                       AND r.pool_id = ?3 AND r.reservation_id = ?4 AND r.state = 'held'
                       AND e.aggregate_type = 'invocation' AND e.event_type = 'InvocationAdmitted'",
                    rusqlite::params![
                        id.to_string(),
                        attempt_id.to_string(),
                        pool.to_string(),
                        reservation_id.to_string(),
                    ],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
                assert_eq!(stream, cursor.stream_id.to_string());
                assert_eq!(u64::try_from(sequence).unwrap(), cursor.sequence.as_u64());
                let payload: Value = serde_json::from_str(&payload).unwrap();
                assert_eq!(payload["attempt_id"], json!(attempt_id));
                assert_eq!(payload["reservation_id"], json!(reservation_id));
                Ok(payload)
            })
            .unwrap()
    })
    .await
    .unwrap()
}

/// État de l'invocation, nombre de tentatives, occupation du pool et événements d'admission.
fn invocation_admission_counts(
    db: &rusqlite::Connection,
    id: InvocationId,
    pool: unleash_domain::PoolId,
) -> rusqlite::Result<(String, i64, i64, i64)> {
    db.query_row(
        "SELECT i.state,
                (SELECT COUNT(*) FROM invocation_attempts WHERE invocation_id = i.invocation_id),
                (SELECT COALESCE(SUM(amount), 0) FROM capacity_reservations
                 WHERE pool_id = ?2 AND state IN ('held', 'reconciling')),
                (SELECT COUNT(*) FROM events WHERE aggregate_type = 'invocation'
                 AND aggregate_id = i.invocation_id AND event_type = 'InvocationAdmitted')
         FROM invocations i WHERE i.invocation_id = ?1",
        rusqlite::params![id.to_string(), pool.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )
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
    admit_with_retained_observation(store, &snapshot, id);
}

fn observe_queued_assignment(
    store: &UnleashStore,
    before: &unleash_store::ExecutionAdmissionSnapshot,
    id: InvocationId,
) -> unleash_store::ExecutionAdmissionSnapshot {
    use unleash_store::AdmissionUnit;

    let unit = AdmissionUnit::Invocation(id);
    let previous = before
        .queued
        .iter()
        .find(|candidate| candidate.unit == unit)
        .unwrap();
    assert_eq!(previous.eligibility_evidence, None);
    let evidence = store
        .observe_invocation_admission_eligibility(id)
        .unwrap()
        .expect("the queued local check must have retained eligibility");
    let observed = store
        .execution_admission_snapshot(before.pool.pool_id)
        .unwrap();
    let candidate = observed
        .queued
        .iter()
        .find(|candidate| candidate.unit == unit)
        .unwrap();
    assert_eq!(candidate.revision, previous.revision);
    assert_eq!(candidate.queued_at, previous.queued_at);
    assert!(candidate.queued_at.is_some());
    assert_eq!(candidate.eligibility_evidence, Some(evidence));
    assert!(observed.token.observations > before.token.observations);
    observed
}

fn admit_with_retained_observation(
    store: &UnleashStore,
    before: &unleash_store::ExecutionAdmissionSnapshot,
    id: InvocationId,
) {
    use unleash_store::{AdmissionOutcome, AdmissionUnit};

    let pool = before.pool.pool_id;
    let unit = AdmissionUnit::Invocation(id);
    let observed = observe_queued_assignment(store, before, id);
    let mut inputs = crate::execution_scheduler::ExecutionSchedulingInputs::default();
    inputs.budgets.insert(unit, Vec::new());
    let (admitted, _) =
        crate::execution_scheduler::schedule_execution(store, pool, observed.token, inputs)
            .unwrap();
    assert!(matches!(admitted, AdmissionOutcome::Admitted(commit) if commit.unit==unit));
    let after = store.execution_admission_snapshot(pool).unwrap();
    assert_eq!(after.pool.current_occupation, 1);
    assert_eq!(
        after
            .active
            .iter()
            .filter(|active| active.unit == unit)
            .count(),
        1
    );
    let (repeated, _) = crate::execution_scheduler::schedule_execution(
        store,
        pool,
        after.token,
        crate::execution_scheduler::ExecutionSchedulingInputs::default(),
    )
    .unwrap();
    assert!(matches!(repeated, AdmissionOutcome::Unchanged));
    assert_eq!(
        store.execution_pool_state(pool).unwrap().current_occupation,
        1
    );
}

// T-F003-002 — Refus d'une empreinte divergente pour le profil exact.
#[tokio::test]
async fn refuses_a_bundle_profile_digest_that_differs_from_its_configured_version() {
    let route = route().await;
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
