// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration E2E sur démon réel et socket Unix couvrant les correctifs
//! de l'audit `g0009-audit` (Batch 2 `GIT-01..03`, Batch 3 `D009-01..02` / `D016-01..03`).

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing,
    clippy::similar_names,
    reason = "Suite d'intégration E2E exerçant les opérations IPC réelles sur démon Unleash"
)]

use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::TempDir;
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{
    AuthVerifierPort, AuthenticatedSession, Capability, DaemonConfig, DaemonHandle,
    DaemonStartOutcome, PeerUidAuthVerifier, UnleashDaemon,
};
use unleash_domain::{
    ActionId, ActorId, CommandId, DiscoveryReceiptId, EvidenceId, GoalId, MissionId, ProjectId,
    RequestId, Revision, RunId, Sha256Digest, WorktreeId,
};
use unleash_platform::effective_uid;
use unleash_protocol::dto::{
    GetWorkspaceDiffResponse, ListReportsResponse, ReportSnapshotProjection,
    SearchKnowledgeResponse, WorkspaceProjection, WorkspaceState,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, HelloRequest, ProtocolVersion, QueryEnvelope,
    QueryResponse, ReceiptState, canonicalize_to_vec,
};
use unleash_store::{
    PrepareObjectRequest, PublishObjectReferenceRequest, StoreConfig, UnleashStore,
    WriteCriticality,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

struct ScopedVerifier {
    allowed_project: ProjectId,
}

impl AuthVerifierPort for ScopedVerifier {
    fn authenticate_peer(
        &self,
        peer: unleash_platform::PeerCredentials,
        hello: &HelloRequest,
    ) -> Result<AuthenticatedSession, unleash_protocol::IpcError> {
        if hello.capabilities.iter().any(|c| c == "scope:a") {
            let mut caps = HashSet::new();
            caps.insert(Capability::QueryState);
            caps.insert(Capability::ManageProjects);
            caps.insert(Capability::ManageMissions);
            let mut allowed = HashSet::new();
            allowed.insert(self.allowed_project);
            return Ok(AuthenticatedSession {
                peer_creds: peer,
                client_kind: hello.client_kind,
                actor_ref: format!("scoped:uid:{}", peer.uid),
                actor_id: ActorId::new(format!("scoped:uid:{}", peer.uid)).unwrap(),
                capabilities: caps,
                allowed_projects: Some(allowed),
            });
        }
        if hello.capabilities.iter().any(|c| c == "scope:other") {
            let mut caps = HashSet::new();
            caps.insert(Capability::QueryState);
            caps.insert(Capability::ManageProjects);
            caps.insert(Capability::ManageMissions);
            let mut allowed = HashSet::new();
            allowed.insert(ProjectId::from_u128(0xBAD9_0001));
            return Ok(AuthenticatedSession {
                peer_creds: peer,
                client_kind: hello.client_kind,
                actor_ref: format!("other:uid:{}", peer.uid),
                actor_id: ActorId::new(format!("other:uid:{}", peer.uid)).unwrap(),
                capabilities: caps,
                allowed_projects: Some(allowed),
            });
        }
        PeerUidAuthVerifier.authenticate_peer(peer, hello)
    }
}

struct AuditBench {
    data: TempDir,
    _rdv: TempDir,
    config: DaemonConfig,
}

impl AuditBench {
    fn new(prefix: &str, allowed_project: ProjectId) -> Self {
        let data = local_test_dir(&format!("{prefix}-dat")).unwrap();
        let rdv = local_test_dir(&format!("{prefix}-rdv")).unwrap();
        std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let config = DaemonConfig {
            data_root: Some(data.path().to_path_buf()),
            rendezvous_dir: Some(rdv.path().to_path_buf()),
            auth_verifier: Arc::new(ScopedVerifier { allowed_project }),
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

    async fn start(&self) -> DaemonHandle {
        let DaemonStartOutcome::Started(handle) =
            UnleashDaemon::start(self.config.clone()).await.unwrap()
        else {
            panic!("daemon attendu démarré");
        };
        handle
    }

    async fn connect(&self, handle: &DaemonHandle, caps: Vec<&str>) -> UnleashClient {
        UnleashClient::connect(
            ClientConfig::new(
                handle.socket_path().to_path_buf(),
                ClientKind::Cli,
                "t_audit_w3f_bughunt",
            )
            .with_capabilities(caps.into_iter().map(str::to_owned).collect()),
        )
        .await
        .unwrap()
    }
}

fn cmd_env(
    client: &UnleashClient,
    id: u128,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    expected_revision: Revision,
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
        expected_revision,
        command_type: command_type.to_owned(),
        payload: serde_json::from_value(payload).unwrap(),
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

fn assert_query_error(res: Result<QueryResponse, ClientError>, expected: ErrorCode) {
    match res.unwrap_err() {
        ClientError::Remote(err) => {
            assert_eq!(err.code, expected, "erreur IPC inattendue: {err:?}")
        }
        other => panic!("attendu ClientError::Remote({expected:?}), reçu {other:?}"),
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
            source_field: String::from("test_fixture"),
        })
        .unwrap();
    hash
}

fn decode_base64_std(encoded: &str) -> Vec<u8> {
    fn val(b: u8) -> u8 {
        match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => panic!("caractère base64 invalide: {b}"),
        }
    }
    let bytes = encoded.as_bytes();
    assert_eq!(bytes.len() % 4, 0, "base64 non aligné");
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks_exact(4) {
        let a = val(chunk[0]);
        let b = val(chunk[1]);
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2]);
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3]);
                out.push((c << 6) | d);
            }
        }
    }
    out
}

#[derive(Deserialize)]
struct ExportBlockWire {
    project_id: Option<ProjectId>,
    artifact_ref: Value,
    offset_bytes: u64,
    data_base64: String,
    next_offset_bytes: Option<u64>,
}

async fn read_export_via_ipc(
    client: &mut UnleashClient,
    project_id: ProjectId,
    artifact_ref: Value,
    chunk_limit: usize,
) -> (Vec<u8>, Value) {
    let mut offset = 0_u64;
    let mut req_seq = 0xAA00_0000_u128 + offset as u128;
    let mut assembled = Vec::new();
    let mut last_ref = Value::Null;
    loop {
        req_seq += 1;
        let q = query_env(
            req_seq,
            Some(project_id),
            "ReadArtifact",
            json!({
                "artifact_ref": artifact_ref.clone(),
                "offset_bytes": offset,
                "limit_bytes": chunk_limit,
            }),
        );
        let resp = client.query(&q).await.unwrap();
        let block: ExportBlockWire = serde_json::from_value(resp.result).unwrap();
        assert_eq!(block.project_id, Some(project_id));
        assert_eq!(block.offset_bytes, offset);
        let decoded = decode_base64_std(&block.data_base64);
        assert!(decoded.len() <= chunk_limit);
        assembled.extend_from_slice(&decoded);
        last_ref = block.artifact_ref;
        match block.next_offset_bytes {
            Some(next) => {
                assert_eq!(next, offset + u64::try_from(decoded.len()).unwrap());
                offset = next;
            }
            None => break,
        }
    }
    (assembled, last_ref)
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Audit Test")
        .env("GIT_AUTHOR_EMAIL", "audit@example.test")
        .env("GIT_COMMITTER_NAME", "Audit Test")
        .env("GIT_COMMITTER_EMAIL", "audit@example.test")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} échoué: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

// ============================================================================
// BATCH 3 : D009-01 & D009-02 (SearchKnowledge couverture + provenance individuelle)
// ============================================================================

#[tokio::test]
async fn t_d009_01_02_search_knowledge_coverage_limitations_and_individual_proof() {
    let proj_a = ProjectId::from_u128(0xD009_0001);
    let bench = AuditBench::new("d009-e2e", proj_a);
    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, vec![]).await;
    let mut scoped_a = bench.connect(&handle, vec!["scope:a"]).await;

    cli.send_command(&cmd_env(
        &cli,
        1,
        Some(proj_a),
        proj_a.as_uuid(),
        Revision::INITIAL,
        "CreateProject",
        json!({"name": "D009 Project", "weight": 1}),
    ))
    .await
    .unwrap();

    // D009-01 : sans index actif, fraîcheur `any` renvoie items=[], MAIS annonce coverage_status/freshness_status/limitations !
    let empty_no_index: SearchKnowledgeResponse = serde_json::from_value(
        scoped_a
            .query(&query_env(
                2,
                Some(proj_a),
                "SearchKnowledge",
                json!({"query": "sym_missing", "freshness": "any"}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert!(empty_no_index.items.is_empty());
    assert_eq!(
        empty_no_index.coverage_status.as_deref(),
        Some("unavailable")
    );
    assert_eq!(
        empty_no_index.freshness_status.as_deref(),
        Some("unavailable")
    );
    assert!(
        !empty_no_index.limitations.is_empty(),
        "D009-01: SearchKnowledge sans index doit exposer des limitations même si items=[]"
    );

    // D009-01 : fraîcheur stricte `fresh` reste refusée via IndexStale.
    assert_query_error(
        scoped_a
            .query(&query_env(
                3,
                Some(proj_a),
                "SearchKnowledge",
                json!({"freshness": "fresh"}),
            ))
            .await,
        ErrorCode::ResourceBusy,
    );

    // Insérer un symbole registry_entries dépourvu de digest/date/méthode propre (D009-02).
    drop(scoped_a);
    drop(cli);
    handle
        .shutdown_graceful("seed registry_entries")
        .await
        .unwrap();
    {
        let store = UnleashStore::open(bench.store_config()).unwrap();
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                tx.execute(
                    "INSERT INTO registry_entries(entry_kind, scope_kind, scope_owner_key, entry_id, state, revision)
                     VALUES('skill', 'project', ?1, 'skill.audit_unverified_symbol', 'active', 1)",
                    [proj_a.to_string()],
                )?;
                Ok(())
            })
            .unwrap();
        store.shutdown().unwrap();
    }

    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, vec![]).await;
    let mut scoped_a = bench.connect(&handle, vec!["scope:a"]).await;

    // Construire une génération d'index active courante via RebuildIndex
    let r_reb = cli
        .send_command(&cmd_env(
            &cli,
            4,
            Some(proj_a),
            Uuid::from_u128(0xD009_0010),
            Revision::INITIAL,
            "RebuildIndex",
            json!({"scope": "project", "reason": "index courant"}),
        ))
        .await
        .unwrap();
    assert_eq!(r_reb.state, ReceiptState::Completed);

    // Index courant + terme absent -> vide mais coverage_status=complete, freshness_status=fresh, limitations=[]
    let empty_indexed: SearchKnowledgeResponse = serde_json::from_value(
        scoped_a
            .query(&query_env(
                5,
                Some(proj_a),
                "SearchKnowledge",
                json!({"query": "definitely_absent_symbol_xyz", "freshness": "any"}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert!(empty_indexed.items.is_empty());
    assert_eq!(empty_indexed.coverage_status.as_deref(), Some("complete"));
    assert_eq!(empty_indexed.freshness_status.as_deref(), Some("fresh"));
    assert!(empty_indexed.limitations.is_empty());

    // D009-02 : dans un index `fresh`, le snapshot avec preuve est `verified`, mais le symbole sans
    // méthode/digest/date reste `unverified` !
    let all_fresh: SearchKnowledgeResponse = serde_json::from_value(
        scoped_a
            .query(&query_env(
                6,
                Some(proj_a),
                "SearchKnowledge",
                json!({"freshness": "fresh"}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    let reg_item = all_fresh
        .items
        .iter()
        .find(|i| i.title == "skill.audit_unverified_symbol")
        .expect("symbole registry_entries attendu");
    assert_eq!(reg_item.confidence, "unverified");
    let reg_prov = reg_item.provenance.as_ref().expect("provenance typée");
    assert_eq!(reg_prov.source_kind, "registry_entry");
    assert_eq!(reg_prov.method, None);
    assert_eq!(reg_prov.digest, None);
    assert_eq!(reg_prov.observed_at_ms, None);

    let snap_item = all_fresh
        .items
        .iter()
        .find(|i| i.kind == "snapshot")
        .expect("snapshot indexé attendu");
    assert_eq!(snap_item.confidence, "verified");
    let snap_prov = snap_item.provenance.as_ref().expect("provenance snapshot");
    assert_eq!(snap_prov.source_kind, "source_snapshot");
    assert!(snap_prov.digest.is_some());
    assert!(snap_prov.observed_at_ms.is_some());
    assert!(snap_prov.method.is_some());

    drop(scoped_a);
    drop(cli);
    handle.shutdown_graceful("fin d009").await.unwrap();
}

// ============================================================================
// BATCH 3 : D016-01, D016-02 & D016-03 (Sections/coûts, ReadArtifact export, isolation missions)
// ============================================================================

#[tokio::test]
async fn t_d016_01_02_03_report_sections_export_read_artifact_and_mission_isolation() {
    let proj_a = ProjectId::from_u128(0xD016_0001);
    let proj_b = ProjectId::from_u128(0xD016_0002);
    let bench = AuditBench::new("d016-e2e", proj_a);
    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, vec![]).await;

    for (idx, (pid, name)) in [(proj_a, "D016 A"), (proj_b, "D016 B")]
        .into_iter()
        .enumerate()
    {
        cli.send_command(&cmd_env(
            &cli,
            u128::try_from(idx + 1).unwrap(),
            Some(pid),
            pid.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({"name": name, "weight": 1}),
        ))
        .await
        .unwrap();
    }

    let auth_gen = cli.hello().authority_generation;
    drop(cli);
    handle.shutdown_graceful("seed d016").await.unwrap();

    let mission_1 = MissionId::from_u128(0xD016_1001);
    let mission_2 = MissionId::from_u128(0xD016_1002);
    let run_1 = RunId::from_u128(0xD016_2001);
    let run_2 = RunId::from_u128(0xD016_2002);
    let ev_m1 = EvidenceId::from_u128(0xD016_3001);
    let ev_m2 = EvidenceId::from_u128(0xD016_3002);
    let act_m1 = ActionId::from_u128(0xD016_4001);
    let act_m2 = ActionId::from_u128(0xD016_4002);

    {
        let store = UnleashStore::open(bench.store_config()).unwrap();
        let owner = format!("uid:{}", effective_uid());
        let _ = store.register_principal(&owner, "user", &owner);

        let wf_bytes =
            canonicalize_to_vec(&json!({"schema_version": "unleash.workflow.v1"})).unwrap();
        let wf_hash = stage_cas_object(
            &store,
            &wf_bytes,
            "application/json",
            "project",
            &proj_a.to_string(),
        );
        let ev1_hash = stage_cas_object(
            &store,
            b"{\"mission\":1,\"ok\":true}",
            "application/json",
            "project",
            &proj_a.to_string(),
        );
        let ev2_hash = stage_cas_object(
            &store,
            b"{\"mission\":2,\"ok\":true}",
            "application/json",
            "project",
            &proj_a.to_string(),
        );

        let disc_bytes = canonicalize_to_vec(&json!({"receipt": "d016"})).unwrap();
        let disc_hash = stage_cas_object(
            &store,
            &disc_bytes,
            "application/json",
            "project",
            &proj_a.to_string(),
        );
        let disc_id = DiscoveryReceiptId::from_u128(0xD016_5001);

        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let ts = now.as_i64();
                let auth_s = auth_gen.to_string();
                let trig_id = Uuid::from_u128(0xD016_6001).to_string();
                let stream_id: String = tx.query_row(
                    "SELECT stream_id FROM daemon_state WHERE singleton = 1",
                    [],
                    |r| r.get(0),
                )?;
                let goal_id = GoalId::from_u128(0xD016_1000).to_string();
                let sess_id = Uuid::from_u128(0xD016_7001).to_string();
                let man_id = Uuid::from_u128(0xD016_7002).to_string();

                tx.execute(
                    "INSERT INTO workflow_versions(workflow_version_id, schema_version, visibility, content_hash, created_at_ms, publication_project_id)
                     VALUES('wfv-d016', 1, 'published', ?1, ?2, ?3)",
                    params![wf_hash.as_prefixed_str(), ts, proj_a.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO effective_bundles(bundle_hash, schema_version, role_version_id, workflow_version_id, requested_model_profile_version_id, allowed_model_policy_hash, initial_context_manifest_id, scope_id, scope_revision, content_object_hash)
                     VALUES(?1, 1, 'role:d016:v1', 'wfv-d016', 'prof:d016', ?1, ?2, ?3, 1, ?1)",
                    params![wf_hash.as_prefixed_str(), man_id, proj_a.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO goals(goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, owner_epoch, completion_policy, state, definition_ref, revision, created_at_ms)
                     VALUES(?1, ?2, 'user', ?3, NULL, 0, 'human', 'active', 'goal:d016', 1, ?4)",
                    params![goal_id, proj_a.to_string(), owner, ts],
                )?;

                for (mid, rid) in [(mission_1, run_1), (mission_2, run_2)] {
                    tx.execute(
                        "INSERT INTO missions(mission_id, goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, completion_policy, leader_agent_id, worktree_id, state, revision)
                         VALUES(?1, ?2, ?3, 'user', ?4, NULL, 'human', NULL, NULL, 'active', 1)",
                        params![mid.to_string(), goal_id, proj_a.to_string(), owner],
                    )?;
                    tx.execute(
                        "INSERT INTO workflow_runs(run_id, mission_id, workflow_version_id, selection_reason, effective_bundle_hash, state, revision, started_at_ms)
                         VALUES(?1, ?2, 'wfv-d016', 'd016-test', ?3, 'succeeded', 1, ?4)",
                        params![rid.to_string(), mid.to_string(), wf_hash.as_prefixed_str(), ts],
                    )?;
                }

                for (aid, mid, rid) in [(act_m1, mission_1, run_1), (act_m2, mission_2, run_2)] {
                    tx.execute(
                        "INSERT INTO actions(
                            action_id, origin_kind, control_principal_id, run_id, step_id,
                            invocation_id, attempt_id, replay_worker_id, action_type, payload_hash,
                            authorization_ref, policy_revision, resource_lease_id, authority_generation,
                            daemon_epoch, fence, state, reconcile_strategy, provider_idempotency_key,
                            revision, created_at_ms, project_id, subject_kind, subject_id, updated_at_ms
                         ) VALUES(
                            ?1, 'control_plane', ?2, ?3, NULL,
                            NULL, NULL, NULL, 'DeliverableOp', ?4,
                            NULL, 0, NULL, ?5,
                            1, 1, 'observed_success', 'read_only_retryable', NULL,
                            1, ?6, ?7, 'mission', ?8, ?6
                         )",
                        params![
                            aid.to_string(),
                            owner,
                            rid.to_string(),
                            wf_hash.as_prefixed_str(),
                            auth_s,
                            ts,
                            proj_a.to_string(),
                            mid.to_string(),
                        ],
                    )?;
                }

                for (eid, aid, rid, h) in [
                    (ev_m1, act_m1, run_1, ev1_hash),
                    (ev_m2, act_m2, run_2, ev2_hash),
                ] {
                    tx.execute(
                        "INSERT INTO evidence(evidence_id, kind, action_id, run_id, snapshot_ref, object_hash, producer_id, observed_at_ms, schema_version, supersedes_id, availability)
                         VALUES(?1, 'observation', ?2, ?3, 'snap-d016', ?4, ?5, ?6, 1, NULL, 'available')",
                        params![
                            eid.to_string(),
                            aid.to_string(),
                            rid.to_string(),
                            h.as_prefixed_str(),
                            owner,
                            ts
                        ],
                    )?;
                }

                // Discovery use sur act_m1
                tx.execute(
                    "INSERT INTO discovery_receipts(discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms)
                     VALUES(?1, ?2, 'proceed', ?3, ?4)",
                    params![disc_id.to_string(), auth_s, disc_hash.as_prefixed_str(), ts],
                )?;
                let rec_cmd_id = Uuid::from_u128(0xD016_7100).to_string();
                let rec_rcpt_id = Uuid::from_u128(0xD016_7101).to_string();
                tx.execute(
                    "INSERT INTO command_receipts(actor_id, command_id, authority_generation, receipt_id, request_id, command_type, command_digest, aggregate_id, state, response_state, response_json, response_retained_until_ms, committed_at_ms)
                     VALUES(?1, ?2, ?3, ?4, ?2, 'AttachDiscoveryReceipt', ?5, ?2, 'completed', 'full', '{}', ?6, ?7)",
                    params![owner, rec_cmd_id, auth_s, rec_rcpt_id, wf_hash.as_prefixed_str(), ts + 86_400_000, ts],
                )?;
                tx.execute(
                    "INSERT INTO discovery_uses(use_id, discovery_receipt_id, project_id, use_kind, predecessor_use_id, action_id, target_kind, target_id, target_version, target_digest, before_cursor_json, after_cursor_json, command_receipt_id, recorded_at_ms)
                     VALUES('use-m1', ?1, ?2, 'authorization', NULL, ?3, 'mission', ?4, NULL, NULL, NULL, NULL, ?5, ?6)",
                    params![disc_id.to_string(), proj_a.to_string(), act_m1.to_string(), mission_1.to_string(), rec_rcpt_id, ts],
                )?;

                // Compte budget + réservation `settled` (12500 µUSD) sur M1 et `unknown` sur M2
                tx.execute(
                    "INSERT INTO budget_accounts(account_id, scope_type, scope_id, currency, limit_micros, spent_micros, reserved_micros, revision)
                     VALUES('acct-d016', 'project', ?1, 'USD', 1000000, 12500, 1000, 1)",
                    [proj_a.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO budget_reservations(reservation_id, account_id, action_id, reserved_micros, settled_micros, state, pricing_version, max_request_hash)
                     VALUES('res-m1', 'acct-d016', ?1, 20000, 12500, 'settled', 'v1', ?2)",
                    params![act_m1.to_string(), wf_hash.as_prefixed_str()],
                )?;
                tx.execute(
                    "INSERT INTO budget_reservations(reservation_id, account_id, action_id, reserved_micros, settled_micros, state, pricing_version, max_request_hash)
                     VALUES('res-m2', 'acct-d016', ?1, 5000, NULL, 'unknown', 'v1', ?2)",
                    params![act_m2.to_string(), wf_hash.as_prefixed_str()],
                )?;

                // Lier les variables inutilisées au compilateur sqlite pour garder l'insertion clean
                let _ = (&trig_id, &stream_id, &sess_id);
                Ok(())
            })
            .unwrap();
        store.shutdown().unwrap();
    }

    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, vec![]).await;
    let mut scoped_a = bench.connect(&handle, vec!["scope:a"]).await;
    let mut other_cli = bench.connect(&handle, vec!["scope:other"]).await;

    // 1. D016-01 : rapport M1 avec toutes sections canoniques + costs -> status="complete", sections peuplées
    let r_m1 = cli
        .send_command(&cmd_env(
            &cli,
            10,
            Some(proj_a),
            Uuid::from_u128(0xD016_A001),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({
                "subject": {"kind": "mission", "id": mission_1.to_string()},
                "format": "json",
                "sections": ["outcome", "deliverables", "evidence", "discovery", "uncertainties", "costs"]
            }),
        ))
        .await
        .unwrap();
    let rep_m1_id = r_m1
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .to_owned();
    let rep_m1: ReportSnapshotProjection = serde_json::from_value(
        scoped_a
            .query(&query_env(
                11,
                Some(proj_a),
                "GetReportSnapshot",
                json!({"report_id": rep_m1_id}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(rep_m1.status, "complete");
    assert_eq!(rep_m1.sections["deliverables"]["status"], "complete");
    assert_eq!(rep_m1.sections["deliverables"]["items_count"], 1);
    assert_eq!(rep_m1.sections["discovery"]["uses_count"], 1);
    assert_eq!(rep_m1.sections["costs"]["reported_micros"], 12500);
    assert_eq!(rep_m1.rows.len(), 1);
    assert_eq!(rep_m1.rows[0].key, act_m1.to_string());

    // 2. D016-01 : rapport M2 avec coût `unknown` -> status="partial" dans GetReportSnapshot ET ListReports !
    let r_m2 = cli
        .send_command(&cmd_env(
            &cli,
            12,
            Some(proj_a),
            Uuid::from_u128(0xD016_A002),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({
                "subject": {"kind": "mission", "id": mission_2.to_string()},
                "format": "json",
                "sections": ["outcome", "deliverables", "evidence", "costs"]
            }),
        ))
        .await
        .unwrap();
    let rep_m2_id = r_m2
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .to_owned();
    let rep_m2: ReportSnapshotProjection = serde_json::from_value(
        scoped_a
            .query(&query_env(
                13,
                Some(proj_a),
                "GetReportSnapshot",
                json!({"report_id": rep_m2_id}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(rep_m2.status, "partial");
    assert_eq!(rep_m2.sections["costs"]["status"], "partial");
    assert_eq!(rep_m2.sections["costs"]["unknown_count"], 1);

    // 3. D016-01 : section non calculée explicite -> status="partial" dans GetReportSnapshot ET ListReports !
    let r_uncomp = cli
        .send_command(&cmd_env(
            &cli,
            14,
            Some(proj_a),
            Uuid::from_u128(0xD016_A003),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({
                "subject": {"kind": "mission", "id": mission_1.to_string()},
                "format": "json",
                "sections": ["outcome", "custom_uncomputed"]
            }),
        ))
        .await
        .unwrap();
    let rep_uncomp_id = r_uncomp
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .to_owned();
    let rep_uncomp: ReportSnapshotProjection = serde_json::from_value(
        scoped_a
            .query(&query_env(
                15,
                Some(proj_a),
                "GetReportSnapshot",
                json!({"report_id": rep_uncomp_id}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(rep_uncomp.status, "partial");

    // Vérifier aussi proj_b sans coûts -> aucun faux zéro numérique (`cost_summary == None`, `reported_micros == null`)
    let r_pb = cli
        .send_command(&cmd_env(
            &cli,
            16,
            Some(proj_b),
            Uuid::from_u128(0xD016_A004),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({
                "subject": {"kind": "project", "id": proj_b.to_string()},
                "format": "json",
                "sections": ["outcome", "costs"]
            }),
        ))
        .await
        .unwrap();
    let rep_pb_id = r_pb
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .to_owned();
    let rep_pb: ReportSnapshotProjection = serde_json::from_value(
        cli.query(&query_env(
            17,
            Some(proj_b),
            "GetReportSnapshot",
            json!({"report_id": rep_pb_id}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(rep_pb.status, "complete");
    assert_eq!(rep_pb.sections["costs"]["coverage"], "none_recorded");
    assert!(rep_pb.sections["costs"]["reported_micros"].is_null());

    // ListReports reflète status et cost_summary réels (sans faux zéro)
    let list_a: ListReportsResponse = serde_json::from_value(
        scoped_a
            .query(&query_env(18, Some(proj_a), "ListReports", json!({})))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    let item_m1 = list_a
        .items
        .iter()
        .find(|i| i.report_id == rep_m1_id)
        .unwrap();
    assert_eq!(item_m1.status, "complete");
    assert_eq!(item_m1.cost_summary.as_deref(), Some("12500 µUSD settled"));
    let item_m2 = list_a
        .items
        .iter()
        .find(|i| i.report_id == rep_m2_id)
        .unwrap();
    assert_eq!(item_m2.status, "partial");
    assert!(
        item_m2
            .cost_summary
            .as_deref()
            .is_some_and(|s| s.contains("unknown"))
    );
    let item_uncomp = list_a
        .items
        .iter()
        .find(|i| i.report_id == rep_uncomp_id)
        .unwrap();
    assert_eq!(item_uncomp.status, "partial");

    // 4. D016-02 & D016-03 : ExportReport M1, ExportReport M2, ExportReport Project A -> ReadArtifact par blocs !
    let exp_m1 = cli
        .send_command(&cmd_env(
            &cli,
            20,
            Some(proj_a),
            Uuid::from_u128(0xD016_E001),
            Revision::INITIAL,
            "ExportReport",
            json!({"report_id": rep_m1_id, "format": "json", "include_evidence_refs": true}),
        ))
        .await
        .unwrap();
    let exp_m2 = cli
        .send_command(&cmd_env(
            &cli,
            21,
            Some(proj_a),
            Uuid::from_u128(0xD016_E002),
            Revision::INITIAL,
            "ExportReport",
            json!({"report_id": rep_m2_id, "format": "json", "include_evidence_refs": true}),
        ))
        .await
        .unwrap();
    let r_proj_a = cli
        .send_command(&cmd_env(
            &cli,
            22,
            Some(proj_a),
            Uuid::from_u128(0xD016_A005),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({
                "subject": {"kind": "project", "id": proj_a.to_string()},
                "format": "json",
                "sections": ["outcome", "evidence"]
            }),
        ))
        .await
        .unwrap();
    let rep_pa_id = r_proj_a
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .to_owned();
    let exp_pa = cli
        .send_command(&cmd_env(
            &cli,
            23,
            Some(proj_a),
            Uuid::from_u128(0xD016_E003),
            Revision::INITIAL,
            "ExportReport",
            json!({"report_id": rep_pa_id, "format": "json", "include_evidence_refs": true}),
        ))
        .await
        .unwrap();

    // Stream complet chunké via ReadArtifact (chaîne result_ref ET objet typé), vérification SHA-256 + ACL
    let ref_m1_str = exp_m1.result_ref.as_deref().unwrap();
    let (bytes_m1, art_ref_obj) = read_export_via_ipc(
        &mut scoped_a,
        proj_a,
        Value::String(ref_m1_str.to_owned()),
        128,
    )
    .await;
    let (bytes_m1_via_obj, _) =
        read_export_via_ipc(&mut scoped_a, proj_a, art_ref_obj.clone(), 256).await;
    assert_eq!(bytes_m1, bytes_m1_via_obj);
    let expected_hash_m1: Sha256Digest = ref_m1_str
        .split(':')
        .skip(2)
        .collect::<Vec<_>>()
        .join(":")
        .parse()
        .unwrap();
    assert_eq!(Sha256Digest::from_bytes(&bytes_m1), expected_hash_m1);

    // Contrôle négatif ACL sur ReadArtifact d'un export
    assert_query_error(
        other_cli
            .query(&query_env(
                24,
                Some(proj_a),
                "ReadArtifact",
                json!({"artifact_ref": ref_m1_str, "offset_bytes": 0, "limit_bytes": 64}),
            ))
            .await,
        ErrorCode::ScopeDenied,
    );
    // Offset hors bornes sur un export autorisé -> InvalidArgument
    assert_query_error(
        scoped_a
            .query(&query_env(
                25,
                Some(proj_a),
                "ReadArtifact",
                json!({"artifact_ref": ref_m1_str, "offset_bytes": bytes_m1.len() + 1, "limit_bytes": 64}),
            ))
            .await,
        ErrorCode::InvalidArgument,
    );

    let ref_m2_str = exp_m2.result_ref.as_deref().unwrap();
    let (bytes_m2, _) = read_export_via_ipc(
        &mut scoped_a,
        proj_a,
        Value::String(ref_m2_str.to_owned()),
        256,
    )
    .await;
    let ref_pa_str = exp_pa.result_ref.as_deref().unwrap();
    let (bytes_pa, _) = read_export_via_ipc(
        &mut scoped_a,
        proj_a,
        Value::String(ref_pa_str.to_owned()),
        256,
    )
    .await;

    // D016-03 : isolation stricte M1 vs M2, et agrégation au niveau projet
    let doc_m1: Value = serde_json::from_slice(&bytes_m1).unwrap();
    let doc_m2: Value = serde_json::from_slice(&bytes_m2).unwrap();
    let doc_pa: Value = serde_json::from_slice(&bytes_pa).unwrap();
    let ids = |doc: &Value| -> Vec<String> {
        doc["evidence_refs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["evidence_id"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(ids(&doc_m1), vec![ev_m1.to_string()]);
    assert_eq!(ids(&doc_m2), vec![ev_m2.to_string()]);
    let pa_ids: HashSet<String> = ids(&doc_pa).into_iter().collect();
    assert_eq!(
        pa_ids,
        HashSet::from([ev_m1.to_string(), ev_m2.to_string()])
    );

    drop(other_cli);
    drop(scoped_a);
    drop(cli);
    handle.shutdown_graceful("fin d016").await.unwrap();
}

// ============================================================================
// BATCH 2 : GIT-01 (diff accentué/paginé) & GIT-03 (RetireWorktree réel Git + disque)
// ============================================================================

#[tokio::test]
async fn t_git01_and_git03_unicode_diff_pagination_and_real_worktree_retire() {
    let proj = ProjectId::from_u128(0x6170_0001);
    let repo_dir = local_test_dir("git01-03-repo").unwrap();
    let wt_dir_base = local_test_dir("git01-03-wt").unwrap();
    let wt_path = wt_dir_base.path().join("owned-idle-wt");

    run_git(repo_dir.path(), &["init", "-b", "main"]);
    std::fs::write(repo_dir.path().join("a.txt"), "base-a\n").unwrap();
    std::fs::write(repo_dir.path().join("café.txt"), "base-cafe\n").unwrap();
    std::fs::write(repo_dir.path().join("my file.txt"), "base-space\n").unwrap();
    run_git(repo_dir.path(), &["add", "."]);
    run_git(repo_dir.path(), &["commit", "-m", "initial"]);

    std::fs::write(repo_dir.path().join("a.txt"), "mod-a-1\nmod-a-2\n").unwrap();
    std::fs::write(repo_dir.path().join("café.txt"), "mod-cafe-1\nmod-cafe-2\n").unwrap();
    std::fs::write(
        repo_dir.path().join("my file.txt"),
        "mod-space-1\nmod-space-2\n",
    )
    .unwrap();
    run_git(repo_dir.path(), &["add", "."]);
    run_git(repo_dir.path(), &["commit", "-m", "second"]);

    // Créer un vrai worktree lié possédé et propre
    run_git(
        repo_dir.path(),
        &[
            "worktree",
            "add",
            "-b",
            "wt-idle-branch",
            wt_path.to_str().unwrap(),
            "HEAD",
        ],
    );

    let bench = AuditBench::new("git01-03-e2e", proj);
    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, vec![]).await;
    cli.send_command(&cmd_env(
        &cli,
        1,
        Some(proj),
        proj.as_uuid(),
        Revision::INITIAL,
        "CreateProject",
        json!({"name": "GIT Project", "weight": 1}),
    ))
    .await
    .unwrap();
    drop(cli);
    handle.shutdown_graceful("seed git project").await.unwrap();

    let wt_id = WorktreeId::from_u128(0x6173_0001);
    let repo_canon = repo_dir.path().canonicalize().unwrap();
    let wt_canon = wt_path.canonicalize().unwrap();

    {
        let store = UnleashStore::open(bench.store_config()).unwrap();
        let repos_json = serde_json::to_string(&json!([{
            "repo_id": "repo-main",
            "root_path": repo_canon.to_string_lossy(),
            "default_branch": "main"
        }]))
        .unwrap();
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let ts = now.as_i64();
                tx.execute(
                    "UPDATE projects SET repositories_json = ?1 WHERE project_id = ?2",
                    params![repos_json, proj.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO worktrees(worktree_id, project_id, repo_id, canonical_path, state, revision, created_at_ms)
                     VALUES(?1, ?2, 'repo-main', ?3, 'active', 1, ?4)",
                    params![wt_id.to_string(), proj.to_string(), wt_canon.to_string_lossy().as_ref(), ts],
                )?;
                tx.execute(
                    "INSERT INTO workspaces(workspace_id, project_id, kind, worktree_id, root_path, active_snapshot_id, state, revision, created_at_ms, updated_at_ms)
                     VALUES('ws-git03', ?1, 'git_worktree', ?2, ?3, NULL, 'active', 1, ?4, ?4)",
                    params![proj.to_string(), wt_id.to_string(), wt_canon.to_string_lossy().as_ref(), ts],
                )?;
                Ok(())
            })
            .unwrap();
        store.shutdown().unwrap();
    }

    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, vec![]).await;

    // GIT-01 : pagination multi-pages avec café.txt et my file.txt + hunks associés
    let mut collected_paths = Vec::new();
    let mut cursor: Option<String> = None;
    let mut req_id = 10_u128;
    loop {
        req_id += 1;
        let payload = if let Some(ref cur) = cursor {
            json!({
                "repo_id": "repo-main",
                "base_ref": "HEAD~1",
                "target_ref": "HEAD",
                "page_size": 10,
                "opaque_cursor": cur,
            })
        } else {
            json!({
                "repo_id": "repo-main",
                "base_ref": "HEAD~1",
                "target_ref": "HEAD",
                "page_size": 10,
            })
        };
        let page: GetWorkspaceDiffResponse = serde_json::from_value(
            cli.query(&query_env(req_id, Some(proj), "GetWorkspaceDiff", payload))
                .await
                .unwrap()
                .result,
        )
        .unwrap();
        for entry in &page.entries {
            assert!(!entry.hunks.is_empty(), "entrée sans hunk: {entry:?}");
            collected_paths.push(entry.path.clone());
        }
        if page.next_cursor.is_none() {
            break;
        }
        cursor = page.next_cursor;
    }
    assert!(collected_paths.contains(&"a.txt".to_owned()));
    assert!(
        collected_paths.contains(&"café.txt".to_owned()),
        "GIT-01: café.txt attendu dans entries paginées, reçu: {collected_paths:?}"
    );
    assert!(
        collected_paths.contains(&"my file.txt".to_owned()),
        "GIT-01: my file.txt attendu dans entries paginées, reçu: {collected_paths:?}"
    );

    // GIT-03 : RetireWorktree supprime l'enregistrement Git ET le dossier disque avant état retired
    let ret_rcpt = cli
        .send_command(&cmd_env(
            &cli,
            50,
            Some(proj),
            wt_id.as_uuid(),
            Revision::new(1),
            "RetireWorktree",
            json!({
                "worktree_id": wt_id.to_string(),
                "path": wt_canon.to_string_lossy(),
                "reason": "nettoyage complet GIT-03",
                "retention_policy": "keep_branch"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(ret_rcpt.state, ReceiptState::Completed);
    assert!(
        !wt_canon.exists(),
        "GIT-03: répertoire worktree doit être supprimé"
    );

    let porcelain = run_git(repo_dir.path(), &["worktree", "list", "--porcelain"]);
    assert!(
        !porcelain.contains(wt_canon.to_str().unwrap()),
        "GIT-03: worktree toujours présent dans git worktree list: {porcelain}"
    );
    let branches = run_git(repo_dir.path(), &["branch", "--list", "wt-idle-branch"]);
    assert!(
        branches.contains("wt-idle-branch"),
        "keep_branch doit conserver la branche locale"
    );

    let ws_after: WorkspaceProjection = serde_json::from_value(
        cli.query(&query_env(
            51,
            Some(proj),
            "GetWorkspace",
            json!({"workspace_id": "ws-git03"}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(ws_after.status, WorkspaceState::Retired);

    drop(cli);
    handle.shutdown_graceful("fin git01-03").await.unwrap();
}
