// SPDX-License-Identifier: Apache-2.0
//! Tests de non-régression Mandat Actif 11 — Lot 1.2 (échéances & timeouts transactionnels)
//! et Lot 1.3 (clôture et libération des réservations sur `for_each` non sélectionné).

#![expect(
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    reason = "Tests d'intégration déterministes Mandat Actif 11 Lot 1"
)]

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use serde_json::{Map, Value, json};
use unleash_client::{ClientConfig, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{
    ActorId, AuthorityGeneration, ClockPort, CommandId, DraftId, MissionId, PoolId, ProjectId,
    ReplayWorkerId, RequestId, Revision, RunId, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope, WorkflowValidationProjection,
};
use unleash_store::{
    AdmissionCommit, AdmissionDecision, AdmissionOutcome, AdmissionUnit,
    BeginMechanicalActionOutcome, BeginMechanicalActionRequest, BudgetReservationRequest,
    CallerAuthority, CallerRole, FinishMechanicalItemActionRequest, StoreConfig, UnleashStore,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

struct ManualClock(AtomicI64);
impl ManualClock {
    fn new(ms: i64) -> Self {
        Self(AtomicI64::new(ms))
    }
    fn set(&self, ms: i64) {
        self.0.store(ms, Ordering::SeqCst);
    }
}
impl ClockPort for ManualClock {
    fn now_ms(&self) -> TimestampMs {
        TimestampMs::new(self.0.load(Ordering::SeqCst))
    }
}

fn obj(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => Some(map),
        _ => None,
    }
    .expect("JSON object expected")
}

fn cid(n: u128) -> CommandId {
    CommandId::from_uuid(Uuid::from_u128(0x1101_0000_0000_0000 + n))
}

fn rid(n: u128) -> RequestId {
    RequestId::from_uuid(Uuid::from_u128(0x1101_1000_0000_0000 + n))
}

#[expect(clippy::too_many_arguments)]
fn cmd(
    auth: AuthorityGeneration,
    c: u128,
    r: u128,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    expected_revision: Revision,
    command_type: &str,
    payload: Value,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: rid(r),
        command_id: cid(c),
        authority_generation: auth,
        actor_ref: None,
        project_id,
        aggregate_id,
        expected_revision,
        command_type: command_type.to_owned(),
        payload: obj(payload),
    }
}

fn qry(r: u128, project_id: Option<ProjectId>, query_type: &str, payload: Value) -> QueryEnvelope {
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: rid(r),
        query_type: query_type.to_owned(),
        project_id,
        payload: obj(payload),
    }
}

async fn start_daemon(data_root: &Path, rdv_root: &Path) -> (DaemonHandle, UnleashClient) {
    std::fs::set_permissions(rdv_root, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let config = DaemonConfig {
        data_root: Some(data_root.to_path_buf()),
        rendezvous_dir: Some(rdv_root.to_path_buf()),
        ..DaemonConfig::default()
    };
    let outcome = UnleashDaemon::start(config).await.expect("start daemon");
    let handle = match outcome {
        DaemonStartOutcome::Started(handle) => Some(handle),
        _ => None,
    }
    .expect("daemon started");
    let socket = rdv_root.join(unleash_platform::SOCKET_FILENAME);
    let client_cfg = ClientConfig::new(socket, ClientKind::Cli, "1.0.0")
        .with_timeouts(Duration::from_secs(5), Duration::from_secs(5));
    let client = UnleashClient::connect(client_cfg).await.expect("connect");
    (handle, client)
}

async fn setup_project_mission_and_workflow(
    client: &mut UnleashClient,
    auth: AuthorityGeneration,
    pid: ProjectId,
    mid: MissionId,
    draft_id: DraftId,
    wf_doc: &Value,
    seq: &mut u128,
) -> (Value, String, u32, Sha256Digest) {
    *seq += 1;
    let c1 = *seq;
    client
        .send_command(&cmd(
            auth,
            c1,
            c1,
            Some(pid),
            pid.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({ "name": "M11 Lot1 Project", "weight": 2 }),
        ))
        .await
        .expect("CreateProject");

    *seq += 1;
    let c2 = *seq;
    client
        .send_command(&cmd(
            auth,
            c2,
            c2,
            Some(pid),
            mid.as_uuid(),
            Revision::INITIAL,
            "AssignMission",
            json!({
                "completion_policy": "mechanical",
                "state": "active",
                "scopes": {
                    "selected.exports": { "kind": "project", "revision": 1 }
                }
            }),
        ))
        .await
        .expect("AssignMission");

    *seq += 1;
    let q = *seq;
    let ev_resp = client
        .query(&qry(
            q,
            Some(pid),
            "SearchEvents",
            json!({
                "aggregate_id": mid,
                "event_type": "MissionAssigned",
                "page_size": 5
            }),
        ))
        .await
        .expect("SearchEvents");
    let scope_ref = ev_resp
        .result
        .get("items")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("payload"))
        .and_then(|p| p.get("scope_ref"))
        .expect("scope_ref")
        .clone();

    let text = serde_json::to_string(wf_doc).expect("serialize wf");
    *seq += 1;
    let c3 = *seq;
    let cr = client
        .send_command(&cmd(
            auth,
            c3,
            c3,
            Some(pid),
            draft_id.as_uuid(),
            Revision::INITIAL,
            "CreateWorkflowDraft",
            json!({ "source": { "kind": "text", "text": text } }),
        ))
        .await
        .expect("CreateWorkflowDraft");

    let val_id = Uuid::from_u128(0x1101_7A10_0000_0000 + *seq);
    *seq += 1;
    let c4 = *seq;
    client
        .send_command(&cmd(
            auth,
            c4,
            c4,
            Some(pid),
            val_id,
            Revision::INITIAL,
            "ValidateWorkflowDraft",
            json!({
                "draft_id": draft_id,
                "draft_revision": cr.new_revision.as_u64(),
                "catalogue_snapshot_ref": null
            }),
        ))
        .await
        .expect("ValidateWorkflowDraft");

    *seq += 1;
    let qv = *seq;
    let val_resp = client
        .query(&qry(
            qv,
            Some(pid),
            "GetWorkflowValidation",
            json!({ "validation_report_id": val_id }),
        ))
        .await
        .expect("GetWorkflowValidation");
    let val_proj: WorkflowValidationProjection =
        serde_json::from_value(val_resp.result).expect("decode validation");
    let norm_digest = val_proj.normalized_digest.expect("normalized_digest");
    let wf_id = wf_doc["workflow_id"].as_str().expect("wf_id").to_owned();
    let version = u32::try_from(wf_doc["version"].as_u64().expect("ver")).expect("u32");

    *seq += 1;
    let c5 = *seq;
    client
        .send_command(&cmd(
            auth,
            c5,
            c5,
            Some(pid),
            draft_id.as_uuid(),
            val_proj.draft_revision,
            "PublishWorkflowVersion",
            json!({
                "draft_id": draft_id,
                "draft_revision": val_proj.draft_revision.as_u64(),
                "validation_report_id": val_proj.validation_report_id,
                "normalized_digest": norm_digest,
                "workflow_id": wf_id,
                "expected_previous_version": 0
            }),
        ))
        .await
        .expect("PublishWorkflowVersion");

    (scope_ref, wf_id, version, norm_digest)
}

fn admit_and_start_replay(
    store: &UnleashStore,
    run_id: RunId,
) -> (AdmissionCommit, unleash_store::MechanicalReplayState) {
    let initial = store
        .inspect_mechanical_replay_state(run_id)
        .expect("inspect initial");
    let worker_id: ReplayWorkerId = initial.worker.replay_worker_id;
    let pool: PoolId = store.global_execution_pool_id().expect("pool");
    assert!(
        store
            .observe_replay_worker_eligibility(worker_id)
            .expect("observe eligibility")
            .is_some()
    );
    let snap = store.execution_admission_snapshot(pool).expect("snapshot");
    let unit = AdmissionUnit::Replay(worker_id);
    let cand = snap.queued.iter().find(|c| c.unit == unit).expect("cand");
    let mut deltas = BTreeMap::new();
    for other in snap
        .queued
        .iter()
        .filter(|c| c.class == cand.class && c.eligibility_evidence.is_some())
    {
        let key = other.project_id;
        deltas.insert(key, i64::from(snap.fairness.get(&key).map_or(1, |v| v.0)));
    }
    let sum: i64 = deltas.values().sum();
    *deltas.entry(cand.project_id).or_default() -= sum;
    let (outcome, ()) = store
        .commit_execution_admission_with_report(pool, snap.token, move |_| {
            Ok((
                AdmissionDecision::Admit {
                    unit,
                    deficit_deltas: deltas,
                    consecutive_controls: 0,
                    budgets: Vec::<BudgetReservationRequest>::new(),
                },
                (),
            ))
        })
        .expect("admit");
    let AdmissionOutcome::Admitted(commit) = outcome else {
        panic!("expected Admitted");
    };
    let lease_id = commit.lease.lease_id;
    store
        .start_mechanical_replay_worker(
            worker_id,
            commit.reservation_id,
            lease_id,
            commit.lease.fence,
        )
        .expect("start replay worker");
    let running = store
        .inspect_mechanical_replay_state(run_id)
        .expect("inspect running");
    (*commit, running)
}

async fn prepare_run_store_on_disk(
    tag: &str,
    max_duration_seconds: u32,
    action_timeout_seconds: u32,
    seed_offset: u128,
) -> (tempfile::TempDir, ProjectId, RunId, Revision, u128) {
    let data = local_test_dir(&format!("m11-{tag}-d")).expect("dir");
    let rdv = local_test_dir(&format!("m11-{tag}-r")).expect("dir");
    let (handle, mut client) = start_daemon(data.path(), rdv.path()).await;
    let auth = client.hello().authority_generation;
    let pid = ProjectId::from_u128(0x1102_0001 + seed_offset);
    let mid = MissionId::from_u128(0x1102_0002 + seed_offset);
    let did = DraftId::from_u128(0x1102_0003 + seed_offset);
    let mut seq = 100 + seed_offset * 20;

    let wf_doc = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": format!("wf.m11.{tag}"),
        "version": 1,
        "name": "M11 Deadline",
        "description": "Mechanical action with explicit timeout",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": max_duration_seconds,
            "max_step_activations": 4,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "obs",
            "kind": "action",
            "operation": { "id": "demo.data.observe", "version": 1 },
            "contract_profile": { "id": "demo.contract.observe", "version": 1 },
            "scope_key": "selected.exports",
            "inputs": {},
            "timeout_seconds": action_timeout_seconds,
            "max_attempts": 1,
            "retry_policy": "never"
        },
        "completion": { "success_when": { "op": "eq", "path": "/results/obs/status", "value": "succeeded" } }
    });
    let (scope_ref, wf_id, wf_ver, wf_digest) =
        setup_project_mission_and_workflow(&mut client, auth, pid, mid, did, &wf_doc, &mut seq)
            .await;

    let run_id = RunId::from_u128(0x1102_9000 + seed_offset);
    seq += 1;
    let cr_rcpt = client
        .send_command(&cmd(
            auth,
            seq,
            seq,
            Some(pid),
            run_id.as_uuid(),
            Revision::INITIAL,
            "CreateRun",
            json!({
                "mission_id": mid,
                "source": { "kind": "workflow_version", "id": wf_id, "version": wf_ver, "digest": wf_digest },
                "purpose": "operational",
                "predecessor_run_id": null,
                "selection_reason": "M11 transactional deadline test",
                "scope_ref": scope_ref
            }),
        ))
        .await
        .expect("CreateRun");
    handle.shutdown_graceful("m11-prepare").await.expect("stop");
    (data, pid, run_id, cr_rcpt.new_revision, seq + 1)
}

fn reopen_with_manual_clock(
    data_path: &Path,
    t0: i64,
) -> (Arc<ManualClock>, UnleashStore, CallerAuthority) {
    let clock = Arc::new(ManualClock::new(t0));
    let mut cfg = StoreConfig::new(data_path);
    cfg.clock = Arc::clone(&clock) as Arc<dyn ClockPort>;
    let store = UnleashStore::open(cfg).expect("reopen");
    let boot = unleash_platform::current_boot_identity().expect("boot");
    let (_, prev, ev) = store
        .enter_daemon_recovery(
            boot.as_str(),
            unleash_domain::DaemonInstanceId::from_uuid(Uuid::from_u128(0x1102_D001)),
        )
        .expect("enter recovery");
    store
        .finish_daemon_recovery(prev, ev.event_id, Vec::new())
        .expect("finish recovery");
    let caller = CallerAuthority {
        actor_id: ActorId::new(format!("uid:{}", unleash_platform::effective_uid()))
            .expect("actor"),
        role: CallerRole::HumanOperator,
    };
    (clock, store, caller)
}

#[tokio::test]
async fn t_m11_1_2_transactional_run_deadline_999_ok_1000_and_1001_rejected() {
    let t0 = 1_850_000_000_000_i64;

    // 1) At t0 + 999 ms (< 1000 ms): action admitted, observed, run completes succeeded.
    {
        let (data, pid, run_id, run_rev, start_seq) =
            prepare_run_store_on_disk("dl999", 1, 1, 1).await;
        let path = data.path().to_path_buf();
        tokio::task::spawn_blocking(move || {
            let (clock, store, caller) = reopen_with_manual_clock(&path, t0);
            let auth = store.daemon_state().expect("ds").authority_generation;
            store
                .start_prepared_workflow_run(
                    cmd(
                        auth,
                        start_seq,
                        start_seq,
                        Some(pid),
                        run_id.as_uuid(),
                        run_rev,
                        "StartRun",
                        json!({}),
                    ),
                    caller,
                )
                .expect("StartRun");
            let (commit, state) = admit_and_start_replay(&store, run_id);
            let lease_id = commit.lease.lease_id;
            let fence = commit.lease.fence;
            clock.set(t0 + 999);
            let BeginMechanicalActionOutcome::Dispatched { action_id, .. } = store
                .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                    definition_node_id: Some("obs".to_owned()),
                    run_id,
                    step_id: state.step_id,
                    replay_worker_id: state.worker.replay_worker_id,
                    lease_id,
                    fence,
                    action_type: "demo.data.observe".to_owned(),
                    scope_key: "selected.exports".to_owned(),
                    provider_idempotency_key: "m11:999".to_owned(),
                    payload_hash: Sha256Digest::from_bytes(b"ok"),
                })
                .expect("999ms must be admitted")
            else {
                panic!("expected Dispatched");
            };
            store
                .finish_mechanical_item_action(FinishMechanicalItemActionRequest {
                    action_id,
                    replay_worker_id: state.worker.replay_worker_id,
                    lease_id,
                    fence,
                    outcome_state: "observed_success".to_owned(),
                    advance_item: None,
                })
                .expect("finish at 999ms");
            store
                .complete_mechanical_replay_run(
                    run_id,
                    state.worker.replay_worker_id,
                    commit.reservation_id,
                    lease_id,
                    fence,
                )
                .expect("complete at 999ms");
            assert_eq!(
                store
                    .inspect_mechanical_replay_state(run_id)
                    .expect("st")
                    .run_state,
                "succeeded"
            );
        })
        .await
        .expect("join");
    }

    // 2) At t0 + 1000 ms & t0 + 1001 ms (WITHOUT running async sweep): refused transactionally & run immediately failed!
    for (idx, offset_ms) in [1000_i64, 1001_i64].iter().enumerate() {
        let (data, pid, run_id, run_rev, start_seq) =
            prepare_run_store_on_disk(&format!("dl{offset_ms}"), 1, 1, 10 + idx as u128).await;
        let path = data.path().to_path_buf();
        let off = *offset_ms;
        tokio::task::spawn_blocking(move || {
            let (clock, store, caller) = reopen_with_manual_clock(&path, t0);
            let auth = store.daemon_state().expect("ds").authority_generation;
            store
                .start_prepared_workflow_run(
                    cmd(
                        auth,
                        start_seq,
                        start_seq,
                        Some(pid),
                        run_id.as_uuid(),
                        run_rev,
                        "StartRun",
                        json!({}),
                    ),
                    caller,
                )
                .expect("StartRun");
            let (commit, state) = admit_and_start_replay(&store, run_id);
            let lease_id = commit.lease.lease_id;
            let fence = commit.lease.fence;
            clock.set(t0 + off);
            let err = store
                .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                    definition_node_id: Some("obs".to_owned()),
                    run_id,
                    step_id: state.step_id,
                    replay_worker_id: state.worker.replay_worker_id,
                    lease_id,
                    fence,
                    action_type: "demo.data.observe".to_owned(),
                    scope_key: "selected.exports".to_owned(),
                    provider_idempotency_key: format!("m11:{off}"),
                    payload_hash: Sha256Digest::from_bytes(b"ok"),
                })
                .expect_err("action at/after 1000ms must fail transactionally");
            assert!(err.to_string().contains("échéance"), "got: {err}");
            let after = store
                .inspect_mechanical_replay_state(run_id)
                .expect("after");
            assert_eq!(
                after.run_state, "failed",
                "run must expire immediately at {off}ms"
            );
            assert!(
                after.active_reservation.is_none(),
                "reservation must be released on transactional expiry"
            );
        })
        .await
        .expect("join");
    }
}

#[tokio::test]
async fn t_m11_1_2_action_timeout_5000ms_in_60000ms_run_expires_5000ms_after_dispatch() {
    let t0 = 1_850_000_000_000_i64;
    let (data, pid, run_id, run_rev, start_seq) =
        prepare_run_store_on_disk("act5s", 60, 5, 30).await;
    let path = data.path().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let (clock, store, caller) = reopen_with_manual_clock(&path, t0);
        let auth = store.daemon_state().expect("ds").authority_generation;
        store
            .start_prepared_workflow_run(
                cmd(auth, start_seq, start_seq, Some(pid), run_id.as_uuid(), run_rev, "StartRun", json!({})),
                caller,
            )
            .expect("StartRun");

        let timers: Vec<(String, i64)> = store
            .read_snapshot(move |conn, _| {
                let mut stmt = conn.prepare(
                    "SELECT timer_kind, due_at_ms FROM workflow_timers WHERE run_id = ?1 ORDER BY timer_kind ASC",
                )?;
                let rows = stmt.query_map([run_id.to_string()], |r| Ok((r.get(0)?, r.get(1)?)))?;
                Ok(rows.collect::<Result<Vec<_>, _>>()?)
            })
            .expect("read timers");
        assert_eq!(
            timers,
            vec![
                ("run_deadline".to_owned(), t0 + 60_000),
                ("step_timeout".to_owned(), t0 + 60_000),
            ],
            "An action not yet dispatched must not shorten the whole run"
        );

        let (commit, state) = admit_and_start_replay(&store, run_id);
        let lease_id = commit.lease.lease_id;
        let fence = commit.lease.fence;
        clock.set(t0 + 1_000);
        let BeginMechanicalActionOutcome::Dispatched { action_id, .. } = store
            .begin_timed_replay_action(BeginMechanicalActionRequest {
                definition_node_id: Some("obs".to_owned()),
                run_id,
                step_id: state.step_id,
                replay_worker_id: state.worker.replay_worker_id,
                lease_id,
                fence,
                action_type: "demo.data.observe".to_owned(),
                scope_key: "selected.exports".to_owned(),
                provider_idempotency_key: "m11:5001".to_owned(),
                payload_hash: Sha256Digest::from_bytes(b"ok"),
            }, Some(5))
            .expect("admit at t0 + 1000ms")
        else {
            panic!("expected Dispatched");
        };

        let due: i64 = store.read_snapshot(move |conn, _| Ok(conn.query_row(
            "SELECT due_at_ms FROM workflow_timers WHERE run_id=?1 AND timer_kind='action_timeout' AND state='armed'",
            [run_id.to_string()], |r| r.get(0),
        )?)).expect("armed action");
        assert_eq!(due, t0 + 6_000);
        clock.set(due + 1);
        let err = store
            .finish_mechanical_item_action(FinishMechanicalItemActionRequest {
                action_id,
                replay_worker_id: state.worker.replay_worker_id,
                lease_id,
                fence,
                outcome_state: "observed_success".to_owned(),
                advance_item: None,
            })
            .expect_err("observed_success at 5_001ms MUST be refused on 5_000ms action timeout");
        assert!(err.to_string().contains("échéance"), "got: {err}");
        let after = store.inspect_mechanical_replay_state(run_id).expect("after");
        assert_eq!(after.run_state, "blocked");
        assert_eq!(after.worker.state, "reconciling");
        assert_eq!(after.actions.first().expect("action").state, "outcome_unknown");
    })
    .await
    .expect("join");
}

#[tokio::test]
async fn t_m11_1_3_choice_for_each_both_selected_and_unselected_close_and_release_worker() {
    let data = local_test_dir("m11-choice-fe-data").expect("dir");
    let rdv = local_test_dir("m11-choice-fe-rdv").expect("dir");
    let (handle, mut client) = start_daemon(data.path(), rdv.path()).await;
    let auth = client.hello().authority_generation;
    let pid = ProjectId::from_u128(0x1103_0001);
    let mid = MissionId::from_u128(0x1103_0002);
    let did = DraftId::from_u128(0x1103_0003);
    let mut seq = 700_u128;

    let wf_doc = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.m11.choice.foreach",
        "version": 1,
        "name": "Choice + ForEach",
        "description": "Choice between for_each branch and single action branch",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": 10,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "root_choice",
            "kind": "choice",
            "cases": [
                {
                    "when": { "op": "eq", "path": "/input/mode", "value": "loop" },
                    "then": {
                        "id": "loop_items",
                        "kind": "for_each",
                        "items": { "source": "path", "path": "/input/lots" },
                        "max_items": 5,
                        "batch_size": 2,
                        "body": {
                            "id": "step_lot",
                            "kind": "action",
                            "operation": { "id": "demo.data.observe", "version": 1 },
                            "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                            "scope_key": "selected.exports",
                            "inputs": {},
                            "timeout_seconds": 30,
                            "max_attempts": 1,
                            "retry_policy": "never"
                        }
                    }
                }
            ],
            "otherwise": {
                "id": "step_direct",
                "kind": "action",
                "operation": { "id": "demo.data.observe", "version": 1 },
                "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                "scope_key": "selected.exports",
                "inputs": {},
                "timeout_seconds": 30,
                "max_attempts": 1,
                "retry_policy": "never"
            }
        },
        "completion": {
            "success_when": { "op": "eq", "path": "/results/root_choice/status", "value": "succeeded" }
        }
    });

    let (scope_ref, wf_id, wf_ver, wf_digest) =
        setup_project_mission_and_workflow(&mut client, auth, pid, mid, did, &wf_doc, &mut seq)
            .await;

    for (idx, mode) in ["direct", "loop"].iter().enumerate() {
        let run_id = RunId::from_u128(0x1103_1000 + idx as u128);
        seq += 1;
        let cr = client
            .send_command(&cmd(
                auth,
                seq,
                seq,
                Some(pid),
                run_id.as_uuid(),
                Revision::INITIAL,
                "CreateRun",
                json!({
                    "mission_id": mid,
                    "source": { "kind": "workflow_version", "id": wf_id, "version": wf_ver, "digest": wf_digest },
                    "purpose": "operational",
                    "predecessor_run_id": null,
                    "selection_reason": format!("M11 choice mode={mode}"),
                    "scope_ref": scope_ref,
                    "inputs": {
                        "mode": mode,
                        "lots": [{"id": "L1"}, {"id": "L2"}]
                    }
                }),
            ))
            .await
            .expect("CreateRun");

        seq += 1;
        let run_q = client
            .query(&qry(seq, Some(pid), "GetRun", json!({ "run_id": run_id })))
            .await
            .expect("GetRun");
        let preview_digest = run_q
            .result
            .get("preview_digest")
            .and_then(Value::as_str)
            .expect("preview_digest")
            .to_owned();

        seq += 1;
        client
            .send_command(&cmd(
                auth,
                seq,
                seq,
                Some(pid),
                run_id.as_uuid(),
                cr.new_revision,
                "StartRun",
                json!({ "expected_preview_digest": preview_digest }),
            ))
            .await
            .expect("StartRun");

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let final_run = loop {
            seq += 1;
            let q = client
                .query(&qry(seq, Some(pid), "GetRun", json!({ "run_id": run_id })))
                .await
                .expect("GetRun poll")
                .result;
            let st = q.get("state").and_then(Value::as_str).unwrap_or("");
            if st == "succeeded" || st == "failed" {
                break q;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "mode={mode} stuck in state={st}: {q}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert_eq!(
            final_run.get("state").and_then(Value::as_str),
            Some("succeeded"),
            "mode={mode} must succeed: {final_run}"
        );
        let workers = final_run
            .get("replay_workers")
            .and_then(Value::as_array)
            .expect("replay_workers");
        assert_eq!(
            workers
                .first()
                .and_then(|w| w.get("state"))
                .and_then(Value::as_str),
            Some("ended"),
            "mode={mode} worker must be ended: {final_run}"
        );
        let active_res: i64 = {
            let conn = rusqlite::Connection::open_with_flags(
                data.path().join("unleash-authority.db"),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .expect("open db");
            conn.query_row(
                "SELECT COUNT(*) FROM capacity_reservations WHERE state IN ('held', 'reconciling')",
                [],
                |r| r.get(0),
            )
            .expect("count reservations")
        };
        assert_eq!(
            active_res, 0,
            "mode={mode} must leave 0 held capacity reservations"
        );
    }

    handle
        .shutdown_graceful("m11-choice-foreach")
        .await
        .expect("stop");
}
