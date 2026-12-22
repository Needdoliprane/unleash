// SPDX-License-Identifier: Apache-2.0
//! Jalon J9 / M284 (`185-R10`) — Témoins IPC `unleash-daemon` des constats :
//! - `FIAB-1597` : `GetActivitySnapshot` filtré par `run_id` exclut les terminaux d'une autre mission.
//! - `FIAB-1598` : `GetActivitySnapshot` filtré par `mission_id` inclut les événements de ses runs.
//! - `FIAB-1599` : `GetActivitySnapshot` exclut de `unknown_outcome_actions` les actions confirmées
//!   par preuve (`external_effect_confirmed_by_evidence`).
//! - `FIAB-1600` (P1) : `ReadEvidence` sur `application/octet-stream` retourne du base64 standard
//!   sans perte (`AP+AQQ==`, `//79`) tout en préservant les bornes en octets et le texte UTF-8.
//! - `FIAB-1601` : `ListReports` classe Markdown et HTML comme `partial` lorsque leur contenu CAS
//!   est indisponible.
//! - `FIAB-1602` (P1) : `ExportReport` utilise `source_evidence_ids_json` figé à la capture et
//!   n'incorpore jamais une déclaration arrivée après la capture (même avec `observed_at_ms <= capture`).

#![allow(
    clippy::indexing_slicing,
    clippy::panic,
    clippy::too_many_lines,
    clippy::unwrap_used,
    reason = "Tests d'intégration IPC déterministes M284 sur socket Unix réel"
)]

use std::fs;
use std::os::unix::fs::PermissionsExt;

use rusqlite::params;
use serde_json::{Value, json};
use tempfile::TempDir;
use unleash_client::{ClientConfig, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{
    ActionId, CommandId, EvidenceId, GoalId, MissionId, ProjectId, RequestId, Revision, RunId,
    Sha256Digest,
};
use unleash_platform::effective_uid;
use unleash_protocol::dto::{
    GetActivitySnapshotResponse, ListReportsResponse, ReadEvidenceResponse,
};
use unleash_protocol::{ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope};
use unleash_store::{
    PrepareObjectRequest, PublishObjectReferenceRequest, StoreConfig, UnleashStore,
    WriteCriticality,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

struct R10Bench {
    data: TempDir,
    _rdv: TempDir,
    config: DaemonConfig,
}

impl R10Bench {
    fn new(prefix: &str) -> Self {
        let data = local_test_dir(&format!("{prefix}-dat")).unwrap();
        let rdv = local_test_dir(&format!("{prefix}-rdv")).unwrap();
        fs::set_permissions(rdv.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let config = DaemonConfig {
            data_root: Some(data.path().to_path_buf()),
            rendezvous_dir: Some(rdv.path().to_path_buf()),
            ..DaemonConfig::default()
        };
        Self {
            data,
            _rdv: rdv,
            config,
        }
    }

    fn store_config(&self) -> StoreConfig {
        let mut cfg = StoreConfig::new(self.data.path());
        cfg.owner_uid = effective_uid();
        cfg
    }

    async fn with_store<R: Send + 'static>(
        &self,
        f: impl FnOnce(&UnleashStore) -> R + Send + 'static,
    ) -> R {
        let cfg = self.store_config();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(cfg).unwrap();
            let out = f(&store);
            store.shutdown().unwrap();
            out
        })
        .await
        .unwrap()
    }

    async fn start(&self) -> DaemonHandle {
        let DaemonStartOutcome::Started(handle) =
            UnleashDaemon::start(self.config.clone()).await.unwrap()
        else {
            panic!("daemon attendu démarré");
        };
        handle
    }

    async fn connect(&self, handle: &DaemonHandle) -> UnleashClient {
        UnleashClient::connect(ClientConfig::new(
            handle.socket_path().to_path_buf(),
            ClientKind::Gui,
            "t_m284_185_r10_daemon",
        ))
        .await
        .unwrap()
    }
}

fn query_env(
    id: u128,
    project_id: Option<ProjectId>,
    query_type: &str,
    payload: Value,
) -> QueryEnvelope {
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        project_id,
        query_type: query_type.to_owned(),
        payload: serde_json::from_value(payload).unwrap(),
    }
}

fn cmd_env(
    client: &UnleashClient,
    id: u128,
    project_id: Option<ProjectId>,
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
        project_id,
        aggregate_id,
        expected_revision: Revision::INITIAL,
        command_type: command_type.to_owned(),
        payload: serde_json::from_value(payload).unwrap(),
    }
}

fn stage_cas_object(
    store: &UnleashStore,
    bytes: &[u8],
    media_type: &str,
    owner_kind: &str,
    owner_id: &str,
) -> Sha256Digest {
    let hash = Sha256Digest::from_bytes(bytes);
    let handle = store
        .prepare_object(PrepareObjectRequest {
            object_hash: hash,
            byte_length: u64::try_from(bytes.len()).unwrap(),
            media_type: media_type.to_owned(),
            owner_kind: owner_kind.to_owned(),
            owner_id: owner_id.to_owned(),
        })
        .unwrap();
    if !handle.already_live && handle.is_physical_writer {
        store.write_prepared_object_bytes(&handle, bytes).unwrap();
    }
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            pin_id: handle.pin_id,
            object_hash: hash,
            object_generation: handle.object_generation,
            owner_kind: owner_kind.to_owned(),
            owner_id: owner_id.to_owned(),
            source_field: "m284_fixture".to_owned(),
        })
        .unwrap();
    hash
}

fn seed_two_missions_and_runs(
    store: &UnleashStore,
    project_id: ProjectId,
    goal_id: GoalId,
    m1: MissionId,
    m2: MissionId,
    r1: RunId,
    r2: RunId,
) {
    let wf_hash = stage_cas_object(
        store,
        br#"{"workflow":"m284-ipc"}"#,
        "application/json",
        "workflow",
        "wf.m284",
    );
    let wf_s = wf_hash.as_prefixed_str();
    let uid = effective_uid();
    let principal_id = format!("principal:uid:{uid}");
    let actor_id = format!("local:uid:{uid}");
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let t = now.as_i64();
            tx.execute(
                "INSERT OR IGNORE INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                 VALUES(?1, 'user', ?2, 'active', ?3)",
                params![principal_id, actor_id, t],
            )?;
            tx.execute(
                "INSERT INTO projects(project_id, name, weight, state, revision, created_at_ms, updated_at_ms)
                 VALUES(?1, 'Projet M284 IPC', 1, 'active', 1, ?2, ?2)",
                params![project_id.to_string(), t],
            )?;
            tx.execute(
                "INSERT INTO goals(goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, owner_epoch, completion_policy, state, definition_ref, revision, created_at_ms)
                 VALUES(?1, ?2, 'user', ?3, NULL, 0, 'human', 'active', 'goal:m284', 1, ?4)",
                params![goal_id.to_string(), project_id.to_string(), principal_id, t],
            )?;
            for mid in [m1, m2] {
                tx.execute(
                    "INSERT INTO missions(mission_id, goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, completion_policy, leader_agent_id, worktree_id, state, revision)
                     VALUES(?1, ?2, ?3, 'user', ?4, NULL, 'human', NULL, NULL, 'active', 1)",
                    params![
                        mid.to_string(),
                        goal_id.to_string(),
                        project_id.to_string(),
                        principal_id
                    ],
                )?;
            }
            tx.execute(
                "INSERT INTO workflow_versions(workflow_version_id, schema_version, visibility, content_hash, created_at_ms)
                 VALUES('wf.m284@1', 1, 'published', ?1, ?2)",
                params![wf_s, t],
            )?;
            for (rid, mid) in [(r1, m1), (r2, m2)] {
                tx.execute(
                    "INSERT INTO workflow_runs(run_id, mission_id, workflow_version_id, purpose, selection_reason, effective_bundle_hash, state, revision, started_at_ms)
                     VALUES(?1, ?2, 'wf.m284@1', 'operational', 'test', ?3, 'running', 1, ?4)",
                    params![rid.to_string(), mid.to_string(), wf_s, t],
                )?;
            }
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn t_m284_fiab_1597_activity_run_filter_excludes_other_mission_terminals() {
    let bench = R10Bench::new("m284-1597");
    let project_id = ProjectId::from_u128(0x1597_0001);
    let goal_id = GoalId::from_u128(0x1597_0002);
    let m1 = MissionId::from_u128(0x1597_0041);
    let m2 = MissionId::from_u128(0x1597_0042);
    let r1 = RunId::from_u128(0x1597_0051);
    let r2 = RunId::from_u128(0x1597_0053);

    bench
        .with_store(move |store| {
            let auth_s = store
                .daemon_state()
                .unwrap()
                .authority_generation
                .to_string();
            seed_two_missions_and_runs(store, project_id, goal_id, m1, m2, r1, r2);
            let uid = effective_uid();
            let principal_id = format!("principal:uid:{uid}");
            let ph = Sha256Digest::from_bytes(b"term-action").as_prefixed_str();
            // 2 terminaux actifs dans m1 (r1), 1 terminal actif dans m2 (r2).
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let t = now.as_i64();
                    for idx in 1_u128..=3 {
                        let mid = if idx <= 2 { m1 } else { m2 };
                        let rid = if idx <= 2 { r1 } else { r2 };
                        let aid = ActionId::from_u128(0x1597_1000 + idx).to_string();
                        let pid = Uuid::from_u128(0x1597_2000 + idx).to_string();
                        let lid = Uuid::from_u128(0x1597_3000 + idx).to_string();
                        let tid = Uuid::from_u128(0x1597_4000 + idx).to_string();
                        let rkey = format!("term:{idx}");
                        tx.execute(
                            "INSERT INTO resource_fences(authority_generation, resource_kind, resource_key, last_fence)
                             VALUES(?1, 'terminal', ?2, 1)",
                            params![auth_s, rkey],
                        )?;
                        tx.execute(
                            "INSERT INTO resource_leases(lease_id, authority_generation, resource_kind, resource_key, owner_type, owner_id, daemon_epoch, fence, boot_identity, ttl_ms, last_heartbeat_seq, expires_at_ms, state)
                             VALUES(?1, ?2, 'terminal', ?3, 'terminal', ?4, 1, 1, 'boot', 60000, 1, ?5, 'held')",
                            params![lid, auth_s, rkey, tid, t + 60_000],
                        )?;
                        tx.execute(
                            "INSERT INTO actions(action_id, origin_kind, control_principal_id, run_id, action_type, payload_hash, authorization_ref, policy_revision, authority_generation, daemon_epoch, fence, state, reconcile_strategy, revision, created_at_ms, project_id, updated_at_ms)
                             VALUES(?1, 'control_plane', ?2, ?3, 'shell', ?4, 'auth', 1, ?5, 1, 1, 'in_flight', 'manual_reconciliation', 1, ?6, ?7, ?6)",
                            params![
                                aid,
                                principal_id,
                                rid.to_string(),
                                ph,
                                auth_s,
                                t,
                                project_id.to_string()
                            ],
                        )?;
                        tx.execute(
                            "INSERT INTO processes(process_id, action_id, process_run_uuid, authority_generation, identity_backend, owner_uid, cwd_ref, state, last_observed_at_ms)
                             VALUES(?1, ?2, ?3, ?4, 'macos_proc_info', ?5, '/tmp', 'live', ?6)",
                            params![
                                pid,
                                aid,
                                Uuid::from_u128(0x1597_5000 + idx).to_string(),
                                auth_s,
                                i64::from(uid),
                                t
                            ],
                        )?;
                        let purpose_key = format!("shell-{idx}");
                        tx.execute(
                            "INSERT INTO terminal_sessions(terminal_id, process_id, mission_id, purpose_key, rows, cols, lease_id, input_seq, durable_log_seq, state)
                             VALUES(?1, ?2, ?3, ?4, 24, 80, ?5, 0, 0, 'ready')",
                            params![tid, pid, mid.to_string(), purpose_key, lid],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
        })
        .await;

    let handle = bench.start().await;
    let mut client = bench.connect(&handle).await;

    let q_r1 = client
        .query(&query_env(
            1,
            Some(project_id),
            "GetActivitySnapshot",
            json!({ "run_id": r1 }),
        ))
        .await
        .unwrap();
    let s_r1: GetActivitySnapshotResponse = serde_json::from_value(q_r1.result).unwrap();
    assert_eq!(s_r1.active_runs, 1);
    assert_eq!(
        s_r1.active_terminals, 2,
        "FIAB-1597: r1 doit compter 2 terminaux"
    );

    let q_r2 = client
        .query(&query_env(
            2,
            Some(project_id),
            "GetActivitySnapshot",
            json!({ "run_id": r2 }),
        ))
        .await
        .unwrap();
    let s_r2: GetActivitySnapshotResponse = serde_json::from_value(q_r2.result).unwrap();
    assert_eq!(s_r2.active_runs, 1);
    assert_eq!(
        s_r2.active_terminals, 1,
        "FIAB-1597: r2 doit compter 1 terminal"
    );

    let q_all = client
        .query(&query_env(
            3,
            Some(project_id),
            "GetActivitySnapshot",
            json!({}),
        ))
        .await
        .unwrap();
    let s_all: GetActivitySnapshotResponse = serde_json::from_value(q_all.result).unwrap();
    assert_eq!(s_all.active_terminals, 3);

    handle.shutdown_graceful("test").await.unwrap();
}

#[tokio::test]
async fn t_m284_fiab_1598_activity_mission_filter_includes_its_run_events() {
    let bench = R10Bench::new("m284-1598");
    let project_id = ProjectId::from_u128(0x1598_0001);
    let goal_id = GoalId::from_u128(0x1598_0002);
    let m1 = MissionId::from_u128(0x1598_0041);
    let m2 = MissionId::from_u128(0x1598_0042);
    let r1 = RunId::from_u128(0x1598_0051);
    let r2 = RunId::from_u128(0x1598_0052);

    bench
        .with_store(move |store| {
            let stream_id = store.daemon_state().unwrap().stream_id;
            seed_two_missions_and_runs(store, project_id, goal_id, m1, m2, r1, r2);
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let t = now.as_i64();
                    let items: [(i64, Uuid, Value); 5] = [
                        (1, m1.as_uuid(), json!({ "mission_id": m1 })),
                        (2, Uuid::from_u128(0x1598_9002), json!({ "run_id": r1 })),
                        (3, Uuid::from_u128(0x1598_9003), json!({ "run_id": r1 })),
                        (4, Uuid::from_u128(0x1598_9004), json!({ "run_id": r2 })),
                        (5, m1.as_uuid(), json!({ "mission_id": m1 })),
                    ];
                    for (seq, agg, payload) in items {
                        let payload_str = serde_json::to_string(&payload).unwrap();
                        let ph = Sha256Digest::from_bytes(payload_str.as_bytes()).as_prefixed_str();
                        tx.execute(
                            "INSERT INTO events(
                                event_id, stream_id, sequence, event_ordinal, event_type, schema_version, occurred_at_ms,
                                recorded_at_ms, project_id, aggregate_type, aggregate_id, aggregate_revision,
                                actor_id, actor_ref, correlation_id, causation_kind, causation_id,
                                payload_state, payload_hash, payload_json, sensitivity
                             ) VALUES(?1, ?2, ?3, ?3, 'ActionObserved', 1, ?4, ?4, ?5, 'action', ?6, 1,
                                      'actor', 'actor', ?7, 'external', 'ext-1598',
                                      'full', ?8, ?9, 'project')",
                            params![
                                Uuid::from_u128(0x1598_8000 + u128::try_from(seq).unwrap())
                                    .to_string(),
                                stream_id.to_string(),
                                seq,
                                t + seq,
                                project_id.to_string(),
                                agg.to_string(),
                                Uuid::from_u128(0x1598_7000 + u128::try_from(seq).unwrap())
                                    .to_string(),
                                ph,
                                payload_str
                            ],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
        })
        .await;

    let handle = bench.start().await;
    let mut client = bench.connect(&handle).await;

    let q_m1 = client
        .query(&query_env(
            1,
            Some(project_id),
            "GetActivitySnapshot",
            json!({ "mission_id": m1, "limit": 10 }),
        ))
        .await
        .unwrap();
    let s_m1: GetActivitySnapshotResponse = serde_json::from_value(q_m1.result).unwrap();
    let seqs_m1: Vec<u64> = s_m1
        .recent_events
        .iter()
        .map(|e| e.sequence.as_u64())
        .collect();
    assert_eq!(
        seqs_m1,
        vec![1, 2, 3, 5],
        "FIAB-1598: mission m1 doit inclure seqs 2 et 3 de r1"
    );

    let q_m1_r1 = client
        .query(&query_env(
            2,
            Some(project_id),
            "GetActivitySnapshot",
            json!({ "mission_id": m1, "run_id": r1, "limit": 10 }),
        ))
        .await
        .unwrap();
    let s_m1_r1: GetActivitySnapshotResponse = serde_json::from_value(q_m1_r1.result).unwrap();
    let seqs_m1_r1: Vec<u64> = s_m1_r1
        .recent_events
        .iter()
        .map(|e| e.sequence.as_u64())
        .collect();
    assert_eq!(seqs_m1_r1, vec![2, 3]);

    let q_m1_lim2 = client
        .query(&query_env(
            3,
            Some(project_id),
            "GetActivitySnapshot",
            json!({ "mission_id": m1, "limit": 2 }),
        ))
        .await
        .unwrap();
    let s_m1_lim2: GetActivitySnapshotResponse = serde_json::from_value(q_m1_lim2.result).unwrap();
    let seqs_lim2: Vec<u64> = s_m1_lim2
        .recent_events
        .iter()
        .map(|e| e.sequence.as_u64())
        .collect();
    assert_eq!(seqs_lim2, vec![3, 5]);

    let q_m2 = client
        .query(&query_env(
            4,
            Some(project_id),
            "GetActivitySnapshot",
            json!({ "mission_id": m2, "limit": 10 }),
        ))
        .await
        .unwrap();
    let s_m2: GetActivitySnapshotResponse = serde_json::from_value(q_m2.result).unwrap();
    let seqs_m2: Vec<u64> = s_m2
        .recent_events
        .iter()
        .map(|e| e.sequence.as_u64())
        .collect();
    assert_eq!(seqs_m2, vec![4]);

    handle.shutdown_graceful("test").await.unwrap();
}

#[tokio::test]
async fn t_m284_fiab_1599_activity_unknown_outcome_excludes_confirmed_by_evidence() {
    let bench = R10Bench::new("m284-1599-ipc");
    let project_id = ProjectId::from_u128(0x1599_1001);
    let goal_id = GoalId::from_u128(0x1599_1002);
    let m1 = MissionId::from_u128(0x1599_1041);
    let m2 = MissionId::from_u128(0x1599_1042);
    let r1 = RunId::from_u128(0x1599_1051);
    let r2 = RunId::from_u128(0x1599_1052);

    bench
        .with_store(move |store| {
            let auth_s = store
                .daemon_state()
                .unwrap()
                .authority_generation
                .to_string();
            seed_two_missions_and_runs(store, project_id, goal_id, m1, m2, r1, r2);
            let uid = effective_uid();
            let principal_id = format!("principal:uid:{uid}");
            let ph = Sha256Digest::from_bytes(b"act-1599-ipc").as_prefixed_str();
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let t = now.as_i64();
                    let rows: [(u128, RunId, Option<&str>); 4] = [
                        (1, r1, Some("external_effect_confirmed_by_evidence")),
                        (2, r2, Some("external_effect_confirmed_by_evidence")),
                        (3, r2, None),
                        (4, r2, Some("manual_review_pending")),
                    ];
                    for (idx, rid, disp) in rows {
                        tx.execute(
                            "INSERT INTO actions(action_id, origin_kind, control_principal_id, run_id, action_type, payload_hash, authorization_ref, policy_revision, authority_generation, daemon_epoch, fence, state, reconcile_strategy, revision, created_at_ms, project_id, disposition, updated_at_ms)
                             VALUES(?1, 'control_plane', ?2, ?3, 'http', ?4, 'auth', 1, ?5, 1, ?6, 'outcome_unknown', 'observe_then_decide', 1, ?7, ?8, ?9, ?7)",
                            params![
                                ActionId::from_u128(0x1599_2000 + idx).to_string(),
                                principal_id,
                                rid.to_string(),
                                ph,
                                auth_s,
                                i64::try_from(idx).unwrap(),
                                t,
                                project_id.to_string(),
                                disp
                            ],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
        })
        .await;

    let handle = bench.start().await;
    let mut client = bench.connect(&handle).await;

    let q_all = client
        .query(&query_env(
            1,
            Some(project_id),
            "GetActivitySnapshot",
            json!({}),
        ))
        .await
        .unwrap();
    let s_all: GetActivitySnapshotResponse = serde_json::from_value(q_all.result).unwrap();
    assert_eq!(
        s_all.unknown_outcome_actions, 2,
        "FIAB-1599: seules les 2 non confirmées comptent"
    );

    let q_r1 = client
        .query(&query_env(
            2,
            Some(project_id),
            "GetActivitySnapshot",
            json!({ "run_id": r1 }),
        ))
        .await
        .unwrap();
    let s_r1: GetActivitySnapshotResponse = serde_json::from_value(q_r1.result).unwrap();
    assert_eq!(
        s_r1.unknown_outcome_actions, 0,
        "FIAB-1599: r1 résolu doit rendre 0"
    );

    handle.shutdown_graceful("test").await.unwrap();
}

#[tokio::test]
async fn t_m284_fiab_1600_read_evidence_binary_octet_stream_returns_standard_base64() {
    let bench = R10Bench::new("m284-1600");
    let project_id = ProjectId::from_u128(0x1600_0001);
    let goal_id = GoalId::from_u128(0x1600_0002);
    let m1 = MissionId::from_u128(0x1600_0041);
    let m2 = MissionId::from_u128(0x1600_0042);
    let r1 = RunId::from_u128(0x1600_0051);
    let r2 = RunId::from_u128(0x1600_0052);
    let ev_bin_1 = EvidenceId::from_uuid(Uuid::from_u128(0x1600_E001));
    let ev_bin_2 = EvidenceId::from_uuid(Uuid::from_u128(0x1600_E002));
    let ev_txt = EvidenceId::from_uuid(Uuid::from_u128(0x1600_E003));

    bench
        .with_store(move |store| {
            seed_two_missions_and_runs(store, project_id, goal_id, m1, m2, r1, r2);
            let h1 = stage_cas_object(
                store,
                &[0x00, 0xFF, 0x80, 0x41],
                "application/octet-stream",
                "evidence",
                "ev-bin-1",
            );
            let h2 = stage_cas_object(
                store,
                &[0xFF, 0xFE, 0xFD],
                "application/octet-stream; charset=binary",
                "evidence",
                "ev-bin-2",
            );
            let h3 = stage_cas_object(
                store,
                b"texte clair utf8",
                "text/plain",
                "evidence",
                "ev-txt",
            );
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let t = now.as_i64();
                    for (eid, hash) in [(ev_bin_1, h1), (ev_bin_2, h2), (ev_txt, h3)] {
                        tx.execute(
                            "INSERT INTO evidence(evidence_id, kind, run_id, object_hash, producer_id, observed_at_ms, schema_version, availability)
                             VALUES(?1, 'observation', ?2, ?3, 'prod-1600', ?4, 1, 'available')",
                            params![eid.to_string(), r1.to_string(), hash.as_prefixed_str(), t],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
        })
        .await;

    let handle = bench.start().await;
    let mut client = bench.connect(&handle).await;

    let q1 = client
        .query(&query_env(
            1,
            Some(project_id),
            "ReadEvidence",
            json!({ "evidence_id": ev_bin_1 }),
        ))
        .await
        .unwrap();
    let r_bin1: ReadEvidenceResponse = serde_json::from_value(q1.result).unwrap();
    assert_eq!(r_bin1.total_bytes, 4);
    assert_eq!(r_bin1.media_type, "application/octet-stream");
    assert_eq!(r_bin1.content.as_deref(), Some("AP+AQQ=="));
    assert!(!r_bin1.has_more);

    let q2 = client
        .query(&query_env(
            2,
            Some(project_id),
            "ReadEvidence",
            json!({ "evidence_id": ev_bin_2 }),
        ))
        .await
        .unwrap();
    let r_bin2: ReadEvidenceResponse = serde_json::from_value(q2.result).unwrap();
    assert_eq!(r_bin2.total_bytes, 3);
    assert_eq!(r_bin2.content.as_deref(), Some("//79"));
    assert!(!r_bin2.has_more);

    let q3 = client
        .query(&query_env(
            3,
            Some(project_id),
            "ReadEvidence",
            json!({ "evidence_id": ev_txt }),
        ))
        .await
        .unwrap();
    let r_txt: ReadEvidenceResponse = serde_json::from_value(q3.result).unwrap();
    assert_eq!(r_txt.content.as_deref(), Some("texte clair utf8"));

    handle.shutdown_graceful("test").await.unwrap();
}

#[tokio::test]
async fn t_m284_fiab_1601_list_reports_marks_markdown_and_html_partial_when_content_unavailable() {
    let bench = R10Bench::new("m284-1601");
    let project_id = ProjectId::from_u128(0x1601_0001);
    let goal_id = GoalId::from_u128(0x1601_0002);
    let m1 = MissionId::from_u128(0x1601_0041);
    let m2 = MissionId::from_u128(0x1601_0042);
    let r1 = RunId::from_u128(0x1601_0051);
    let r2 = RunId::from_u128(0x1601_0052);

    bench
        .with_store(move |store| {
            seed_two_missions_and_runs(store, project_id, goal_id, m1, m2, r1, r2);
        })
        .await;

    let handle = bench.start().await;
    let mut client = bench.connect(&handle).await;

    for (idx, fmt) in [(1_u128, "json"), (2_u128, "markdown"), (3_u128, "html")] {
        let env = cmd_env(
            &client,
            0x1601_0000 + idx,
            Some(project_id),
            r1.as_uuid(),
            "CreateReportSnapshot",
            json!({
                "subject_kind": "run",
                "subject_id": r1.to_string(),
                "boundary": "current_transactional_snapshot",
                "format": fmt,
                "sections": ["evidence"]
            }),
        );
        let rcpt = client.send_command(&env).await.unwrap();
        assert!(rcpt.result_ref.as_deref().unwrap().starts_with("report:"));
    }

    let list_before: ListReportsResponse = serde_json::from_value(
        client
            .query(&query_env(10, Some(project_id), "ListReports", json!({})))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(list_before.items.len(), 3);
    for item in &list_before.items {
        assert_eq!(
            item.status, "complete",
            "fmt={:?} attendu complete avant suppression",
            item.format
        );
    }

    let artifacts_dir = bench.data.path().join("artifacts");
    let backup_dir = bench.data.path().join("artifacts-bak");
    fs::rename(&artifacts_dir, &backup_dir).unwrap();
    fs::create_dir_all(&artifacts_dir).unwrap();

    let list_missing: ListReportsResponse = serde_json::from_value(
        client
            .query(&query_env(11, Some(project_id), "ListReports", json!({})))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(list_missing.items.len(), 3);
    for item in &list_missing.items {
        assert_eq!(
            item.status, "partial",
            "FIAB-1601: fmt={:?} sans contenu CAS doit être classé partial",
            item.format
        );
    }

    fs::remove_dir_all(&artifacts_dir).unwrap();
    fs::rename(&backup_dir, &artifacts_dir).unwrap();

    let list_restored: ListReportsResponse = serde_json::from_value(
        client
            .query(&query_env(12, Some(project_id), "ListReports", json!({})))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    for item in &list_restored.items {
        assert_eq!(
            item.status, "complete",
            "FIAB-1601: fmt={:?} doit redevenir complete",
            item.format
        );
    }

    handle.shutdown_graceful("test").await.unwrap();
}

#[tokio::test]
async fn t_m284_fiab_1602_export_report_uses_sealed_source_evidence_ids_and_excludes_late_arrivals()
{
    let bench = R10Bench::new("m284-1602-ipc");
    let project_id = ProjectId::from_u128(0x1602_1001);
    let goal_id = GoalId::from_u128(0x1602_1002);
    let m1 = MissionId::from_u128(0x1602_1041);
    let m2 = MissionId::from_u128(0x1602_1042);
    let r1 = RunId::from_u128(0x1602_1051);
    let r2 = RunId::from_u128(0x1602_1052);
    let ev_initial = EvidenceId::from_uuid(Uuid::from_u128(0x1602_E001));
    let ev_late = EvidenceId::from_uuid(Uuid::from_u128(0x1602_E002));

    let ev_hash = bench
        .with_store(move |store| {
            seed_two_missions_and_runs(store, project_id, goal_id, m1, m2, r1, r2);
            let h = stage_cas_object(
                store,
                br#"{"claim":"initial-1602"}"#,
                "application/json",
                "evidence",
                "ev-initial",
            );
            let oh = h.as_prefixed_str();
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    tx.execute(
                        "INSERT INTO evidence(evidence_id, kind, run_id, object_hash, producer_id, observed_at_ms, schema_version, availability)
                         VALUES(?1, 'claim', ?2, ?3, 'prod-init', ?4, 1, 'available')",
                        params![ev_initial.to_string(), r1.to_string(), oh, now.as_i64() - 100],
                    )?;
                    Ok(())
                })
                .unwrap();
            h
        })
        .await;

    let handle = bench.start().await;
    let mut client = bench.connect(&handle).await;

    let create_cmd = cmd_env(
        &client,
        0x1602_2001,
        Some(project_id),
        r1.as_uuid(),
        "CreateReportSnapshot",
        json!({
            "subject_kind": "run",
            "subject_id": r1.to_string(),
            "boundary": "current_transactional_snapshot",
            "format": "json",
            "sections": ["evidence"]
        }),
    );
    let rcpt = client.send_command(&create_cmd).await.unwrap();
    let report_id: Uuid = rcpt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .parse()
        .unwrap();
    handle.shutdown_graceful("test").await.unwrap();

    // Insérer une déclaration arrivée APRÈS la capture mais antidatée (observed_at_ms = capture - 31 ms).
    bench
        .with_store(move |store| {
            let created_at_ms: i64 = store
                .read_snapshot(|conn, _| {
                    Ok(conn.query_row(
                        "SELECT created_at_ms FROM report_snapshots WHERE report_id = ?1",
                        [report_id.to_string()],
                        |r| r.get(0),
                    )?)
                })
                .unwrap();
            let oh = ev_hash.as_prefixed_str();
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                    tx.execute(
                        "INSERT INTO evidence(evidence_id, kind, run_id, object_hash, producer_id, observed_at_ms, schema_version, availability)
                         VALUES(?1, 'claim', ?2, ?3, 'prod-late', ?4, 1, 'available')",
                        params![ev_late.to_string(), r1.to_string(), oh, created_at_ms - 31],
                    )?;
                    Ok(())
                })
                .unwrap();
        })
        .await;

    // Réexporter R1 : le manifeste exporté ne doit contenir QUE ev_initial (jamais ev_late).
    let handle2 = bench.start().await;
    let mut client2 = bench.connect(&handle2).await;
    let export_cmd = cmd_env(
        &client2,
        0x1602_2002,
        Some(project_id),
        report_id,
        "ExportReport",
        json!({
            "report_id": report_id,
            "format": "json",
            "include_evidence_refs": true
        }),
    );
    let exp_rcpt = client2.send_command(&export_cmd).await.unwrap();
    let result_ref = exp_rcpt.result_ref.as_deref().unwrap();
    let (_, digest) = result_ref
        .split_once(":sha256:")
        .unwrap_or_else(|| panic!("result_ref export inattendu: {result_ref}"));
    let hash_s = format!("sha256:{digest}");
    handle2.shutdown_graceful("test").await.unwrap();

    let artifacts_root = bench.data.path().join("artifacts");
    let export_doc: Value = bench
        .with_store(move |store| {
            store
                .read_snapshot(|conn, _| {
                    let rel: String = conn.query_row(
                        "SELECT relative_path FROM object_records WHERE object_hash = ?1",
                        [hash_s.as_str()],
                        |r| r.get(0),
                    )?;
                    let bytes = fs::read(artifacts_root.join(rel)).unwrap();
                    Ok(serde_json::from_slice(&bytes).unwrap())
                })
                .unwrap()
        })
        .await;
    let refs = export_doc["evidence_refs"].as_array().unwrap();
    assert_eq!(
        refs.len(),
        1,
        "FIAB-1602: la réexportation de R1 ne doit citer que la seule preuve scellée : {refs:?}"
    );
    assert_eq!(refs[0]["evidence_id"], ev_initial.to_string());
}
