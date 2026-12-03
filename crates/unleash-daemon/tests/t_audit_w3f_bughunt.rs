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

use std::collections::{BTreeMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use unleash_client::{ClientConfig, ClientError, CommandCorrelationQueue, UnleashClient};
use unleash_daemon::{
    AuthVerifierPort, AuthenticatedSession, Capability, DaemonConfig, DaemonHandle,
    DaemonStartOutcome, PeerUidAuthVerifier, UnleashDaemon,
};
use unleash_domain::{
    ActionId, ActorId, AgentId, AgentLevel, CommandId, DaemonInstanceId, DaemonMode,
    DiscoveryReceiptId, DraftId, EvidenceId, GoalId, InvocationId, MissionId, ProjectId, RequestId,
    Revision, RunId, Sha256Digest, WaitReason, WorktreeId,
};
use unleash_harness::engine::automation::canonical_jcs_digest;
use unleash_harness::engine::automation::csv::{CsvParseProfile, import_csv_revision};
use unleash_platform::{current_boot_identity, effective_uid};
use unleash_protocol::dto::workflows_auto::{
    AutomationEvaluationProjection, AutomationEvaluationState, AutomationMode,
    AutomationVersionProjection,
};
use unleash_protocol::dto::{
    GetOverviewResponse, GetWorkspaceDiffResponse, ListReportsResponse, ReportSnapshotProjection,
    SearchKnowledgeResponse, WorkspaceProjection, WorkspaceState,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, HelloRequest, ProtocolVersion, QueryEnvelope,
    QueryResponse, ReceiptState, canonicalize_to_vec,
};
use unleash_store::{
    AdmissionDecision, AdmissionOutcome, BeginMechanicalActionOutcome,
    BeginMechanicalActionRequest, CallerAuthority, CallerRole, ExecutionPoolParams,
    FinishMechanicalAfterBatchRequest, FinishMechanicalItemActionRequest, ItemCursorAdvance,
    PrepareObjectRequest, PublishObjectReferenceRequest, StoreConfig, UnleashStore,
    WriteCriticality, budgets::BudgetReservationRequest,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

#[allow(dead_code, reason = "Fixture partagée")]
#[path = "../../unleash-store/tests/support/workflow_run.rs"]
mod wf_fixture;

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
            assert_eq!(err.code, expected, "erreur IPC inattendue: {err:?}");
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
    let mut req_seq = 0xAA00_0000_u128 + u128::from(offset);
    let mut assembled = Vec::new();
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
        match block.next_offset_bytes {
            Some(next) => {
                assert_eq!(next, offset + u64::try_from(decoded.len()).unwrap());
                offset = next;
            }
            None => return (assembled, block.artifact_ref),
        }
    }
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
        let store_cfg = bench.store_config();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(store_cfg).unwrap();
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
        })
        .await
        .unwrap();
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
    assert_eq!(
        snap_item.confidence, "unverified",
        "snapshot synthétique sans capture vérifiée ne doit pas fabriquer 'verified'"
    );

    // D009-02 suite : avec un snapshot vérifié (`git_tree_coherent`) référencé à RebuildIndex,
    // le snapshot indexé devient `verified` tandis que le symbole `registry_entries` dépourvu de
    // preuve individuelle reste `unverified`.
    drop(all_fresh);
    drop(scoped_a);
    drop(cli);
    handle
        .shutdown_graceful("seed verified snapshot d009")
        .await
        .unwrap();
    {
        let store_cfg = bench.store_config();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(store_cfg).unwrap();
            let manifest_bytes =
                canonicalize_to_vec(&json!({"kind": "git_snapshot", "ref": "refs/heads/main"}))
                    .unwrap();
            let manifest_hash = stage_cas_object(
                &store,
                &manifest_bytes,
                "application/json",
                "project",
                &proj_a.to_string(),
            );
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    tx.execute(
                        "INSERT INTO source_snapshots(snapshot_id, project_id, source_kind, source_ref, content_digest, generation, consistency, manifest_object_hash, policy_revision, revision, observed_at_ms, state)
                         VALUES('snap-d009-verified', ?1, 'git_snapshot', 'refs/heads/main', ?2, 1, 'git_tree_coherent', ?3, 1, 1, ?4, 'live')",
                        params![
                            proj_a.to_string(),
                            manifest_hash.as_prefixed_str(),
                            manifest_hash.as_prefixed_str(),
                            now.as_i64()
                        ],
                    )?;
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }

    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, vec![]).await;
    let mut scoped_a = bench.connect(&handle, vec!["scope:a"]).await;
    let r_reb2 = cli
        .send_command(&cmd_env(
            &cli,
            7,
            Some(proj_a),
            Uuid::from_u128(0xD009_0011),
            Revision::INITIAL,
            "RebuildIndex",
            json!({
                "scope": "snapshot",
                "snapshot_id": "snap-d009-verified",
                "reason": "index sur snapshot vérifié"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(r_reb2.state, ReceiptState::Completed);

    let verified_fresh: SearchKnowledgeResponse = serde_json::from_value(
        scoped_a
            .query(&query_env(
                8,
                Some(proj_a),
                "SearchKnowledge",
                json!({"freshness": "fresh"}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    let reg_after = verified_fresh
        .items
        .iter()
        .find(|i| i.title == "skill.audit_unverified_symbol")
        .expect("symbole registry_entries attendu après rebuild");
    assert_eq!(reg_after.confidence, "unverified");
    let snap_verified = verified_fresh
        .items
        .iter()
        .find(|i| {
            i.kind == "snapshot"
                && i.provenance
                    .as_ref()
                    .is_some_and(|p| p.source_ref == "refs/heads/main")
        })
        .expect("snapshot vérifié indexé attendu");
    assert_eq!(snap_verified.confidence, "verified");
    let snap_prov = snap_verified
        .provenance
        .as_ref()
        .expect("provenance snapshot");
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
        let store_cfg = bench.store_config();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(store_cfg).unwrap();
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
                    let agent_id = AgentId::from_u128(0xD016_7000).to_string();
                    let sess_id = Uuid::from_u128(0xD016_7001).to_string();
                    let man_id = Uuid::from_u128(0xD016_7002).to_string();

                    tx.execute(
                        "INSERT INTO workflow_versions(workflow_version_id, schema_version, visibility, content_hash, created_at_ms, publication_project_id)
                         VALUES('wfv-d016', 1, 'published', ?1, ?2, ?3)",
                        params![wf_hash.as_prefixed_str(), ts, proj_a.to_string()],
                    )?;
                    tx.execute(
                        "INSERT INTO agents(agent_id, level, project_id, state, revision)
                         VALUES(?1, 'N', ?2, 'active', 1)",
                        params![agent_id, proj_a.to_string()],
                    )?;
                    tx.execute(
                        "INSERT INTO sessions(session_id, agent_id, head_manifest_id, revision, state, created_at_ms)
                         VALUES(?1, ?2, ?3, 1, 'open', ?4)",
                        params![sess_id, agent_id, man_id, ts],
                    )?;
                    tx.execute(
                        "INSERT INTO context_manifests(manifest_id, session_id, parent_manifest_id, base_session_revision, content_hash, schema_version, created_at_ms)
                         VALUES(?1, ?2, NULL, 0, ?3, 1, ?4)",
                        params![man_id, sess_id, wf_hash.as_prefixed_str(), ts],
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
        })
        .await
        .unwrap();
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

#[tokio::test]
async fn t_d016_01_multi_account_budget_reservations_not_double_counted() {
    let proj_a = ProjectId::from_u128(0xD016_9001);
    let bench = AuditBench::new("d016-multi-acct", proj_a);
    let mission_1 = MissionId::from_u128(0xD016_9201);
    let run_1 = RunId::from_u128(0xD016_9301);
    let act_1 = ActionId::from_u128(0xD016_9401);
    let act_2 = ActionId::from_u128(0xD016_9402);

    {
        let h = bench.start().await;
        let mut cli = bench.connect(&h, vec![]).await;
        cli.send_command(&cmd_env(
            &cli,
            1,
            Some(proj_a),
            proj_a.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({"name": "D016 Multi-Account Cost Project", "weight": 1}),
        ))
        .await
        .unwrap();
        drop(cli);
        h.shutdown_graceful("seed multi-acct schema").await.unwrap();
    }

    let owner = format!("uid:{}", effective_uid());
    {
        let store_cfg = bench.store_config();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(store_cfg).unwrap();
            let auth_gen = store.active_authority_generation().unwrap();
            let wf_hash = stage_cas_object(&store, b"{}", "application/json", "test", "d016-mc");
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let ts = now.as_i64();
                    let auth_s = auth_gen.to_string();
                    let goal_id = GoalId::from_u128(0xD016_9100).to_string();
                    let agent_id = AgentId::from_u128(0xD016_9700).to_string();
                    let sess_id = Uuid::from_u128(0xD016_9701).to_string();
                    let man_id = Uuid::from_u128(0xD016_9702).to_string();
                    let trig_id: String = tx.query_row(
                        "SELECT event_id FROM events ORDER BY sequence DESC LIMIT 1",
                        [],
                        |r| r.get(0),
                    )?;
                    let inv_id = InvocationId::from_u128(0xD016_9801).to_string();

                    tx.execute(
                        "INSERT INTO workflow_versions(workflow_version_id, schema_version, visibility, content_hash, created_at_ms, publication_project_id)
                         VALUES('wfv-d016-mc', 1, 'published', ?1, ?2, ?3)",
                        params![wf_hash.as_prefixed_str(), ts, proj_a.to_string()],
                    )?;
                    tx.execute(
                        "INSERT INTO agents(agent_id, level, project_id, state, revision)
                         VALUES(?1, 'N', ?2, 'active', 1)",
                        params![agent_id, proj_a.to_string()],
                    )?;
                    tx.execute(
                        "INSERT INTO sessions(session_id, agent_id, head_manifest_id, revision, state, created_at_ms)
                         VALUES(?1, ?2, ?3, 1, 'open', ?4)",
                        params![sess_id, agent_id, man_id, ts],
                    )?;
                    tx.execute(
                        "INSERT INTO context_manifests(manifest_id, session_id, parent_manifest_id, base_session_revision, content_hash, schema_version, created_at_ms)
                         VALUES(?1, ?2, NULL, 0, ?3, 1, ?4)",
                        params![man_id, sess_id, wf_hash.as_prefixed_str(), ts],
                    )?;
                    tx.execute(
                        "INSERT INTO effective_bundles(bundle_hash, schema_version, role_version_id, workflow_version_id, requested_model_profile_version_id, allowed_model_policy_hash, initial_context_manifest_id, scope_id, scope_revision, content_object_hash)
                         VALUES(?1, 1, 'role:d016:v1', 'wfv-d016-mc', 'prof:d016', ?1, ?2, ?3, 1, ?1)",
                        params![wf_hash.as_prefixed_str(), man_id, proj_a.to_string()],
                    )?;
                    tx.execute(
                        "INSERT INTO goals(goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, owner_epoch, completion_policy, state, definition_ref, revision, created_at_ms)
                         VALUES(?1, ?2, 'user', ?3, NULL, 0, 'human', 'active', 'goal:d016-mc', 1, ?4)",
                        params![goal_id, proj_a.to_string(), owner, ts],
                    )?;
                    tx.execute(
                        "INSERT INTO missions(mission_id, goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, completion_policy, leader_agent_id, worktree_id, state, revision)
                         VALUES(?1, ?2, ?3, 'user', ?4, NULL, 'human', NULL, NULL, 'active', 1)",
                        params![mission_1.to_string(), goal_id, proj_a.to_string(), owner],
                    )?;
                    tx.execute(
                        "INSERT INTO workflow_runs(run_id, mission_id, workflow_version_id, selection_reason, effective_bundle_hash, state, revision, started_at_ms)
                         VALUES(?1, ?2, 'wfv-d016-mc', 'd016-multi', ?3, 'succeeded', 1, ?4)",
                        params![run_1.to_string(), mission_1.to_string(), wf_hash.as_prefixed_str(), ts],
                    )?;
                    tx.execute(
                        "INSERT INTO invocations(invocation_id, agent_id, session_id, context_manifest_id, effective_bundle_hash, run_id, step_id, admission_class, trigger_event_id, state, revision, created_at_ms)
                         VALUES(?1, ?2, ?3, ?4, ?5, ?6, NULL, 'work', ?7, 'completed', 1, ?8)",
                        params![inv_id, agent_id, sess_id, man_id, wf_hash.as_prefixed_str(), run_1.to_string(), trig_id, ts],
                    )?;

                    for (aid, state, mc_id) in [
                        (act_1, "observed_success", "mc-d016-1"),
                        (act_2, "outcome_unknown", "mc-d016-2"),
                    ] {
                        tx.execute(
                            "INSERT INTO actions(
                                action_id, origin_kind, control_principal_id, run_id, step_id,
                                invocation_id, attempt_id, replay_worker_id, action_type, payload_hash,
                                authorization_ref, policy_revision, resource_lease_id, authority_generation,
                                daemon_epoch, fence, state, reconcile_strategy, provider_idempotency_key,
                                revision, created_at_ms, project_id, subject_kind, subject_id, updated_at_ms
                             ) VALUES(
                                ?1, 'control_plane', ?2, ?3, NULL,
                                NULL, NULL, NULL, 'ModelCall', ?4,
                                NULL, 0, NULL, ?5,
                                1, 1, ?6, 'read_only_retryable', NULL,
                                1, ?7, ?8, 'mission', ?9, ?7
                             )",
                            params![
                                aid.to_string(),
                                owner,
                                run_1.to_string(),
                                wf_hash.as_prefixed_str(),
                                auth_s,
                                state,
                                ts,
                                proj_a.to_string(),
                                mission_1.to_string(),
                            ],
                        )?;
                        tx.execute(
                            "INSERT INTO model_calls(model_call_id, action_id, owner_kind, invocation_id, provider_probe_id, parent_model_call_id, trigger_event_id, state, revision)
                             VALUES(?1, ?2, 'invocation', ?3, NULL, NULL, ?4, ?5, 1)",
                            params![mc_id, aid.to_string(), inv_id, trig_id, state],
                        )?;
                    }

                    // 3 comptes USD distincts (global + project + provider) associés aux mêmes actions
                    for (acc_id, scope_type, scope_id) in [
                        ("acct-mc-global", "global", "global".to_owned()),
                        ("acct-mc-project", "project", proj_a.to_string()),
                        ("acct-mc-provider", "provider", "prov.openai".to_owned()),
                    ] {
                        tx.execute(
                            "INSERT INTO budget_accounts(account_id, scope_type, scope_id, currency, limit_micros, spent_micros, reserved_micros, revision)
                             VALUES(?1, ?2, ?3, 'USD', 1000000, 1250, 500, 1)",
                            params![acc_id, scope_type, scope_id],
                        )?;
                        tx.execute(
                            "INSERT INTO budget_reservations(reservation_id, account_id, action_id, reserved_micros, settled_micros, state, pricing_version, max_request_hash)
                             VALUES(?1, ?2, ?3, 2000, 1250, 'settled', 'v1', ?4)",
                            params![format!("res1-{acc_id}"), acc_id, act_1.to_string(), wf_hash.as_prefixed_str()],
                        )?;
                        tx.execute(
                            "INSERT INTO budget_reservations(reservation_id, account_id, action_id, reserved_micros, settled_micros, state, pricing_version, max_request_hash)
                             VALUES(?1, ?2, ?3, 500, NULL, 'unknown', 'v1', ?4)",
                            params![format!("res2-{acc_id}"), acc_id, act_2.to_string(), wf_hash.as_prefixed_str()],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }

    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, vec![]).await;
    let rcpt = cli
        .send_command(&cmd_env(
            &cli,
            20,
            Some(proj_a),
            Uuid::from_u128(0xD016_9A01),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({
                "subject": {"kind": "mission", "id": mission_1.to_string()},
                "format": "json",
                "sections": ["outcome", "costs"]
            }),
        ))
        .await
        .unwrap();
    let rep_id = rcpt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .to_owned();
    let rep: ReportSnapshotProjection = serde_json::from_value(
        cli.query(&query_env(
            21,
            Some(proj_a),
            "GetReportSnapshot",
            json!({"report_id": rep_id}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(rep.status, "partial");
    assert_eq!(rep.sections["costs"]["reported_micros"], 1250);
    assert_eq!(rep.sections["costs"]["unknown_count"], 1);
    assert_eq!(rep.sections["costs"]["model_calls_count"], 2);
    assert_eq!(rep.sections["costs"]["by_currency"][0]["currency"], "USD");
    assert_eq!(
        rep.sections["costs"]["by_currency"][0]["reservations_count"],
        2
    );
    assert_eq!(
        rep.sections["costs"]["by_currency"][0]["reported_micros"],
        1250
    );
    assert_eq!(rep.sections["costs"]["by_currency"][0]["unknown_count"], 1);

    drop(cli);
    handle
        .shutdown_graceful("d016 multi-acct done")
        .await
        .unwrap();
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
    let wt_canon_sql = wt_canon.clone();

    {
        let store_cfg = bench.store_config();
        let repo_canon_sql = repo_canon.clone();
        let wt_canon_inner = wt_canon_sql.clone();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(store_cfg).unwrap();
            let repos_json = serde_json::to_string(&json!([{
                "repo_id": "repo-main",
                "root_path": repo_canon_sql.to_string_lossy(),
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
                        params![wt_id.to_string(), proj.to_string(), wt_canon_inner.to_string_lossy().as_ref(), ts],
                    )?;
                    tx.execute(
                        "INSERT INTO workspaces(workspace_id, project_id, kind, worktree_id, root_path, active_snapshot_id, state, revision, created_at_ms, updated_at_ms)
                         VALUES('ws-git03', ?1, 'git_worktree', ?2, ?3, NULL, 'active', 1, ?4, ?4)",
                        params![proj.to_string(), wt_id.to_string(), wt_canon_inner.to_string_lossy().as_ref(), ts],
                    )?;
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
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

// ============================================================================
// BATCH 4B : AUTO-01 (replay mécanique zéro agent E2E + reprise/fence), AUTO-03, FUN-007
// ============================================================================

async fn upload_csv_revision(
    cli: &mut UnleashClient,
    project_id: ProjectId,
    seq: u128,
    csv_bytes: &[u8],
    parser_profile: &str,
) -> String {
    let cid = CommandId::from_u128(0xA400_0000 + seq);
    let env = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(seq),
        command_id: cid,
        authority_generation: cli.hello().authority_generation,
        actor_ref: None,
        project_id: Some(project_id),
        aggregate_id: cid.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: String::from("ImportAutomationData"),
        payload: serde_json::from_value(json!({
            "source": {
                "kind": "client_upload",
                "byte_length": csv_bytes.len(),
                "sha256": Sha256Digest::from_bytes(csv_bytes),
            },
            "parser_profile": parser_profile,
        }))
        .unwrap(),
    };
    let mut queue = CommandCorrelationQueue::in_memory();
    queue.enqueue(env, 100).unwrap();
    let (_, rcpt) = cli
        .upload_and_submit(
            &mut queue,
            cid,
            RequestId::from_u128(seq + 100_000),
            csv_bytes,
            101,
        )
        .await
        .unwrap();
    assert_eq!(rcpt.state, ReceiptState::Completed);
    rcpt.result_ref
        .unwrap()
        .strip_prefix("automation-data:")
        .unwrap()
        .to_owned()
}

async fn publish_replay_rows_automation(
    cli: &mut UnleashClient,
    project_id: ProjectId,
    dr_id: &str,
    max_items: u32,
    batch_size: u32,
    seed: u128,
) -> (String, Sha256Digest) {
    let intent = cli
        .send_command(&cmd_env(
            cli,
            seed + 1,
            Some(project_id),
            Uuid::from_u128(seed + 10_001),
            Revision::INITIAL,
            "DeclareWorkIntent",
            json!({
                "category": "technical_resource",
                "objective": "AUTO-01 mechanical replay qualification",
                "mission_id": null,
                "constraints": [],
                "deadline_at": null
            }),
        ))
        .await
        .unwrap();
    let disc = cli
        .send_command(&cmd_env(
            cli,
            seed + 2,
            Some(project_id),
            Uuid::from_u128(seed + 10_002),
            Revision::INITIAL,
            "DiscoverResources",
            json!({
                "intent_id": intent.aggregate_id,
                "intent_revision": intent.new_revision,
                "resource_kinds": ["technical_resource"],
                "query": "auto01 replay",
                "scope": {
                    "project_id": project_id,
                    "repo_ids": [],
                    "source_binding_ids": [],
                    "registry_scopes": ["project"]
                },
                "consumer_context_ref": null,
                "include_unmerged": false,
                "required_freshness": "current",
                "limit": 20
            }),
        ))
        .await
        .unwrap();
    let page_resp = cli
        .query(&query_env(
            seed + 50,
            Some(project_id),
            "GetCommandReceipt",
            json!({
                "command_id": disc.command_id,
                "result_ref": disc.result_ref.as_deref().unwrap()
            }),
        ))
        .await
        .unwrap();
    let query_id: Uuid = serde_json::from_value(page_resp.result["query_id"].clone()).unwrap();
    let catalog_revision = page_resp.result["catalog_revision"].as_u64().unwrap();
    let dec_rcpt = cli
        .send_command(&cmd_env(
            cli,
            seed + 51,
            Some(project_id),
            Uuid::from_u128(seed + 10_003),
            Revision::INITIAL,
            "RecordDiscoveryDecision",
            json!({
                "intent_id": intent.aggregate_id,
                "intent_revision": intent.new_revision,
                "query_ids": [query_id],
                "purpose": "pre_creation",
                "decision": "create",
                "strategy": "new",
                "candidate_ids": [],
                "justification": "AUTO-01 replay draft discovery clearance",
                "target_resource_id": null,
                "target_version_ref": null,
                "supersedes_receipt_id": null,
                "creation_use_id": null,
                "expected_catalog_revision": catalog_revision
            }),
        ))
        .await
        .unwrap();
    let disc_id = dec_rcpt.result_ref.unwrap();

    let draft_uuid = Uuid::from_u128(seed + 20_001);
    let draft_id = draft_uuid.to_string();
    let content = json!({
        "template_id": "template.replay-rows",
        "parameters": {
            "procedure_id": "fixture.observe-row",
            "procedure_version": 1,
            "data_source": "data/rows.csv",
            "target_scope": "implementation",
            "max_items": max_items,
            "batch_size": batch_size
        }
    })
    .to_string();
    cli.send_command(&cmd_env(
        cli,
        seed + 3,
        Some(project_id),
        draft_uuid,
        Revision::INITIAL,
        "CreateAutomationDraft",
        json!({
            "entry_id": "fixture.rows-replay",
            "origin_kind": "manual",
            "discovery_receipt_id": disc_id,
            "supported_modes": ["replay"],
            "content": content
        }),
    ))
    .await
    .unwrap();
    let val_rcpt = cli
        .send_command(&cmd_env(
            cli,
            seed + 4,
            Some(project_id),
            draft_uuid,
            Revision::new(1),
            "ValidateAutomationDraft",
            json!({ "draft_id": draft_id, "draft_revision": 1 }),
        ))
        .await
        .unwrap();
    let vr_id = val_rcpt
        .result_ref
        .unwrap()
        .strip_prefix("evaluation-report:")
        .unwrap()
        .to_owned();

    let eval_rcpt = cli
        .send_command(&cmd_env(
            cli,
            seed + 5,
            Some(project_id),
            draft_uuid,
            Revision::new(2),
            "EvaluateAutomationDraft",
            json!({
                "draft_id": draft_id,
                "template_id": "template.replay-rows",
                "draft_revision": 2,
                "data_revision_id": dr_id,
                "automation_mode": "replay",
                "model_policy": "forbidden",
                "target": "fixture",
                "target_ref": "fixture://rows-replay",
                "dry_run": true,
                "explicit_real_target_confirmed": false,
                "oracles": ["schema", "bounds", "dry_run", "data_revision"],
                "budget_micros": 0,
                "seed": 1
            }),
        ))
        .await
        .unwrap();
    let eval_id = eval_rcpt
        .result_ref
        .unwrap()
        .strip_prefix("automation-evaluation:")
        .unwrap()
        .to_owned();

    let pub_rcpt = cli
        .send_command(&cmd_env(
            cli,
            seed + 6,
            Some(project_id),
            draft_uuid,
            Revision::new(2),
            "PublishAutomationVersion",
            json!({
                "draft_id": draft_id,
                "draft_revision": 2,
                "validation_report_id": vr_id,
                "evaluation_id": eval_id,
                "expected_previous_version": 0,
                "release_notes": "AUTO-01 release"
            }),
        ))
        .await
        .unwrap();
    let av_id = pub_rcpt
        .result_ref
        .unwrap()
        .strip_prefix("automation-version:")
        .unwrap()
        .to_owned();
    let av_proj: AutomationVersionProjection = serde_json::from_value(
        cli.query(&query_env(
            seed + 7,
            Some(project_id),
            "GetAutomationVersion",
            json!({ "automation_version_id": av_id }),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    (av_id, av_proj.content_hash)
}

#[derive(Deserialize)]
struct TestRunProjectionView {
    state: String,
    automation: Option<Value>,
    #[serde(default)]
    for_each_cursors: Vec<TestCursorView>,
    #[serde(default)]
    replay_workers: Vec<TestReplayWorkerView>,
    #[serde(default)]
    replay_actions: Vec<TestReplayActionView>,
}

#[derive(Deserialize)]
struct TestCursorView {
    item_count: i64,
    next_index: i64,
    batch_start: i64,
    phase: String,
}

#[derive(Deserialize)]
struct TestReplayWorkerView {
    attempt_ordinal: i64,
    fence: i64,
    state: String,
}

#[derive(Deserialize)]
struct TestReplayActionView {
    action_id: String,
    state: String,
    revision: i64,
    provider_idempotency_key: Option<String>,
}

async fn poll_run_until_state(
    cli: &mut UnleashClient,
    project_id: ProjectId,
    run_id: RunId,
    target_state: &str,
    base_seq: u128,
) -> TestRunProjectionView {
    tokio::time::timeout(Duration::from_secs(12), async {
        let mut s = base_seq;
        loop {
            s += 1;
            let proj: TestRunProjectionView = serde_json::from_value(
                cli.query(&query_env(
                    s,
                    Some(project_id),
                    "GetRun",
                    json!({ "run_id": run_id }),
                ))
                .await
                .unwrap()
                .result,
            )
            .unwrap();
            if proj.state == target_state {
                return proj;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timeout waiting for run {run_id} state={target_state}"))
}

#[tokio::test]
async fn t_auto01_publish_import_create_run_start_and_execute_two_rows_via_ipc() {
    let proj = ProjectId::from_u128(0xA101_0001);
    let bench = AuditBench::new("auto01-e2e-full", proj);
    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, vec![]).await;

    cli.send_command(&cmd_env(
        &cli,
        1,
        Some(proj),
        proj.as_uuid(),
        Revision::INITIAL,
        "CreateProject",
        json!({"name": "AUTO-01 Project", "weight": 1}),
    ))
    .await
    .unwrap();

    let dr_id = upload_csv_revision(
        &mut cli,
        proj,
        10,
        b"id,val\nr1,alpha\nr2,beta\n",
        "rfc4180",
    )
    .await;
    let (av_id, av_digest) =
        publish_replay_rows_automation(&mut cli, proj, &dr_id, 5, 1, 100).await;

    let mission_id = MissionId::from_u128(0xA101_2001);
    let mandate = cli
        .send_command(&cmd_env(
            &cli,
            300,
            Some(proj),
            mission_id.as_uuid(),
            Revision::INITIAL,
            "AssignMission",
            json!({
                "completion_policy": "mechanical",
                "scopes": { "implementation": { "kind": "project", "revision": 1 } }
            }),
        ))
        .await
        .unwrap();
    let scope_ref = mandate
        .result_ref
        .unwrap()
        .strip_prefix("mission-scope:")
        .unwrap()
        .to_owned();

    let run_id = RunId::from_u128(0xA101_3001);
    let create_rcpt = cli
        .send_command(&cmd_env(
            &cli,
            301,
            Some(proj),
            run_id.as_uuid(),
            Revision::INITIAL,
            "CreateRun",
            json!({
                "mission_id": mission_id,
                "scope_ref": scope_ref,
                "source": {
                    "kind": "automation_version",
                    "id": av_id,
                    "version": 1,
                    "digest": av_digest,
                    "automation_mode": "replay",
                    "data_revision_ref": dr_id
                },
                "purpose": "operational",
                "selection_reason": "AUTO-01 E2E full 2-row replay"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(create_rcpt.state, ReceiptState::Completed);

    let start_rcpt = cli
        .send_command(&cmd_env(
            &cli,
            302,
            Some(proj),
            run_id.as_uuid(),
            Revision::new(1),
            "StartRun",
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(start_rcpt.state, ReceiptState::Completed);

    let final_proj = poll_run_until_state(&mut cli, proj, run_id, "succeeded", 400).await;
    assert_eq!(
        final_proj
            .automation
            .as_ref()
            .and_then(|a| a.get("model_policy"))
            .and_then(Value::as_str),
        Some("forbidden")
    );
    assert_eq!(final_proj.for_each_cursors.len(), 1);
    assert_eq!(final_proj.for_each_cursors[0].item_count, 2);
    assert_eq!(final_proj.for_each_cursors[0].next_index, 2);
    assert_eq!(final_proj.for_each_cursors[0].batch_start, 2);
    assert_eq!(final_proj.for_each_cursors[0].phase, "body");
    assert_eq!(final_proj.replay_workers.len(), 1);
    assert_eq!(final_proj.replay_workers[0].state, "ended");
    assert_eq!(final_proj.replay_workers[0].attempt_ordinal, 1);
    assert!(final_proj.replay_workers[0].fence >= 1);
    assert_eq!(final_proj.replay_actions.len(), 4);
    assert!(
        final_proj
            .replay_actions
            .iter()
            .all(|a| a.state == "observed_success")
    );

    let ov: GetOverviewResponse = serde_json::from_value(
        cli.query(&query_env(999, None, "GetOverview", json!({})))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(
        ov.active_slots, 0,
        "global pool seat released after completion"
    );

    drop(cli);
    handle.shutdown_graceful("auto01 e2e done").await.unwrap();

    let ro = Connection::open_with_flags(
        bench.data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let inv_cnt: i64 = ro
        .query_row(
            "SELECT COUNT(*) FROM invocations WHERE run_id = ?1",
            [run_id.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    let mc_cnt: i64 = ro
        .query_row(
            "SELECT COUNT(*) FROM model_calls mc JOIN actions a ON a.action_id = mc.action_id WHERE a.run_id = ?1",
            [run_id.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(inv_cnt, 0, "zero agent invocations under mechanical replay");
    assert_eq!(mc_cnt, 0, "zero model calls under model_policy=forbidden");
}

#[tokio::test]
async fn t_auto01_interrupt_after_row_zero_and_resume_across_restart_renewed_fence_no_duplicate() {
    let proj = ProjectId::from_u128(0xA102_0001);
    let bench = AuditBench::new("auto01-crash-resume", proj);
    let handle_1 = bench.start().await;
    let mut cli_1 = bench.connect(&handle_1, vec![]).await;
    let auth_1 = cli_1.hello().authority_generation;

    cli_1
        .send_command(&cmd_env(
            &cli_1,
            1,
            Some(proj),
            proj.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({"name": "AUTO-01 Resume Project", "weight": 1}),
        ))
        .await
        .unwrap();

    let csv_bytes = b"id,val\nr1,alpha\nr2,beta\n";
    let dr_id = upload_csv_revision(&mut cli_1, proj, 10, csv_bytes, "rfc4180").await;
    let (av_id, av_digest) =
        publish_replay_rows_automation(&mut cli_1, proj, &dr_id, 5, 1, 100).await;

    let mission_id = MissionId::from_u128(0xA102_2001);
    let mandate = cli_1
        .send_command(&cmd_env(
            &cli_1,
            300,
            Some(proj),
            mission_id.as_uuid(),
            Revision::INITIAL,
            "AssignMission",
            json!({
                "completion_policy": "mechanical",
                "scopes": { "implementation": { "kind": "project", "revision": 1 } }
            }),
        ))
        .await
        .unwrap();
    let scope_ref = mandate
        .result_ref
        .unwrap()
        .strip_prefix("mission-scope:")
        .unwrap()
        .to_owned();

    let run_id = RunId::from_u128(0xA102_3001);
    cli_1
        .send_command(&cmd_env(
            &cli_1,
            301,
            Some(proj),
            run_id.as_uuid(),
            Revision::INITIAL,
            "CreateRun",
            json!({
                "mission_id": mission_id,
                "scope_ref": scope_ref,
                "source": {
                    "kind": "automation_version",
                    "id": av_id,
                    "version": 1,
                    "digest": av_digest,
                    "automation_mode": "replay",
                    "data_revision_ref": dr_id
                },
                "purpose": "operational",
                "selection_reason": "AUTO-01 crash after row 0"
            }),
        ))
        .await
        .unwrap();
    drop(cli_1);
    handle_1
        .shutdown_graceful("prep crash simulation")
        .await
        .unwrap();

    // Simule l'exécution partielle au sein du démon 1 (row 0 + batch 0 confirmés sous fence_1) suivie d'un arrêt brutal.
    let csv_rev =
        import_csv_revision(csv_bytes, &CsvParseProfile::default(), None, 1, None).unwrap();
    let item_0_val =
        json!({ "row_id": csv_rev.rows[0].row_id, "cells": csv_rev.rows[0].raw_cells });
    let item_0_digest = canonical_jcs_digest(&item_0_val).unwrap();
    let row_0_key = format!("fixture.rows-replay:observe-row:{item_0_digest}:0");
    let batch_0_digest = canonical_jcs_digest(&vec![
        canonical_jcs_digest(&(0_usize, &item_0_val)).unwrap(),
    ])
    .unwrap();
    let batch_0_key = format!("fixture.rows-replay:record-batch:batch:{batch_0_digest}");

    let cfg_store = bench.store_config();
    let fence_1 = tokio::task::spawn_blocking(move || {
        let mut cfg = cfg_store;
        let boot_id = current_boot_identity().unwrap().as_str().to_owned();
        cfg.boot_identity.clone_from(&boot_id);
        let store = UnleashStore::open(cfg).unwrap();
        let (_, prev_mode, started_ev) = store
            .enter_daemon_recovery(&boot_id, DaemonInstanceId::from_u128(0xA102_D001))
            .unwrap();
        store
            .finish_daemon_recovery(prev_mode, started_ev.event_id, Vec::new())
            .unwrap();
        let caller = CallerAuthority {
            actor_id: ActorId::new(format!("uid:{}", effective_uid())).unwrap(),
            role: CallerRole::HumanOperator,
        };
        let mut start_env = CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(401),
            command_id: CommandId::from_u128(401),
            authority_generation: auth_1,
            actor_ref: None,
            project_id: Some(proj),
            aggregate_id: run_id.as_uuid(),
            expected_revision: Revision::new(1),
            command_type: "StartRun".to_owned(),
            payload: Map::new(),
        };
        start_env.actor_ref = Some(caller.actor_id.to_string());
        store
            .start_prepared_workflow_run(start_env, caller)
            .unwrap();

        let state = store.inspect_mechanical_replay_state(run_id).unwrap();
        let worker_id = state.worker.replay_worker_id;
        let step_id = state.step_id;
        let pool = store.global_execution_pool_id().unwrap();
        store
            .observe_replay_worker_eligibility(worker_id)
            .unwrap()
            .unwrap();
        let snap = store.execution_admission_snapshot(pool).unwrap();
        let mut deltas = BTreeMap::new();
        deltas.insert(Some(proj), 0);
        let (AdmissionOutcome::Admitted(commit_1), ()) = store
            .commit_execution_admission_with_report(pool, snap.token, move |_| {
                Ok((
                    AdmissionDecision::Admit {
                        unit: unleash_store::AdmissionUnit::Replay(worker_id),
                        deficit_deltas: deltas,
                        consecutive_controls: 0,
                        budgets: Vec::<BudgetReservationRequest>::new(),
                    },
                    (),
                ))
            })
            .unwrap()
        else {
            panic!("admission 1 attendue");
        };
        let fence_1 = commit_1.lease.fence;
        store
            .start_mechanical_replay_worker(
                worker_id,
                commit_1.reservation_id,
                commit_1.lease.lease_id,
                fence_1,
            )
            .unwrap();

        let BeginMechanicalActionOutcome::Dispatched { action_id: a0, .. } = store
            .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                run_id,
                step_id,
                replay_worker_id: worker_id,
                lease_id: commit_1.lease.lease_id,
                fence: fence_1,
                action_type: "fixture.observe-row".to_owned(),
                scope_key: "implementation".to_owned(),
                provider_idempotency_key: row_0_key,
                payload_hash: Sha256Digest::from_bytes(b"row0"),
            })
            .unwrap()
        else {
            panic!("row 0 expected Dispatched");
        };
        store
            .finish_mechanical_item_action(FinishMechanicalItemActionRequest {
                action_id: a0,
                replay_worker_id: worker_id,
                lease_id: commit_1.lease.lease_id,
                fence: fence_1,
                outcome_state: "observed_success".to_owned(),
                advance_item: Some(ItemCursorAdvance {
                    item_index: 0,
                    batch_size: 1,
                    has_after_batch: true,
                    item_results_ref: None,
                }),
            })
            .unwrap();
        let BeginMechanicalActionOutcome::Dispatched { action_id: ab0, .. } = store
            .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                run_id,
                step_id,
                replay_worker_id: worker_id,
                lease_id: commit_1.lease.lease_id,
                fence: fence_1,
                action_type: "fixture.record-batch".to_owned(),
                scope_key: "implementation".to_owned(),
                provider_idempotency_key: batch_0_key,
                payload_hash: Sha256Digest::from_bytes(b"batch0"),
            })
            .unwrap()
        else {
            panic!("batch 0 expected Dispatched");
        };
        store
            .finish_mechanical_after_batch_action(FinishMechanicalAfterBatchRequest {
                action_id: ab0,
                step_id,
                replay_worker_id: worker_id,
                lease_id: commit_1.lease.lease_id,
                fence: fence_1,
                outcome_state: "observed_success".to_owned(),
                end_exclusive: 1,
            })
            .unwrap();
        assert!(
            store
                .close_confirmed_after_batch_cursor(
                    run_id,
                    step_id,
                    worker_id,
                    commit_1.lease.lease_id,
                    fence_1,
                    1,
                )
                .unwrap()
                .is_some()
        );
        // Laisse délibérément worker en 'running' + bail actif (coupure brutale avant row 1).
        store.shutdown().unwrap();
        fence_1
    })
    .await
    .unwrap();

    // Démarre Démon 2 (nouvelle époque daemon !) SANS aucune commande StartRun / ResumeRun :
    // la reprise + réveil automatique doit reprendre à l'index 1 avec fence_2 > fence_1 sans dupliquer row 0!
    let handle_2 = bench.start().await;
    let mut cli_2 = bench.connect(&handle_2, vec![]).await;
    let final_proj = poll_run_until_state(&mut cli_2, proj, run_id, "succeeded", 500).await;

    assert_eq!(final_proj.for_each_cursors[0].next_index, 2);
    assert_eq!(final_proj.for_each_cursors[0].batch_start, 2);
    assert_eq!(final_proj.replay_workers[0].state, "ended");
    assert_eq!(final_proj.replay_workers[0].attempt_ordinal, 2);
    assert!(
        final_proj.replay_workers[0].fence > i64::try_from(fence_1.as_u64()).unwrap(),
        "new fence ({}) must strictly exceed old fence ({fence_1})",
        final_proj.replay_workers[0].fence
    );
    assert_eq!(
        final_proj.replay_actions.len(),
        4,
        "row 0 and batch 0 MUST NOT duplicate across recovery: {:?}",
        final_proj
            .replay_actions
            .iter()
            .map(|a| &a.provider_idempotency_key)
            .collect::<Vec<_>>()
    );
    assert!(
        final_proj
            .replay_actions
            .iter()
            .all(|a| a.state == "observed_success")
    );

    drop(cli_2);
    handle_2
        .shutdown_graceful("auto01 recovery done")
        .await
        .unwrap();
}

#[tokio::test]
async fn t_auto01_resolve_action_outcome_confirm_and_abandon_e2e() {
    let proj = ProjectId::from_u128(0xA104_0001);
    let bench = AuditBench::new("auto01-resolve-outcome", proj);
    let handle_1 = bench.start().await;
    let mut cli_1 = bench.connect(&handle_1, vec![]).await;
    let auth_1 = cli_1.hello().authority_generation;

    cli_1
        .send_command(&cmd_env(
            &cli_1,
            1,
            Some(proj),
            proj.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({"name": "AUTO-01 ResolveOutcome", "weight": 1}),
        ))
        .await
        .unwrap();

    let csv_bytes = b"id,val\nr1,alpha\nr2,beta\n";
    let dr_id = upload_csv_revision(&mut cli_1, proj, 10, csv_bytes, "rfc4180").await;
    let (av_id, av_digest) =
        publish_replay_rows_automation(&mut cli_1, proj, &dr_id, 5, 1, 100).await;

    let run_confirm = RunId::from_u128(0xA104_3001);
    let run_abandon = RunId::from_u128(0xA104_3002);
    for (idx, run_id) in [(1_u128, run_confirm), (2_u128, run_abandon)] {
        let mission_id = MissionId::from_u128(0xA104_2000 + idx);
        let mandate = cli_1
            .send_command(&cmd_env(
                &cli_1,
                300 + idx * 10,
                Some(proj),
                mission_id.as_uuid(),
                Revision::INITIAL,
                "AssignMission",
                json!({
                    "completion_policy": "mechanical",
                    "scopes": { "implementation": { "kind": "project", "revision": 1 } }
                }),
            ))
            .await
            .unwrap();
        let scope_ref = mandate
            .result_ref
            .unwrap()
            .strip_prefix("mission-scope:")
            .unwrap()
            .to_owned();
        cli_1
            .send_command(&cmd_env(
                &cli_1,
                301 + idx * 10,
                Some(proj),
                run_id.as_uuid(),
                Revision::INITIAL,
                "CreateRun",
                json!({
                    "mission_id": mission_id,
                    "scope_ref": scope_ref,
                    "source": {
                        "kind": "automation_version",
                        "id": av_id,
                        "version": 1,
                        "digest": av_digest,
                        "automation_mode": "replay",
                        "data_revision_ref": dr_id
                    },
                    "purpose": "operational",
                    "selection_reason": "AUTO-01 ResolveActionOutcome E2E"
                }),
            ))
            .await
            .unwrap();
    }
    drop(cli_1);
    handle_1
        .shutdown_graceful("prep resolve tests")
        .await
        .unwrap();

    let csv_rev =
        import_csv_revision(csv_bytes, &CsvParseProfile::default(), None, 1, None).unwrap();
    let item_0_val =
        json!({ "row_id": csv_rev.rows[0].row_id, "cells": csv_rev.rows[0].raw_cells });
    let item_0_digest = canonical_jcs_digest(&item_0_val).unwrap();
    let row_0_key = format!("fixture.rows-replay:observe-row:{item_0_digest}:0");

    let cfg_store = bench.store_config();
    let r0_key_seed = row_0_key.clone();
    let (act_confirm, act_abandon, ev_confirm) = tokio::task::spawn_blocking(move || {
        let mut cfg = cfg_store;
        let boot_id = current_boot_identity().unwrap().as_str().to_owned();
        cfg.boot_identity.clone_from(&boot_id);
        let store = UnleashStore::open(cfg).unwrap();
        let (_, prev_mode, started_ev) = store
            .enter_daemon_recovery(&boot_id, DaemonInstanceId::from_u128(0xA104_D001))
            .unwrap();
        store
            .finish_daemon_recovery(prev_mode, started_ev.event_id, Vec::new())
            .unwrap();
        let caller = CallerAuthority {
            actor_id: ActorId::new(format!("uid:{}", effective_uid())).unwrap(),
            role: CallerRole::HumanOperator,
        };
        let pool = store.global_execution_pool_id().unwrap();
        let ev_confirm = EvidenceId::from_u128(0xA104_E001);
        let ev_hash = stage_cas_object(
            &store,
            b"{\"verified_external\":true}",
            "application/json",
            "evidence",
            &ev_confirm.to_string(),
        );

        let mut act_ids = Vec::new();
        for (seq, run_id) in [(401_u128, run_confirm), (402_u128, run_abandon)] {
            let mut start_env = CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(seq),
                command_id: CommandId::from_u128(seq),
                authority_generation: auth_1,
                actor_ref: Some(caller.actor_id.to_string()),
                project_id: Some(proj),
                aggregate_id: run_id.as_uuid(),
                expected_revision: Revision::new(1),
                command_type: "StartRun".to_owned(),
                payload: Map::new(),
            };
            start_env.actor_ref = Some(caller.actor_id.to_string());
            store
                .start_prepared_workflow_run(start_env, caller.clone())
                .unwrap();

            let state = store.inspect_mechanical_replay_state(run_id).unwrap();
            let worker_id = state.worker.replay_worker_id;
            let step_id = state.step_id;
            store
                .observe_replay_worker_eligibility(worker_id)
                .unwrap()
                .unwrap();
            let snap = store.execution_admission_snapshot(pool).unwrap();
            let mut deltas = BTreeMap::new();
            deltas.insert(Some(proj), 0);
            let (AdmissionOutcome::Admitted(commit), ()) = store
                .commit_execution_admission_with_report(pool, snap.token, move |_| {
                    Ok((
                        AdmissionDecision::Admit {
                            unit: unleash_store::AdmissionUnit::Replay(worker_id),
                            deficit_deltas: deltas,
                            consecutive_controls: 0,
                            budgets: Vec::<BudgetReservationRequest>::new(),
                        },
                        (),
                    ))
                })
                .unwrap()
            else {
                panic!("admit expected");
            };
            let fence = commit.lease.fence;
            store
                .start_mechanical_replay_worker(
                    worker_id,
                    commit.reservation_id,
                    commit.lease.lease_id,
                    fence,
                )
                .unwrap();
            let BeginMechanicalActionOutcome::Dispatched { action_id, .. } = store
                .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                    run_id,
                    step_id,
                    replay_worker_id: worker_id,
                    lease_id: commit.lease.lease_id,
                    fence,
                    action_type: "fixture.observe-row".to_owned(),
                    scope_key: "implementation".to_owned(),
                    provider_idempotency_key: r0_key_seed.clone(),
                    payload_hash: Sha256Digest::from_bytes(b"row0"),
                })
                .unwrap()
            else {
                panic!("expected Dispatched");
            };
            store
                .finish_mechanical_item_action(FinishMechanicalItemActionRequest {
                    action_id,
                    replay_worker_id: worker_id,
                    lease_id: commit.lease.lease_id,
                    fence,
                    outcome_state: "outcome_unknown".to_owned(),
                    advance_item: None,
                })
                .unwrap();
            store
                .fail_or_block_mechanical_replay_run(
                    run_id,
                    worker_id,
                    Some((commit.reservation_id, commit.lease.lease_id, fence)),
                    "ACTION_OUTCOME_UNKNOWN",
                    "uncertain dispatch before restart",
                    true,
                )
                .unwrap();
            act_ids.push(action_id);
        }

        let act_confirm = act_ids[0];
        let act_abandon = act_ids[1];
        let owner_s = caller.actor_id.to_string();
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                tx.execute(
                    "INSERT INTO evidence(evidence_id, kind, action_id, run_id, snapshot_ref, object_hash, producer_id, observed_at_ms, schema_version, supersedes_id, availability)
                     VALUES(?1, 'observation', ?2, ?3, 'external-confirm', ?4, ?5, ?6, 1, NULL, 'available')",
                    params![
                        ev_confirm.to_string(),
                        act_confirm.to_string(),
                        run_confirm.to_string(),
                        ev_hash.as_prefixed_str(),
                        owner_s,
                        now.as_i64(),
                    ],
                )?;
                Ok(())
            })
            .unwrap();
        store.shutdown().unwrap();
        (act_confirm, act_abandon, ev_confirm)
    })
    .await
    .unwrap();

    let handle_2 = bench.start().await;
    let mut cli_2 = bench.connect(&handle_2, vec![]).await;

    // 1) Resolve run_confirm with external_effect_confirmed_by_evidence -> resumes & completes without duplicate row 0!
    let pre_conf = poll_run_until_state(&mut cli_2, proj, run_confirm, "blocked", 500).await;
    assert_eq!(pre_conf.replay_actions.len(), 1);
    assert_eq!(
        pre_conf.replay_actions[0].action_id,
        act_confirm.to_string()
    );
    cli_2
        .send_command(&cmd_env(
            &cli_2,
            600,
            Some(proj),
            act_confirm.as_uuid(),
            Revision::new(u64::try_from(pre_conf.replay_actions[0].revision).unwrap()),
            "ResolveActionOutcome",
            json!({
                "action_id": act_confirm,
                "disposition": "external_effect_confirmed_by_evidence",
                "evidence_ids": [ev_confirm],
                "reason": "verified external ledger receipt"
            }),
        ))
        .await
        .unwrap();

    let done_conf = poll_run_until_state(&mut cli_2, proj, run_confirm, "succeeded", 650).await;
    assert_eq!(done_conf.for_each_cursors[0].next_index, 2);
    assert_eq!(done_conf.for_each_cursors[0].batch_start, 2);
    assert_eq!(
        done_conf
            .replay_actions
            .iter()
            .filter(|a| a.provider_idempotency_key.as_deref() == Some(row_0_key.as_str()))
            .count(),
        1,
        "external_effect_confirmed_by_evidence must skip row 0 without duplicate dispatch"
    );

    // 2) Resolve run_abandon with abandon_effect -> MUST abort cleanly as `failed` with zero duplicate dispatch!
    let pre_abnd = poll_run_until_state(&mut cli_2, proj, run_abandon, "blocked", 700).await;
    assert_eq!(pre_abnd.replay_actions.len(), 1);
    cli_2
        .send_command(&cmd_env(
            &cli_2,
            750,
            Some(proj),
            act_abandon.as_uuid(),
            Revision::new(u64::try_from(pre_abnd.replay_actions[0].revision).unwrap()),
            "ResolveActionOutcome",
            json!({
                "action_id": act_abandon,
                "disposition": "abandon_effect",
                "reason": "operator abandons ambiguous effect"
            }),
        ))
        .await
        .unwrap();

    let done_abnd = poll_run_until_state(&mut cli_2, proj, run_abandon, "failed", 800).await;
    assert_eq!(
        done_abnd
            .replay_actions
            .iter()
            .filter(|a| a.provider_idempotency_key.as_deref() == Some(row_0_key.as_str()))
            .count(),
        1,
        "abandon_effect must never silently re-dispatch row 0"
    );

    let ov: GetOverviewResponse = serde_json::from_value(
        cli_2
            .query(&query_env(899, None, "GetOverview", json!({})))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(ov.active_slots, 0);

    drop(cli_2);
    handle_2
        .shutdown_graceful("resolve outcome e2e done")
        .await
        .unwrap();
}

#[tokio::test]
async fn t_auto01_pause_run_resume_run_unblocks_waiting_durable_and_completes_e2e() {
    let proj = ProjectId::from_u128(0xA105_0001);
    let bench = AuditBench::new("auto01-pause-resume", proj);
    let handle_1 = bench.start().await;
    let mut cli_1 = bench.connect(&handle_1, vec![]).await;
    let auth_1 = cli_1.hello().authority_generation;

    cli_1
        .send_command(&cmd_env(
            &cli_1,
            1,
            Some(proj),
            proj.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({"name": "AUTO-01 PauseResume Project", "weight": 1}),
        ))
        .await
        .unwrap();

    let csv_bytes = b"id,val\nr1,alpha\nr2,beta\n";
    let dr_id = upload_csv_revision(&mut cli_1, proj, 10, csv_bytes, "rfc4180").await;
    let (av_id, av_digest) =
        publish_replay_rows_automation(&mut cli_1, proj, &dr_id, 5, 1, 100).await;

    let mission_id = MissionId::from_u128(0xA105_2001);
    let mandate = cli_1
        .send_command(&cmd_env(
            &cli_1,
            300,
            Some(proj),
            mission_id.as_uuid(),
            Revision::INITIAL,
            "AssignMission",
            json!({
                "completion_policy": "mechanical",
                "scopes": { "implementation": { "kind": "project", "revision": 1 } }
            }),
        ))
        .await
        .unwrap();
    let scope_ref = mandate
        .result_ref
        .unwrap()
        .strip_prefix("mission-scope:")
        .unwrap()
        .to_owned();
    let run_id = RunId::from_u128(0xA105_3001);
    cli_1
        .send_command(&cmd_env(
            &cli_1,
            301,
            Some(proj),
            run_id.as_uuid(),
            Revision::INITIAL,
            "CreateRun",
            json!({
                "mission_id": mission_id,
                "scope_ref": scope_ref,
                "source": {
                    "kind": "automation_version",
                    "id": av_id,
                    "version": 1,
                    "digest": av_digest,
                    "automation_mode": "replay",
                    "data_revision_ref": dr_id
                },
                "purpose": "operational",
                "selection_reason": "AUTO-01 PauseRun -> ResumeRun E2E"
            }),
        ))
        .await
        .unwrap();
    drop(cli_1);
    handle_1
        .shutdown_graceful("prep pause/resume")
        .await
        .unwrap();

    let csv_rev =
        import_csv_revision(csv_bytes, &CsvParseProfile::default(), None, 1, None).unwrap();
    let item_0_val =
        json!({ "row_id": csv_rev.rows[0].row_id, "cells": csv_rev.rows[0].raw_cells });
    let item_0_digest = canonical_jcs_digest(&item_0_val).unwrap();
    let row_0_key = format!("fixture.rows-replay:observe-row:{item_0_digest}:0");
    let batch_0_digest = canonical_jcs_digest(&vec![
        canonical_jcs_digest(&(0_usize, &item_0_val)).unwrap(),
    ])
    .unwrap();
    let batch_0_key = format!("fixture.rows-replay:record-batch:batch:{batch_0_digest}");

    let cfg_store = bench.store_config();
    let (fence_1, paused_rev) = tokio::task::spawn_blocking(move || {
        let mut cfg = cfg_store;
        let boot_id = current_boot_identity().unwrap().as_str().to_owned();
        cfg.boot_identity.clone_from(&boot_id);
        let store = UnleashStore::open(cfg).unwrap();
        let (_, prev_mode, started_ev) = store
            .enter_daemon_recovery(&boot_id, DaemonInstanceId::from_u128(0xA105_D001))
            .unwrap();
        store
            .finish_daemon_recovery(prev_mode, started_ev.event_id, Vec::new())
            .unwrap();
        let caller = CallerAuthority {
            actor_id: ActorId::new(format!("uid:{}", effective_uid())).unwrap(),
            role: CallerRole::HumanOperator,
        };
        let mut start_env = CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(401),
            command_id: CommandId::from_u128(401),
            authority_generation: auth_1,
            actor_ref: Some(caller.actor_id.to_string()),
            project_id: Some(proj),
            aggregate_id: run_id.as_uuid(),
            expected_revision: Revision::new(1),
            command_type: "StartRun".to_owned(),
            payload: Map::new(),
        };
        start_env.actor_ref = Some(caller.actor_id.to_string());
        store
            .start_prepared_workflow_run(start_env, caller.clone())
            .unwrap();

        let state = store.inspect_mechanical_replay_state(run_id).unwrap();
        let worker_id = state.worker.replay_worker_id;
        let step_id = state.step_id;
        let pool = store.global_execution_pool_id().unwrap();
        store
            .observe_replay_worker_eligibility(worker_id)
            .unwrap()
            .unwrap();
        let snap = store.execution_admission_snapshot(pool).unwrap();
        let mut deltas = BTreeMap::new();
        deltas.insert(Some(proj), 0);
        let (AdmissionOutcome::Admitted(commit_1), ()) = store
            .commit_execution_admission_with_report(pool, snap.token, move |_| {
                Ok((
                    AdmissionDecision::Admit {
                        unit: unleash_store::AdmissionUnit::Replay(worker_id),
                        deficit_deltas: deltas,
                        consecutive_controls: 0,
                        budgets: Vec::<BudgetReservationRequest>::new(),
                    },
                    (),
                ))
            })
            .unwrap()
        else {
            panic!("expected admit");
        };
        let fence_1 = commit_1.lease.fence;
        store
            .start_mechanical_replay_worker(
                worker_id,
                commit_1.reservation_id,
                commit_1.lease.lease_id,
                fence_1,
            )
            .unwrap();
        let BeginMechanicalActionOutcome::Dispatched { action_id: a0, .. } = store
            .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                run_id,
                step_id,
                replay_worker_id: worker_id,
                lease_id: commit_1.lease.lease_id,
                fence: fence_1,
                action_type: "fixture.observe-row".to_owned(),
                scope_key: "implementation".to_owned(),
                provider_idempotency_key: row_0_key,
                payload_hash: Sha256Digest::from_bytes(b"row0"),
            })
            .unwrap()
        else {
            panic!("expected row0");
        };
        store
            .finish_mechanical_item_action(FinishMechanicalItemActionRequest {
                action_id: a0,
                replay_worker_id: worker_id,
                lease_id: commit_1.lease.lease_id,
                fence: fence_1,
                outcome_state: "observed_success".to_owned(),
                advance_item: Some(ItemCursorAdvance {
                    item_index: 0,
                    batch_size: 1,
                    has_after_batch: true,
                    item_results_ref: None,
                }),
            })
            .unwrap();
        let BeginMechanicalActionOutcome::Dispatched { action_id: ab0, .. } = store
            .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                run_id,
                step_id,
                replay_worker_id: worker_id,
                lease_id: commit_1.lease.lease_id,
                fence: fence_1,
                action_type: "fixture.record-batch".to_owned(),
                scope_key: "implementation".to_owned(),
                provider_idempotency_key: batch_0_key,
                payload_hash: Sha256Digest::from_bytes(b"batch0"),
            })
            .unwrap()
        else {
            panic!("expected batch0");
        };
        store
            .finish_mechanical_after_batch_action(FinishMechanicalAfterBatchRequest {
                action_id: ab0,
                step_id,
                replay_worker_id: worker_id,
                lease_id: commit_1.lease.lease_id,
                fence: fence_1,
                outcome_state: "observed_success".to_owned(),
                end_exclusive: 1,
            })
            .unwrap();
        assert!(
            store
                .close_confirmed_after_batch_cursor(
                    run_id,
                    step_id,
                    worker_id,
                    commit_1.lease.lease_id,
                    fence_1,
                    1,
                )
                .unwrap()
                .is_some()
        );

        let cur_run_rev = store
            .inspect_mechanical_replay_state(run_id)
            .unwrap()
            .run_revision;
        let pause_commit = store
            .pause_run(unleash_store::workflow_simulations::PauseRunRequest {
                command_id: CommandId::from_u128(499),
                request_id: RequestId::from_u128(499),
                actor_id: caller.actor_id,
                authority_generation: auth_1,
                run_id,
                expected_revision: cur_run_rev,
                activities_reconciled: true,
                reason: "pause active mechanical replay".to_owned(),
            })
            .unwrap();
        assert_eq!(pause_commit.state, unleash_domain::RunState::Blocked);
        store
            .checkpoint_mechanical_replay_worker(
                worker_id,
                commit_1.reservation_id,
                commit_1.lease.lease_id,
                fence_1,
                WaitReason::WaitingOwner,
                true,
            )
            .unwrap();
        let paused_rev = store
            .inspect_mechanical_replay_state(run_id)
            .unwrap()
            .run_revision;
        store.shutdown().unwrap();
        (fence_1, paused_rev)
    })
    .await
    .unwrap();

    let handle_2 = bench.start().await;
    let mut cli_2 = bench.connect(&handle_2, vec![]).await;
    let paused_view = poll_run_until_state(&mut cli_2, proj, run_id, "paused", 500).await;
    assert_eq!(paused_view.replay_workers[0].state, "waiting_durable");

    cli_2
        .send_command(&cmd_env(
            &cli_2,
            600,
            Some(proj),
            run_id.as_uuid(),
            paused_rev,
            "ResumeRun",
            json!({
                "run_id": run_id,
                "reason": "resume mechanical replay after pause"
            }),
        ))
        .await
        .unwrap();

    let final_proj = poll_run_until_state(&mut cli_2, proj, run_id, "succeeded", 650).await;
    assert_eq!(final_proj.for_each_cursors[0].next_index, 2);
    assert_eq!(final_proj.for_each_cursors[0].batch_start, 2);
    assert_eq!(final_proj.replay_workers[0].state, "ended");
    assert_eq!(final_proj.replay_workers[0].attempt_ordinal, 2);
    assert!(final_proj.replay_workers[0].fence > i64::try_from(fence_1.as_u64()).unwrap());
    assert_eq!(final_proj.replay_actions.len(), 4);

    drop(cli_2);
    handle_2
        .shutdown_graceful("pause/resume e2e done")
        .await
        .unwrap();
}

#[tokio::test]
async fn t_auto01_synthetic_workflow_version_for_each_zero_agents_starts_cleanly() {
    let proj = ProjectId::from_u128(0xA103_0001);
    let bench = AuditBench::new("auto01-synthetic-wf", proj);
    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, vec![]).await;

    cli.send_command(&cmd_env(
        &cli,
        1,
        Some(proj),
        proj.as_uuid(),
        Revision::INITIAL,
        "CreateProject",
        json!({"name": "AUTO-01 WF Synthetic", "weight": 1}),
    ))
    .await
    .unwrap();

    let draft_id = DraftId::from_u128(0xA103_1001);
    let wf_doc = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "fixture.synthetic-for-each",
        "version": 1,
        "name": "Synthetic zero-agent replay",
        "description": "Reproduit la fixture for_each zero-agent auditée.",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 86400,
            "max_step_activations": 10,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "rows",
            "kind": "for_each",
            "items": { "source": "path", "path": "/input/rows" },
            "max_items": 2,
            "batch_size": 1,
            "body": {
                "id": "observe-row",
                "kind": "action",
                "operation": { "id": "fixture.observe-row", "version": 1 },
                "contract_profile": { "id": "fixture.observation", "version": 1 },
                "scope_key": "implementation",
                "inputs": {},
                "timeout_seconds": 30,
                "max_attempts": 1,
                "retry_policy": "never"
            }
        },
        "completion": {
            "success_when": { "op": "exists", "path": "/results/rows/outputs" }
        }
    });
    cli.send_command(&cmd_env(
        &cli,
        10,
        Some(proj),
        draft_id.as_uuid(),
        Revision::INITIAL,
        "CreateWorkflowDraft",
        json!({ "source": { "kind": "text", "text": serde_json::to_string_pretty(&wf_doc).unwrap() } }),
    ))
    .await
    .unwrap();

    let val_id = Uuid::from_u128(0xA103_1002);
    cli.send_command(&cmd_env(
        &cli,
        11,
        Some(proj),
        val_id,
        Revision::INITIAL,
        "ValidateWorkflowDraft",
        json!({ "draft_id": draft_id, "draft_revision": 1, "catalogue_snapshot_ref": null }),
    ))
    .await
    .unwrap();
    let val_res = cli
        .query(&query_env(
            12,
            Some(proj),
            "GetWorkflowValidation",
            json!({ "validation_report_id": val_id }),
        ))
        .await
        .unwrap();
    let wf_digest: Sha256Digest =
        serde_json::from_value(val_res.result["normalized_digest"].clone()).unwrap();

    cli.send_command(&cmd_env(
        &cli,
        13,
        Some(proj),
        draft_id.as_uuid(),
        Revision::new(1),
        "PublishWorkflowVersion",
        json!({
            "draft_id": draft_id,
            "draft_revision": 1,
            "validation_report_id": val_id,
            "normalized_digest": wf_digest,
            "workflow_id": "fixture.synthetic-for-each",
            "expected_previous_version": 0
        }),
    ))
    .await
    .unwrap();

    let mission_id = MissionId::from_u128(0xA103_2001);
    let mandate = cli
        .send_command(&cmd_env(
            &cli,
            20,
            Some(proj),
            mission_id.as_uuid(),
            Revision::INITIAL,
            "AssignMission",
            json!({
                "completion_policy": "mechanical",
                "scopes": { "implementation": { "kind": "project", "revision": 1 } }
            }),
        ))
        .await
        .unwrap();
    let scope_ref = mandate
        .result_ref
        .unwrap()
        .strip_prefix("mission-scope:")
        .unwrap()
        .to_owned();

    let run_id = RunId::from_u128(0xA103_3001);
    cli.send_command(&cmd_env(
        &cli,
        21,
        Some(proj),
        run_id.as_uuid(),
        Revision::INITIAL,
        "CreateRun",
        json!({
            "mission_id": mission_id,
            "scope_ref": scope_ref,
            "source": {
                "kind": "workflow_version",
                "id": "fixture.synthetic-for-each",
                "version": 1,
                "digest": wf_digest
            },
            "purpose": "operational",
            "selection_reason": "AUTO-01 synthetic workflow check"
        }),
    ))
    .await
    .unwrap();

    let start_rcpt = cli
        .send_command(&cmd_env(
            &cli,
            22,
            Some(proj),
            run_id.as_uuid(),
            Revision::new(1),
            "StartRun",
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(start_rcpt.state, ReceiptState::Completed);

    let done = poll_run_until_state(&mut cli, proj, run_id, "succeeded", 100).await;
    assert_eq!(done.for_each_cursors.len(), 1);
    assert_eq!(done.replay_workers.len(), 1);
    assert_eq!(done.replay_workers[0].state, "ended");

    drop(cli);
    handle
        .shutdown_graceful("auto01 synthetic done")
        .await
        .unwrap();
}

#[tokio::test]
async fn t_auto03_semicolon_vs_comma_dry_run_ipc_parity() {
    let proj = ProjectId::from_u128(0xA104_0001);
    let bench = AuditBench::new("auto03-semicolon-ipc", proj);
    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, vec![]).await;

    cli.send_command(&cmd_env(
        &cli,
        1,
        Some(proj),
        proj.as_uuid(),
        Revision::INITIAL,
        "CreateProject",
        json!({"name": "AUTO-03 Parity", "weight": 1}),
    ))
    .await
    .unwrap();

    let comma_2 = upload_csv_revision(&mut cli, proj, 10, b"id,v\n1,a\n2,b\n", "csv_comma").await;
    let semi_2 =
        upload_csv_revision(&mut cli, proj, 11, b"id;v\n1;a\n2;b\n", "csv_semicolon").await;
    let semi_3 = upload_csv_revision(
        &mut cli,
        proj,
        12,
        b"id;v\n1;a\n2;b\n3;c\n",
        "csv_semicolon",
    )
    .await;
    let semi_4 = upload_csv_revision(
        &mut cli,
        proj,
        13,
        b"id;v\n1;a\n2;b\n3;c\n4;d\n",
        "csv_semicolon",
    )
    .await;

    let intent = cli
        .send_command(&cmd_env(
            &cli,
            20,
            Some(proj),
            Uuid::from_u128(0xA104_1001),
            Revision::INITIAL,
            "DeclareWorkIntent",
            json!({
                "category": "technical_resource",
                "objective": "AUTO-03 semicolon parity",
                "mission_id": null,
                "constraints": [],
                "deadline_at": null
            }),
        ))
        .await
        .unwrap();
    let disc = cli
        .send_command(&cmd_env(
            &cli,
            21,
            Some(proj),
            Uuid::from_u128(0xA104_1002),
            Revision::INITIAL,
            "DiscoverResources",
            json!({
                "intent_id": intent.aggregate_id,
                "intent_revision": intent.new_revision,
                "resource_kinds": ["technical_resource"],
                "query": "auto03",
                "scope": {
                    "project_id": proj,
                    "repo_ids": [],
                    "source_binding_ids": [],
                    "registry_scopes": ["project"]
                },
                "consumer_context_ref": null,
                "include_unmerged": false,
                "required_freshness": "current",
                "limit": 20
            }),
        ))
        .await
        .unwrap();
    let page_resp = cli
        .query(&query_env(
            200,
            Some(proj),
            "GetCommandReceipt",
            json!({
                "command_id": disc.command_id,
                "result_ref": disc.result_ref.as_deref().unwrap()
            }),
        ))
        .await
        .unwrap();
    let query_id: Uuid = serde_json::from_value(page_resp.result["query_id"].clone()).unwrap();
    let catalog_revision = page_resp.result["catalog_revision"].as_u64().unwrap();
    let dec_rcpt = cli
        .send_command(&cmd_env(
            &cli,
            201,
            Some(proj),
            Uuid::from_u128(0xA104_1003),
            Revision::INITIAL,
            "RecordDiscoveryDecision",
            json!({
                "intent_id": intent.aggregate_id,
                "intent_revision": intent.new_revision,
                "query_ids": [query_id],
                "purpose": "pre_creation",
                "decision": "create",
                "strategy": "new",
                "candidate_ids": [],
                "justification": "AUTO-03 semicolon parity discovery clearance",
                "target_resource_id": null,
                "target_version_ref": null,
                "supersedes_receipt_id": null,
                "creation_use_id": null,
                "expected_catalog_revision": catalog_revision
            }),
        ))
        .await
        .unwrap();
    let disc_id = dec_rcpt.result_ref.unwrap();

    let draft_uuid = Uuid::from_u128(0xA104_2001);
    let draft_id = draft_uuid.to_string();
    let content = json!({
        "template_id": "template.replay-rows",
        "parameters": {
            "procedure_id": "fixture.observe-row",
            "procedure_version": 1,
            "data_source": "data/rows.csv",
            "target_scope": "implementation",
            "max_items": 3,
            "batch_size": 2
        }
    })
    .to_string();
    cli.send_command(&cmd_env(
        &cli,
        22,
        Some(proj),
        draft_uuid,
        Revision::INITIAL,
        "CreateAutomationDraft",
        json!({
            "entry_id": "fixture.auto03-parity",
            "origin_kind": "manual",
            "discovery_receipt_id": disc_id,
            "supported_modes": ["replay"],
            "content": content
        }),
    ))
    .await
    .unwrap();
    cli.send_command(&cmd_env(
        &cli,
        23,
        Some(proj),
        draft_uuid,
        Revision::new(1),
        "ValidateAutomationDraft",
        json!({ "draft_id": draft_id, "draft_revision": 1 }),
    ))
    .await
    .unwrap();

    for (idx, (dr, expect_pass)) in [
        (comma_2.as_str(), true),
        (semi_2.as_str(), true),
        (semi_3.as_str(), true),
        (semi_4.as_str(), false),
    ]
    .into_iter()
    .enumerate()
    {
        let seq = 100 + u128::try_from(idx).unwrap() * 2;
        let eval_rcpt = cli
            .send_command(&cmd_env(
                &cli,
                seq,
                Some(proj),
                draft_uuid,
                Revision::new(2),
                "EvaluateAutomationDraft",
                json!({
                    "draft_id": draft_id,
                    "template_id": "template.replay-rows",
                    "draft_revision": 2,
                    "data_revision_id": dr,
                    "automation_mode": "replay",
                    "model_policy": "forbidden",
                    "target": "fixture",
                    "target_ref": "fixture://auto03",
                    "dry_run": true,
                    "explicit_real_target_confirmed": false,
                    "oracles": ["schema", "bounds", "dry_run", "data_revision"],
                    "budget_micros": 0,
                    "seed": 1
                }),
            ))
            .await
            .unwrap();
        let eval_id = eval_rcpt
            .result_ref
            .unwrap()
            .strip_prefix("automation-evaluation:")
            .unwrap()
            .to_owned();
        let eval_proj: AutomationEvaluationProjection = serde_json::from_value(
            cli.query(&query_env(
                seq + 1,
                Some(proj),
                "GetAutomationEvaluation",
                json!({ "evaluation_id": eval_id }),
            ))
            .await
            .unwrap()
            .result,
        )
        .unwrap();
        let expected_state = if expect_pass {
            AutomationEvaluationState::Passed
        } else {
            AutomationEvaluationState::Failed
        };
        assert_eq!(
            eval_proj.state, expected_state,
            "AUTO-03 mismatch for dr={dr}"
        );
        assert_eq!(eval_proj.automation_mode, AutomationMode::Replay);
    }

    drop(cli);
    handle.shutdown_graceful("auto03 done").await.unwrap();
}

#[tokio::test]
async fn t_fun007_live_daemon_eof_holds_slot_reconciling_and_rejects_resume() {
    #[derive(Deserialize)]
    struct InvView {
        state: String,
        revision: u64,
        attempts: Vec<Value>,
    }

    let dir = local_test_dir("fun007-ext-e2e").unwrap();
    let data = dir.path().join("data");
    let rdv = dir.path().join("rdv");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&rdv).unwrap();
    std::fs::set_permissions(&rdv, std::fs::Permissions::from_mode(0o700)).unwrap();

    let py = ["/usr/bin/python3", "/usr/local/bin/python3", "/bin/python3"]
        .into_iter()
        .map(Path::new)
        .find(|p| p.is_file())
        .unwrap();
    let marker = dir.path().join("w1.started");
    let worker_script = dir.path().join("eof_w1.py");
    let script_body = format!(
        r#"#!{py}
import hashlib, json, os, struct, sys
def read_frame():
    h = sys.stdin.buffer.read(4)
    if not h or len(h) < 4: return None
    (n,) = struct.unpack(">I", h)
    b = sys.stdin.buffer.read(n)
    return None if len(b) < n else json.loads(b.decode("utf-8"))
def write_frame(o):
    d = json.dumps(o, separators=(",", ":")).encode("utf-8")
    sys.stdout.buffer.write(struct.pack(">I", len(d)) + d)
    sys.stdout.buffer.flush()
def cd(o):
    return "sha256:" + hashlib.sha256(json.dumps(o, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")).hexdigest()
b = read_frame()
if b is None: sys.exit(0)
wv, bd, pid = b["wire_version"], b["binding"], os.getpid()
write_frame({{"wire_version": wv, "kind": "ready", "pid": pid, "binding": bd}})
p = read_frame()
if p is None: sys.exit(0)
a = {{"wire_version": wv, "kind": "activated", "pid": pid, "binding": bd}}
if "workflow_task" in p: a["workflow_task_digest"] = cd(p["workflow_task"])
if "entry_skill" in p: a["entry_skill_pin_digest"] = cd(p["entry_skill"]["pin"])
write_frame(a)
open({marker:?}, "w").write(str(pid))
sys.stdout.buffer.close()
sys.exit(0)
"#,
        py = py.display(),
        marker = marker.to_string_lossy().as_ref()
    );
    std::fs::write(&worker_script, script_body).unwrap();
    std::fs::set_permissions(&worker_script, std::fs::Permissions::from_mode(0o700)).unwrap();

    let data_seed = data.clone();
    let (project_id, def_digest) = tokio::task::spawn_blocking(move || {
        let mut cfg = StoreConfig::new(&data_seed);
        cfg.owner_uid = effective_uid();
        current_boot_identity()
            .unwrap()
            .as_str()
            .clone_into(&mut cfg.boot_identity);
        let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
        let (f, _, _) = wf_fixture::prepare_with_role(
            cfg,
            actor,
            AgentLevel::N,
            |_, _, _| {},
            |role| *role.pointer_mut("/scope_policy/worktree_required").unwrap() = json!(false),
        );
        let ids = Arc::clone(&f.store.config().id_generator);
        f.store
            .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
                unleash_store::ensure_global_execution_pool_tx(tx, ids.as_ref())
            })
            .unwrap();
        let pool = f.store.global_execution_pool_id().unwrap();
        f.store
            .configure_execution_pool(ExecutionPoolParams {
                pool_id: pool,
                requested_limit: 1,
                ..ExecutionPoolParams::default()
            })
            .unwrap();
        let digest: String = f
            .store
            .read_snapshot(|db, _| {
                Ok(db.query_row(
                    "SELECT content_hash FROM workflow_versions WHERE workflow_version_id = ?1",
                    [wf_fixture::PUBLISHED],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        let proj = f
            .envelope(
                21,
                wf_fixture::RUN.as_uuid(),
                Revision::INITIAL,
                "CreateRun",
            )
            .project_id
            .unwrap();
        f.store.shutdown().unwrap();
        (proj, digest)
    })
    .await
    .unwrap();

    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.clone()),
        rendezvous_dir: Some(rdv),
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon started expected");
    };
    handle.wait_ready().await.unwrap();
    let mut cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "fun007-ext",
    ))
    .await
    .unwrap();

    let pid_prof = Uuid::from_u128(0xF770_0001);
    cli.send_command(&cmd_env(
        &cli,
        10,
        Some(project_id),
        pid_prof,
        Revision::INITIAL,
        "SetProviderProfile",
        json!({
            "provider_kind": "lmstudio",
            "dialect": { "kind": "openai_chat_completions", "version": 1 },
            "endpoint": "http://127.0.0.1:9/v1",
            "model": "workflow-fixture-local-1",
            "locality": "local_only",
            "server_management": "user_managed",
            "auth": { "kind": "none" },
            "pricing": { "kind": "none_local" },
            "limits": {
                "max_inflight": 1, "connect_timeout_ms": 2000, "queue_timeout_ms": 1000,
                "load_timeout_ms": 180_000, "first_token_timeout_ms": 60_000,
                "generation_timeout_ms": 300_000
            },
            "declared_capabilities": ["text"]
        }),
    ))
    .await
    .unwrap();
    let prof_q = cli
        .query(&query_env(
            11,
            Some(project_id),
            "GetProviderProfile",
            json!({ "profile_id": pid_prof, "profile_version": 1 }),
        ))
        .await
        .unwrap()
        .result;
    let pref = json!({
        "profile_id": pid_prof,
        "profile_version": 1,
        "digest": prof_q["configuration_digest"],
    });
    let scope = json!({ "kind": "project", "owner_id": project_id });
    cli.send_command(&cmd_env(
        &cli,
        12,
        Some(project_id),
        project_id.as_uuid(),
        Revision::INITIAL,
        "SetSettings",
        json!({
            "scope_kind": "project",
            "scope_id": project_id,
            "patch": {
                "model_selection_binding": {
                    "operation": "upsert",
                    "configuration_scope": scope,
                    "skill_ref": { "skill_id": "skill.fixture", "skill_version": 1, "skill_scope": scope },
                    "preferred_profile_ref": pref,
                },
                "model_policy_version": {
                    "operation": "publish",
                    "policy_id": "policy.fixture",
                    "allowed_profiles": [pref],
                    "allowed_capabilities": ["text"],
                    "fallback_profiles": [],
                    "limits": { "max_llm_calls": 0, "max_output_tokens": 0, "max_cost_microusd": 0, "max_duration_seconds": 60 },
                }
            }
        }),
    ))
    .await
    .unwrap();

    let mut invs = Vec::new();
    for idx in 0_u128..2 {
        let mid = MissionId::from_u128(0xF770_1000 + idx);
        let rid = RunId::from_u128(0xF770_2000 + idx);
        let aid = AgentId::from_u128(0xF770_3000 + idx);
        let base = 100 + idx * 10;
        let mandate = cli
            .send_command(&cmd_env(
                &cli,
                base,
                Some(project_id),
                mid.as_uuid(),
                Revision::INITIAL,
                "AssignMission",
                json!({
                    "completion_policy": "mechanical",
                    "scopes": { "implementation": { "kind": "project", "revision": 1 } }
                }),
            ))
            .await
            .unwrap();
        let sref = mandate
            .result_ref
            .unwrap()
            .strip_prefix("mission-scope:")
            .unwrap()
            .to_owned();
        cli.send_command(&cmd_env(
            &cli,
            base + 1,
            Some(project_id),
            rid.as_uuid(),
            Revision::INITIAL,
            "CreateRun",
            json!({
                "mission_id": mid,
                "scope_ref": sref,
                "source": { "kind": "workflow_version", "id": "workflow.merge-only", "version": 1, "digest": def_digest },
                "purpose": "operational",
                "selection_reason": "fun007 ext"
            }),
        ))
        .await
        .unwrap();
        cli.send_command(&cmd_env(
            &cli,
            base + 2,
            Some(project_id),
            rid.as_uuid(),
            Revision::new(1),
            "StartRun",
            json!({}),
        ))
        .await
        .unwrap();
        let db_p = data.join("unleash-authority.db");
        let task_id: Uuid = tokio::task::spawn_blocking(move || {
            let ro = Connection::open_with_flags(db_p, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            let s: String = ro
                .query_row(
                    "SELECT task_id FROM tasks WHERE run_id = ?1 LIMIT 1",
                    [rid.to_string()],
                    |r| r.get(0),
                )
                .unwrap();
            s.parse::<Uuid>().unwrap()
        })
        .await
        .unwrap();
        cli.send_command(&cmd_env(
            &cli,
            base + 3,
            Some(project_id),
            aid.as_uuid(),
            Revision::INITIAL,
            "CreateAgent",
            json!({ "mission_id": mid, "mission_revision": mandate.new_revision, "task_id": task_id, "task_revision": 1 }),
        ))
        .await
        .unwrap();
        let ar = cli
            .send_command(&cmd_env(
                &cli,
                base + 4,
                Some(project_id),
                task_id,
                Revision::new(1),
                "AssignTask",
                json!({ "agent_id": aid }),
            ))
            .await
            .unwrap();
        invs.push(
            ar.result_ref
                .unwrap()
                .strip_prefix("invocation:")
                .unwrap()
                .parse::<InvocationId>()
                .unwrap(),
        );
    }

    assert!(handle.select_packaged_worker(worker_script));
    let inv1 = invs[0];
    let inv2 = invs[1];

    let inv1_rec: InvView = tokio::time::timeout(Duration::from_secs(10), async {
        let mut s = 500_u128;
        loop {
            s += 1;
            let v: InvView = serde_json::from_value(
                cli.query(&query_env(
                    s,
                    Some(project_id),
                    "GetInvocation",
                    json!({"invocation_id": inv1}),
                ))
                .await
                .unwrap()
                .result,
            )
            .unwrap();
            if v.state == "reconciling" {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(inv1_rec.attempts.len(), 1);
    assert!(marker.exists());

    // Tentative de ResumeRecoveredInvocation sur inv1 tant que reconciling doit être refusée!
    let premature_resume = cli
        .send_command(&cmd_env(
            &cli,
            800,
            Some(project_id),
            inv1.as_uuid(),
            Revision::new(inv1_rec.revision),
            "ResumeRecoveredInvocation",
            json!({
                "invocation_id": inv1,
                "budget_verified": true,
                "reason": "must fail while reconciling holds slot"
            }),
        ))
        .await;
    assert!(
        premature_resume.is_err(),
        "FUN-007: ResumeRecoveredInvocation must fail while worker is reconciling"
    );

    let inv2_q: InvView = serde_json::from_value(
        cli.query(&query_env(
            801,
            Some(project_id),
            "GetInvocation",
            json!({"invocation_id": inv2}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(inv2_q.state, "queued");
    assert!(inv2_q.attempts.is_empty());

    let ov: GetOverviewResponse = serde_json::from_value(
        cli.query(&query_env(802, None, "GetOverview", json!({})))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(ov.mode, DaemonMode::Ready);
    assert_eq!(ov.active_slots, 1);

    drop(cli);
    handle.shutdown_graceful("fun007 ext done").await.unwrap();
}
