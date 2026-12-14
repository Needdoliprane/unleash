// SPDX-License-Identifier: Apache-2.0
//! IPC qualification of the first task's published context and assignment.

use std::{
    os::unix::fs::PermissionsExt,
    sync::Arc,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_domain::{
    ActorId, AgentId, CommandId, InvocationId, MissionId, RequestId, Revision, Sha256Digest,
    TimestampMs,
};
use unleash_platform::{current_boot_identity, effective_uid};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, ProtocolVersion, QueryEnvelope,
    ReasonCode, ReceiptState, canonical_sha256,
};
use unleash_store::{
    AdmissionSnapshotToken, CallerAuthority, ExecutionAdmissionSnapshot, InitialContextPlan,
    PreparedTaskAssignment, StoreConfig, StoreError, UnleashStore,
};
use unleash_testkit::ManualClock;
use uuid::Uuid;

use crate::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon, workflow_run};

const WORKER: AgentId = AgentId::from_u128(0x5980);
const MISSION: MissionId = MissionId::from_u128(0x5981);
const PROFILE: Uuid = Uuid::from_u128(0x5982);
const MANIFEST: Uuid = Uuid::from_u128(0x5983);
const LOCAL_CHECK_SKILL: &str = "skill.fixture.local-check";
const LOCAL_CHECK_ROLE: &str = "role.fixture.local-check";
const PAIR_POLICY: &str = "policy.local-check-admission";

fn seed(mut config: StoreConfig, closed_role: bool) -> (CommandEnvelope, CallerAuthority) {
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
            if closed_role {
                workflow["bindings"] = json!({
                    "developer": {"mode":"fixed","role":{"id":LOCAL_CHECK_ROLE,"version":1}}
                });
                *workflow
                    .pointer_mut("/body/inputs")
                    .expect("workflow fixture must define task inputs") = json!({});
                *workflow
                    .pointer_mut("/completion/success_when")
                    .expect("workflow fixture must define its success condition") =
                    json!({"op":"eq","path":"/results/develop/outputs/checked","value":true});
            }
        },
    );
    if closed_role {
        let scope = json!({"kind":"project","owner_id":command.project_id.unwrap()});
        publish_local_check_role(&fixture, caller.actor_id.as_str(), &scope);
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

fn publish_local_check_role(fixture: &workflow_run::Fixture, principal: &str, scope: &Value) {
    let skill = json!({"id":LOCAL_CHECK_SKILL,"version":1,"scope":scope});
    let contract = publish_local_check_skill(fixture, principal, scope);
    workflow_run::publish_fixture_version(
        fixture,
        principal,
        "role",
        LOCAL_CHECK_ROLE,
        "local-check-role-v1",
        &json!({
            "schema_version":"unleash.role.v1","role_id":LOCAL_CHECK_ROLE,"version":1,"level":"N",
            "scope":scope,"entry_skill":skill,"skills":[skill],"contracts":[contract],
            "name":"Local check","objective":"Check the local result.",
            "responsibilities":["Validate the result schema."],"requested_capabilities":[],
            "model_policy":{"policy_ref":{"id":PAIR_POLICY,"version":1},
                "required_capabilities":[],"fallback_allowed":false},
            "permission_constraints":{"max_scope_kind":"project","allow_cross_repository":false,
                "allow_delegation":false},
            "scope_policy":{"assignment_required":true,"paths_mode":"explicit","worktree_required":false},
            "context_policy":{"allowed_sources":["mission"],"max_input_tokens":32,"include_private_reasoning":false},
            "provenance":{"author":principal,"discovery_receipt_id":"local-check-role-v1-discovery",
                "derived_from":[]}
        }),
    );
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
            // REQ-SKILL-005 : le contrat R7 de la compétence est son objet `contract` ;
            // `contract_profile` n'est pas une propriété du schéma publié.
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
    start_fixture_run(client, create, 0x5985).await;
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
    assignment_route(None, false).await.0
}

async fn assignment_route(
    clock: Option<ManualClock>,
    closed_role: bool,
) -> (Route, Option<CommandEnvelope>) {
    let data = unleash_testkit::local_test_dir("f003-bundle-data").unwrap();
    let rendezvous = unleash_testkit::local_test_dir("f003-bundle-rdv").unwrap();
    std::fs::set_permissions(rendezvous.path(), PermissionsExt::from_mode(0o700)).unwrap();
    let mut config = DaemonConfig {
        data_root: Some(data.path().to_owned()),
        rendezvous_dir: Some(rendezvous.path().to_owned()),
        ..DaemonConfig::default()
    };
    let mut seed_config = StoreConfig::new(data.path());
    let prepare_pair = clock.is_some();
    if let Some(clock) = clock {
        seed_config.clock = Arc::new(clock);
        config.store_overrides.clock = Some(Arc::clone(&seed_config.clock));
    }
    let (mut create, caller) = tokio::task::spawn_blocking(move || seed(seed_config, closed_role))
        .await
        .unwrap();
    let (daemon, mut client) = start(config.clone()).await;
    prepare_task(&mut client, &mut create).await;
    configure_profile(&mut client, &create, PROFILE, 0).await;
    let assign = prepare_task_assignment(&daemon, &mut client, &create, WORKER, 0x5987).await;
    let companion = if prepare_pair {
        let run = command(
            &create,
            0x5f03_0080,
            "CreateRun",
            Uuid::from_u128(0x5f03_0080),
            0,
            Value::Object(create.payload.clone()),
        );
        start_fixture_run(&mut client, &run, 0x5f03_0081).await;
        Some(
            prepare_task_assignment(
                &daemon,
                &mut client,
                &run,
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
        },
        companion,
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

async fn publish_local_check_policy(route: &mut Route) {
    let profile = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    let project = route.assign.project_id.unwrap();
    let scope = json!({"kind":"project","owner_id":project});
    let settings = command(
        &route.assign,
        0x5f03_0087,
        "SetSettings",
        project.as_uuid(),
        0,
        json!({"scope_kind":"project","scope_id":project,"patch":{
            "model_selection_binding":{
                "operation":"upsert","configuration_scope":scope,
                "skill_ref":{"skill_id":LOCAL_CHECK_SKILL,"skill_version":1,"skill_scope":scope},
                "preferred_profile_ref":profile
            },
            "model_policy_version":{
                "operation":"publish","policy_id":PAIR_POLICY,"allowed_profiles":[profile],
                "allowed_capabilities":["text"],"fallback_profiles":[],
                "limits":{"max_llm_calls":0,"max_output_tokens":0,
                    "max_cost_microusd":0,"max_duration_seconds":60}
            }
        }}),
    );
    assert_eq!(
        route.client.send_command(&settings).await.unwrap().state,
        ReceiptState::Accepted
    );
}

struct AttestedAssignment {
    receipt: CommandReceipt,
    invocation: InvocationId,
    bundle: Sha256Digest,
    evidence: Uuid,
    token: AdmissionSnapshotToken,
    queued_at: TimestampMs,
    valid_until: TimestampMs,
}

async fn assign_and_wait_for_attestation(
    route: &mut Route,
    command: &CommandEnvelope,
) -> AttestedAssignment {
    let receipt = route.client.send_command(command).await.unwrap();
    assert_eq!(receipt.command_id, command.command_id);
    assert_eq!(receipt.state, ReceiptState::Accepted);
    let invocation = receipt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("invocation:")
        .unwrap()
        .parse()
        .unwrap();
    // BUG-P1-5 : l'observateur post-commit détaché ne retient plus le sémaphore `in_flight_mutations`,
    // qui redevient disponible dès le reçu IPC ; l'attente de fin d'observation passe par `broker_activity`.
    let runtime = route.daemon.test_runtime_state();
    assert_eq!(
        runtime.in_flight_mutations.available_permits(),
        route.config.max_in_flight_mutations
    );
    tokio::time::timeout(
        Duration::from_secs(5),
        runtime
            .broker_activity
            .wait_until_assignment_observation_finishes(invocation),
    )
    .await
    .expect("the assignment observer must finish");
    let project = command.project_id;
    let store = Arc::clone(&runtime.store);
    tokio::task::spawn_blocking(move || {
        let assigned = store
            .get_invocation_snapshot(invocation, project, None, 0, 1)
            .unwrap()
            .value;
        assert_eq!(assigned.state, "queued");
        assert!(assigned.attempts.is_empty());
        let pool = store.global_execution_pool_id().unwrap();
        let snapshot = store.execution_admission_snapshot(pool).unwrap();
        let candidate = snapshot
            .queued
            .iter()
            .find(|entry| entry.unit == unleash_store::AdmissionUnit::Invocation(invocation))
            .unwrap();
        let evidence = candidate
            .eligibility_evidence
            .expect("each AssignTask must independently publish its own evidence");
        let assignment = AttestedAssignment {
            receipt,
            invocation,
            bundle: assigned.effective_bundle_hash,
            evidence,
            token: snapshot.token,
            queued_at: candidate.queued_at.unwrap(),
            valid_until: candidate.eligibility_valid_until.unwrap(),
        };
        assert_assignment_attestation(&store, &assignment, evidence);
        assignment
    })
    .await
    .unwrap()
}

fn assert_assignment_attestation(store: &UnleashStore, assignment: &AttestedAssignment, id: Uuid) {
    let hash: String = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT object_hash FROM evidence WHERE evidence_id=?1 AND producer_id=?2",
                rusqlite::params![
                    id.to_string(),
                    unleash_store::admission::INVOCATION_ELIGIBILITY_OBSERVER_PRINCIPAL
                ],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    let bytes = store
        .read_verified_object_bytes(hash.parse().unwrap())
        .unwrap();
    let proof: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        proof.get("invocation_id"),
        Some(&json!(assignment.invocation))
    );
    assert_eq!(
        proof.get("effective_bundle_hash"),
        Some(&json!(assignment.bundle))
    );
    assert_eq!(proof.get("billable_effects"), Some(&json!([])));
    assert_eq!(
        proof.get("daemon_epoch"),
        Some(&json!(store.daemon_state().unwrap().daemon_epoch))
    );
}

fn admitted_assignment_evidence(
    store: &UnleashStore,
    assignment: &AttestedAssignment,
    cursor: unleash_protocol::EventCursor,
) -> Uuid {
    let unleash_store::ReadEventsOutcome::Events { events, .. } = store
        .read_events(
            cursor.stream_id,
            unleash_domain::Sequence::new(cursor.sequence.as_u64() - 1),
            1,
            None,
        )
        .unwrap()
    else {
        panic!("admission event missing");
    };
    let [event] = events.as_slice() else {
        panic!("one admission event required")
    };
    assert_eq!(event.event_type, "InvocationAdmitted");
    assert_eq!(event.aggregate_id, assignment.invocation.as_uuid());
    let evidence = event
        .payload
        .get("eligibility_evidence_id")
        .and_then(Value::as_str)
        .expect("admission event must contain its eligibility evidence ID")
        .parse()
        .expect("eligibility evidence ID must be a UUID");
    assert_assignment_attestation(store, assignment, evidence);
    evidence
}

#[tokio::test]
async fn t_f003_005_independent_assignments_remain_eligible_with_their_own_attestations() {
    use crate::execution_scheduler::{ExecutionSchedulingInputs, schedule_invocation_execution};
    use unleash_store::{AdmissionOutcome, AdmissionUnit};

    let clock = ManualClock::default();
    let (mut route, companion) = assignment_route(Some(clock.clone()), true).await;
    publish_local_check_policy(&mut route).await;
    let first_command = route.assign.clone();
    let older = assign_and_wait_for_attestation(&mut route, &first_command).await;
    clock.advance_ms(1);
    let newer = assign_and_wait_for_attestation(&mut route, &companion.unwrap()).await;
    assert_ne!(older.invocation, newer.invocation);
    assert_ne!(older.bundle, newer.bundle);
    assert_ne!(older.evidence, newer.evidence);
    assert!(older.token.inputs < newer.token.inputs);
    assert!(older.queued_at < newer.queued_at && newer.queued_at < older.valid_until);

    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let result = tokio::task::spawn_blocking(move || {
        let pool = store.global_execution_pool_id().unwrap();
        for expected in [&older, &newer] {
            let snapshot = store.execution_admission_snapshot(pool).unwrap();
            assert!(snapshot.pool.current_occupation < snapshot.pool.effective_limit);
            let mut inputs = ExecutionSchedulingInputs::default();
            for invocation in [older.invocation, newer.invocation] {
                let unit = AdmissionUnit::Invocation(invocation);
                inputs.budgets.insert(unit, Vec::new());
            }
            let (outcome, decision) =
                schedule_invocation_execution(&store, pool, snapshot.token, inputs).unwrap();
            let AdmissionOutcome::Admitted(commit) = outcome else {
                panic!(
                    "expected eligible assignment {}, got {decision:?}",
                    expected.invocation
                );
            };
            assert_eq!(
                commit.unit,
                AdmissionUnit::Invocation(expected.invocation),
                "a newer independent assignment must not displace the older eligible assignment"
            );
            admitted_assignment_evidence(&store, expected, commit.event_cursor);
        }
    })
    .await;
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("finish assignment pair")
        .await
        .unwrap();
    result.unwrap();
}

#[tokio::test]
async fn t_f003_005_queued_assignment_renews_its_expired_attestation_before_admission() {
    use crate::execution_scheduler::{ExecutionSchedulingInputs, schedule_invocation_execution};
    use unleash_store::{AdmissionOutcome, AdmissionUnit};

    let clock = ManualClock::default();
    let (mut route, _) = assignment_route(Some(clock.clone()), true).await;
    publish_local_check_policy(&mut route).await;
    let command = route.assign.clone();
    let assignment = assign_and_wait_for_attestation(&mut route, &command).await;
    clock.advance_ms(60_001);
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let result = tokio::task::spawn_blocking(move || {
        let pool = store.global_execution_pool_id().unwrap();
        let unit = AdmissionUnit::Invocation(assignment.invocation);
        let snapshot = store.execution_admission_snapshot(pool).unwrap();
        let queued = snapshot
            .queued
            .iter()
            .find(|entry| entry.unit == unit)
            .unwrap();
        assert_eq!(
            queued.eligibility_evidence, None,
            "the original evidence expired"
        );
        let mut inputs = ExecutionSchedulingInputs::default();
        inputs.budgets.insert(unit, Vec::new());
        let (outcome, decision) =
            schedule_invocation_execution(&store, pool, snapshot.token, inputs).unwrap();
        let AdmissionOutcome::Admitted(commit) = outcome else {
            panic!("the waiting assignment must be reobserved before admission: {decision:?}")
        };
        assert_eq!(commit.unit, unit);
        let renewed = admitted_assignment_evidence(&store, &assignment, commit.event_cursor);
        assert_ne!(
            renewed, assignment.evidence,
            "an expired ID cannot be reused"
        );
    })
    .await;
    drop(route.client);
    route
        .daemon
        .shutdown_graceful("finish expired assignment")
        .await
        .unwrap();
    result.unwrap();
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

fn publish_bundle_with_mismatched_profile(
    store: &UnleashStore,
    assign: CommandEnvelope,
    caller: CallerAuthority,
) -> Result<Sha256Digest, StoreError> {
    let facts = facts(store, &assign);
    let daemon = store.daemon_state()?;
    // REQ-MODEL-002 : le bundle est matérielisé depuis la politique de rôle épinglée, publiée
    // pour le profil de la fixture ; seule l'empreinte présentée du profil diverge.
    let (profile, policy) = workflow_run::workflow_task::fixture_model_policy(
        store,
        assign.project_id.unwrap(),
        PROFILE,
    );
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
    let presented_digest = Sha256Digest::from_bytes(b"other fixture version");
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

async fn publish_mismatched_bundle(route: &Route) -> Result<Sha256Digest, StoreError> {
    let store = Arc::clone(&route.daemon.test_runtime_state().store);
    let assign = route.assign.clone();
    let caller = route.caller.clone();
    tokio::task::spawn_blocking(move || {
        publish_bundle_with_mismatched_profile(&store, assign, caller)
    })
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

// T-F003-002 — Le reçu et le bundle survivent à la reprise. La preuve appartient à son époque.
#[tokio::test]
async fn queues_the_first_task_from_start_run_and_recovers_its_receipt() {
    let (mut route, _) = assignment_route(None, true).await;
    publish_local_check_policy(&mut route).await;
    configure_profile(&mut route.client, &route.assign, PROFILE, 1).await;
    let assign = route.assign.clone();
    let assignment = assign_and_wait_for_attestation(&mut route, &assign).await;
    let query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x5990),
        query_type: "GetInvocation".to_owned(),
        project_id: route.assign.project_id,
        payload: serde_json::from_value(json!({"invocation_id":assignment.invocation})).unwrap(),
    };
    let queued = route.client.query(&query).await.unwrap().result;
    assert_eq!(queued.get("state"), Some(&json!("queued")));
    assert_eq!(
        queued.get("effective_bundle_hash"),
        Some(&json!(assignment.bundle))
    );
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
    assert_eq!(
        client.send_command(&route.assign).await.unwrap(),
        assignment.receipt
    );
    assert_eq!(client.query(&query).await.unwrap().result, queued);
    let store = Arc::clone(&daemon.test_runtime_state().store);
    tokio::task::spawn_blocking(move || {
        assert_queue_and_profile(&store, &route.assign, &assignment);
    })
    .await
    .unwrap();
    drop(client);
    daemon
        .shutdown_graceful("finish first assignment fixture")
        .await
        .unwrap();
}

fn assert_queue_and_profile(
    store: &UnleashStore,
    command: &CommandEnvelope,
    assignment: &AttestedAssignment,
) {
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
    let counts: (i64, i64, i64) = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT (SELECT COUNT(*) FROM invocations WHERE task_id=?1 AND state='queued'),
                    (SELECT COUNT(*) FROM object_references WHERE owner_kind='invocation'
                       AND owner_id=?2 AND source_field='requested_model_profile_version_id'
                       AND object_hash=?3 AND state='live'),
                    (SELECT COUNT(*) FROM object_references WHERE owner_kind='task'
                       AND owner_id=?1 AND source_field GLOB 'effective_bundle/*'
                       AND object_hash=?4 AND state='live')",
                rusqlite::params![
                    command.aggregate_id.to_string(),
                    assignment.invocation.to_string(),
                    profile.configuration_digest.to_string(),
                    assignment.bundle.to_string()
                ],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?)
        })
        .unwrap();
    assert_eq!(counts, (1, 1, 1));
    assert_recovered_admission(store, assignment);
}

fn record_unqualified_observation(
    store: &UnleashStore,
    pool: unleash_domain::PoolId,
    id: InvocationId,
    attempt: u128,
) -> Uuid {
    use unleash_store::{
        AdmissionEligibilityObservation, AdmissionUnit, AdmissionUrgency, PrepareObjectRequest,
        PublishObjectReferenceRequest, WriteCriticality,
    };
    const OBSERVER: &str = "start-assignment-fixture-observer";
    let unit = AdmissionUnit::Invocation(id);
    let evidence_id = Uuid::from_u128(0x5996 + attempt);
    let owner = evidence_id.to_string();
    let bytes = br#"{"schema_version":1,"provenance":"start-assignment-fixture"}"#;
    let object_hash = Sha256Digest::from_bytes(bytes);
    store
        .execute_in_writer_tx(WriteCriticality::Normal, |tx, now| {
            tx.execute(
                "INSERT OR IGNORE INTO principals(principal_id,principal_kind,actor_id,state,created_at_ms)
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
    evidence_id
}

/// Attend que l'observation renouvelée d'une affectation remplace l'attestation `previous`.
fn wait_for_renewed_attestation(
    store: &UnleashStore,
    unit: unleash_store::AdmissionUnit,
    previous: Uuid,
) -> ExecutionAdmissionSnapshot {
    let pool = store.global_execution_pool_id().unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let snapshot = store.execution_admission_snapshot(pool).unwrap();
        let renewed = snapshot
            .queued
            .iter()
            .find(|candidate| candidate.unit == unit)
            .and_then(|candidate| candidate.eligibility_evidence);
        if renewed.is_some_and(|evidence| evidence != previous) {
            return snapshot;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "le reçu rejoué n'a pas renouvelé l'observation de l'affectation"
        );
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
}

fn assert_recovered_admission(store: &UnleashStore, assignment: &AttestedAssignment) {
    use crate::execution_scheduler::{ExecutionSchedulingInputs, schedule_execution};
    use unleash_store::{AdmissionOutcome, AdmissionUnit};

    let pool = store.global_execution_pool_id().unwrap();
    let unit = AdmissionUnit::Invocation(assignment.invocation);
    let schedule = |token| {
        let mut inputs = ExecutionSchedulingInputs::default();
        inputs.budgets.insert(unit, Vec::new());
        schedule_execution(store, pool, token, inputs)
    };
    // Le reçu d'affectation rejoué après la reprise renouvelle l'observation dans l'époque
    // courante (REQ-AGENT-005) : l'attestation d'avant la reprise, liée à l'époque précédente,
    // n'est jamais reprise.
    let snapshot = wait_for_renewed_attestation(store, unit, assignment.evidence);
    assert_ne!(
        snapshot
            .queued
            .iter()
            .find(|candidate| candidate.unit == unit)
            .and_then(|candidate| candidate.eligibility_evidence),
        Some(assignment.evidence),
        "l'attestation d'avant la reprise n'est jamais reprise"
    );
    assert!(matches!(
        schedule(assignment.token),
        Err(StoreError::StaleFence { .. })
    ));
    // Un observateur d'arrière-plan du daemon redémarré peut encore publier le renouvellement
    // déclenché par le reçu rejoué entre `execution_admission_snapshot` et `schedule_execution`
    // (causant `StaleFence` sur l'horloge d'observation). On réessaie uniquement sur ce cas
    // transitoire afin de prouver le refus `EvidenceUnavailable` sans course temporelle en CI.
    let mut unqualified = Uuid::nil();
    let mut verified_unqualified_refusal = false;
    for attempt in 0..5u128 {
        unqualified = record_unqualified_observation(store, pool, assignment.invocation, attempt);
        let observed = store.execution_admission_snapshot(pool).unwrap();
        let sees_unqualified = observed.queued.iter().any(|candidate| {
            candidate.unit == unit && candidate.eligibility_evidence == Some(unqualified)
        });
        if !sees_unqualified {
            continue;
        }
        match schedule(observed.token) {
            Err(StoreError::EvidenceUnavailable(reason))
                if reason == "no verified billable effect inventory for this assignment" =>
            {
                verified_unqualified_refusal = true;
                break;
            }
            Err(StoreError::StaleFence { .. } | StoreError::RevisionConflict { .. }) => {}
            other => panic!(
                "expected EvidenceUnavailable(\"no verified billable effect inventory for this assignment\"), got {other:?}"
            ),
        }
    }
    assert!(
        verified_unqualified_refusal,
        "l'observation non qualifiée n'a pas pu être vérifiée face à une course transitoire d'horloge"
    );
    assert_eq!(
        store.execution_pool_state(pool).unwrap().current_occupation,
        0
    );

    let current = store
        .observe_invocation_admission_eligibility(assignment.invocation)
        .unwrap()
        .expect("the restarted observer must attest the pinned assignment");
    assert_ne!(current, assignment.evidence);
    assert_ne!(current, unqualified);
    let commit = loop {
        let observed = store.execution_admission_snapshot(pool).unwrap();
        match schedule(observed.token) {
            Ok((AdmissionOutcome::Admitted(commit), _)) => break commit,
            Err(StoreError::StaleFence { .. } | StoreError::RevisionConflict { .. }) => {}
            other => panic!("expected the reobserved assignment to be admitted, got {other:?}"),
        }
    };
    assert_eq!(commit.unit, unit);
    assert_eq!(
        admitted_assignment_evidence(store, assignment, commit.event_cursor),
        current
    );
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
    let (repeated, _) = schedule(after.token).unwrap();
    assert!(matches!(repeated, AdmissionOutcome::Unchanged));
    assert_eq!(
        store.execution_pool_state(pool).unwrap().current_occupation,
        1
    );
}

/// Publie la politique épinglée par le rôle de la fixture (`policy.fixture`) pour le profil
/// `PROFILE` (REQ-MODEL-002) : tout bundle de tâche en est matérielisé.
async fn publish_fixture_assignment_policy(route: &mut Route) {
    let project = route.assign.project_id.unwrap();
    let profile = configured_profile_reference(&mut route.client, &route.assign, PROFILE).await;
    let scope = json!({"kind":"project","owner_id":project});
    let policy = json!({
        "operation":"publish","policy_id":"policy.fixture",
        "allowed_profiles":[profile],"allowed_capabilities":["text"],"fallback_profiles":[],
        "limits":{"max_llm_calls":1,"max_output_tokens":128,"max_cost_microusd":10000,
            "max_duration_seconds":60}
    });
    let configure = command(
        &route.assign,
        0x59a6,
        "SetSettings",
        project.as_uuid(),
        0,
        json!({"scope_kind":"project","scope_id":project,"patch":{
            "model_selection_binding":{
                "operation":"upsert","configuration_scope":scope,
                "skill_ref":{"skill_id":"skill.fixture","skill_version":1,"skill_scope":scope},
                "preferred_profile_ref":profile
            },
            "model_policy_version":policy
        }}),
    );
    let publication = route.client.send_command(&configure).await.unwrap();
    assert_eq!(publication.state, ReceiptState::Accepted);
}

// T-F003-002 — Refus d'une empreinte divergente pour le profil exact.
#[tokio::test]
async fn refuses_a_bundle_profile_digest_that_differs_from_its_configured_version() {
    let mut route = route().await;
    publish_fixture_assignment_policy(&mut route).await;
    let result = publish_mismatched_bundle(&route).await;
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
