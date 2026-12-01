//! Wave 3B-A : couverture d'intégration IPC complète sur UDS réel des 33 opérations
//! (`core_admin` 19 ops + `security_recovery` 14 ops), avec contrôles de périmètre,
//! rejeu idempotent, champs inconnus refusés sans écho, hygiène secrets (`INV-048`) et `INV-035`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing
)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{
    AuthVerifierPort, AuthenticatedSession, DaemonConfig, DaemonHandle, DaemonStartOutcome,
    PeerUidAuthVerifier, UnleashDaemon,
};
use unleash_domain::{
    ActionId, AgentId, AuthorityGeneration, BackupId, CommandId, DaemonMode, EvidenceId, GoalId,
    InvocationId, LeaseId, ManifestId, MissionId, OperationId, ProcessId, ProjectId, RequestId,
    Revision, RunId, SessionId, Sha256Digest, TerminalId, WorktreeId,
};
use unleash_protocol::dto::{
    CompareContextsResponse, ContextManifestProjection, DiscoverTerminalsResponse,
    GetActivitySnapshotResponse, GetClientCapabilitiesResponse, GetOperationResponse,
    GetOverviewResponse, GetSecretReferenceStatusResponse, GetWorkspaceDiffResponse,
    GetWorktreeResponse, ListAlertsResponse, ListProcessesResponse, ListWorkspacesResponse,
    ProcessProjection, RemoteRevocationState, SearchEventsResponse, SecretReferenceState,
    SourceSnapshotProjection, WorkspaceProjection,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, ProtocolVersion, QueryEnvelope,
    QueryResponse, ReasonCode, ReceiptState,
};
use unleash_store::{StoreConfig, UnleashStore};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

const PROJECT_A: ProjectId = ProjectId::from_u128(0x3ba0_0001);
const PROJECT_B: ProjectId = ProjectId::from_u128(0x3ba0_0002);

struct ScopedProjectAVerifier;

impl AuthVerifierPort for ScopedProjectAVerifier {
    fn authenticate_peer(
        &self,
        peer: unleash_platform::PeerCredentials,
        hello: &unleash_protocol::HelloRequest,
    ) -> Result<AuthenticatedSession, unleash_protocol::IpcError> {
        let mut session = PeerUidAuthVerifier.authenticate_peer(peer, hello)?;
        if hello.client_kind == ClientKind::Tui {
            session.allowed_projects = Some([PROJECT_A].into_iter().collect());
        }
        Ok(session)
    }
}

struct DaemonHarness {
    _rdv: TempDir,
    data: TempDir,
    handle: DaemonHandle,
    admin: UnleashClient,
    scoped: UnleashClient,
    next_id: u128,
}

impl DaemonHarness {
    async fn start(prefix: &str) -> Self {
        let rdv = local_test_dir(&format!("{prefix}-rdv")).unwrap();
        std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let data = local_test_dir(&format!("{prefix}-data")).unwrap();
        let cfg = DaemonConfig {
            data_root: Some(data.path().to_path_buf()),
            rendezvous_dir: Some(rdv.path().to_path_buf()),
            auth_verifier: Arc::new(ScopedProjectAVerifier),
            ..DaemonConfig::default()
        };
        let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg).await.unwrap() else {
            panic!("daemon attendu démarré");
        };
        let sock = handle.socket_path().to_path_buf();
        let admin = UnleashClient::connect(ClientConfig::new(
            sock.clone(),
            ClientKind::Cli,
            "wave3ba-admin",
        ))
        .await
        .unwrap();
        let scoped =
            UnleashClient::connect(ClientConfig::new(sock, ClientKind::Tui, "wave3ba-tui"))
                .await
                .unwrap();
        Self {
            _rdv: rdv,
            data,
            handle,
            admin,
            scoped,
            next_id: 0x3ba1_0000,
        }
    }

    fn alloc_id(&mut self) -> u128 {
        self.next_id += 1;
        self.next_id
    }

    fn db_path(&self) -> PathBuf {
        self.data.path().join("unleash-authority.db")
    }

    fn auth_gen(&self) -> AuthorityGeneration {
        self.admin.hello().authority_generation
    }

    fn build_query(
        &mut self,
        name: &str,
        project_id: Option<ProjectId>,
        payload: Value,
    ) -> QueryEnvelope {
        let map = into_json_map(payload);
        let id = self.alloc_id();
        QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(id),
            query_type: name.to_owned(),
            project_id,
            payload: map,
        }
    }

    fn build_cmd(
        &mut self,
        name: &str,
        project_id: Option<ProjectId>,
        aggregate_id: Uuid,
        expected_revision: Revision,
        payload: Value,
    ) -> CommandEnvelope {
        let map = into_json_map(payload);
        let req = self.alloc_id();
        let cid = self.alloc_id();
        CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(req),
            command_id: CommandId::from_u128(cid),
            authority_generation: self.auth_gen(),
            actor_ref: None,
            project_id,
            aggregate_id,
            expected_revision,
            command_type: name.to_owned(),
            payload: map,
        }
    }

    async fn query_ok<T: serde::de::DeserializeOwned>(
        &mut self,
        use_admin: bool,
        name: &str,
        project_id: Option<ProjectId>,
        payload: Value,
    ) -> (QueryResponse, T) {
        let q = self.build_query(name, project_id, payload);
        let client = if use_admin {
            &mut self.admin
        } else {
            &mut self.scoped
        };
        let resp = client.query(&q).await.unwrap();
        let parsed: T = serde_json::from_value(resp.result.clone()).unwrap();
        (resp, parsed)
    }

    async fn replay_admin(&mut self, cmd: &CommandEnvelope) -> CommandReceipt {
        let mut replayed = cmd.clone();
        replayed.request_id = RequestId::from_u128(self.alloc_id());
        self.admin.send_command(&replayed).await.unwrap()
    }

    async fn create_projects(&mut self) {
        for (pid, name) in [(PROJECT_A, "Projet A"), (PROJECT_B, "Projet B")] {
            let cmd = self.build_cmd(
                "CreateProject",
                Some(pid),
                pid.as_uuid(),
                Revision::INITIAL,
                json!({"name": name, "weight": 1}),
            );
            self.admin.send_command(&cmd).await.unwrap();
        }
    }
}

fn into_json_map(val: Value) -> Map<String, Value> {
    match val {
        Value::Object(map) => map,
        other => panic!("payload objet JSON attendu, reçu: {other:?}"),
    }
}

fn with_unknown_field_cmd(cmd: &CommandEnvelope, marker: &str) -> CommandEnvelope {
    let mut c = cmd.clone();
    c.command_id = CommandId::from_u128(Uuid::new_v4().as_u128());
    c.request_id = RequestId::from_u128(Uuid::new_v4().as_u128());
    c.payload
        .insert("unexpected_field".to_owned(), json!(marker));
    c
}

fn with_unknown_field_query(q: &QueryEnvelope, marker: &str) -> QueryEnvelope {
    let mut out = q.clone();
    out.request_id = RequestId::from_u128(Uuid::new_v4().as_u128());
    out.payload
        .insert("unexpected_field".to_owned(), json!(marker));
    out
}

fn assert_invalid_no_echo_cmd(res: Result<CommandReceipt, ClientError>, marker: &str) {
    match res {
        Err(ClientError::Remote(e)) => {
            assert_eq!(e.code, ErrorCode::InvalidArgument);
            assert!(!e.message.contains(marker));
        }
        other => panic!("InvalidArgument sans écho attendu, reçu: {other:?}"),
    }
}

fn assert_invalid_no_echo_query(res: Result<QueryResponse, ClientError>, marker: &str) {
    match res {
        Err(ClientError::Remote(e)) => {
            assert_eq!(e.code, ErrorCode::InvalidArgument);
            assert!(!e.message.contains(marker));
        }
        other => panic!("InvalidArgument sans écho attendu, reçu: {other:?}"),
    }
}

fn assert_scope_denied<T: std::fmt::Debug>(res: Result<T, ClientError>) {
    match res {
        Err(ClientError::Remote(e)) => {
            assert_eq!(e.code, ErrorCode::ScopeDenied);
            assert_eq!(e.reason_code, Some(ReasonCode::AccessDenied));
        }
        other => panic!("ScopeDenied/AccessDenied attendu, reçu: {other:?}"),
    }
}

fn run_git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed in {}: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

struct CoreFixtureIds {
    _git_root: TempDir,
    repo_dir: PathBuf,
    wt_clean_dir: PathBuf,
    wt_dirty_dir: PathBuf,
    mission_a: MissionId,
    mission_b: MissionId,
    run_a: RunId,
    sess_a: SessionId,
    man_a1: ManifestId,
    man_a2: ManifestId,
    man_b1: ManifestId,
    inv_waiting: InvocationId,
    proc_live: ProcessId,
    proc_mismatch: ProcessId,
    proc_b: ProcessId,
    term_a: TerminalId,
    lease_a: LeaseId,
    wt_clean: WorktreeId,
    wt_dirty: WorktreeId,
    wt_b: WorktreeId,
    snap_a1: String,
    snap_a2: String,
    snap_b1: String,
    del_op_a: OperationId,
    del_op_b: OperationId,
}

fn setup_git_repo_and_worktrees(prefix: &str) -> (TempDir, PathBuf, PathBuf, PathBuf, PathBuf) {
    let root = local_test_dir(prefix).unwrap();
    let repo_dir = root.path().join("repo-a");
    let wt_clean_dir = root.path().join("wt-clean");
    let wt_dirty_dir = root.path().join("wt-dirty");
    let wt_b_dir = root.path().join("wt-b");
    std::fs::create_dir_all(&repo_dir).unwrap();

    run_git(&repo_dir, &["init", "-b", "main"]);
    run_git(&repo_dir, &["config", "user.name", "Unleash Test"]);
    run_git(&repo_dir, &["config", "user.email", "test@ovpt.local"]);
    std::fs::write(repo_dir.join("README.md"), "initial\n").unwrap();
    run_git(&repo_dir, &["add", "README.md"]);
    run_git(&repo_dir, &["commit", "-m", "initial"]);

    std::fs::write(repo_dir.join("README.md"), "initial\nupdated line\n").unwrap();
    run_git(&repo_dir, &["add", "README.md"]);
    run_git(&repo_dir, &["commit", "-m", "update readme"]);

    run_git(
        &repo_dir,
        &[
            "worktree",
            "add",
            "-b",
            "wt-clean",
            wt_clean_dir.to_str().unwrap(),
            "HEAD",
        ],
    );
    run_git(
        &repo_dir,
        &[
            "worktree",
            "add",
            "-b",
            "wt-dirty",
            wt_dirty_dir.to_str().unwrap(),
            "HEAD",
        ],
    );
    std::fs::write(wt_dirty_dir.join("untracked.txt"), "dirty bytes\n").unwrap();
    run_git(
        &repo_dir,
        &[
            "worktree",
            "add",
            "-b",
            "wt-b",
            wt_b_dir.to_str().unwrap(),
            "HEAD",
        ],
    );

    (root, repo_dir, wt_clean_dir, wt_dirty_dir, wt_b_dir)
}

fn open_rw_conn(db_path: &Path) -> Connection {
    let conn = Connection::open(db_path).unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    conn
}

fn seed_core_admin_fixtures(db_path: &Path) -> CoreFixtureIds {
    let (git_root, repo_dir, wt_clean_dir, wt_dirty_dir, wt_b_dir) =
        setup_git_repo_and_worktrees("wave3ba-git");
    let mut conn = open_rw_conn(db_path);
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();

    let (auth_gen, daemon_epoch, boot_id): (String, i64, String) = tx
        .query_row(
            "SELECT authority_generation, daemon_epoch, boot_identity FROM daemon_state WHERE singleton = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let trigger_event_id: String = tx
        .query_row(
            "SELECT event_id FROM events ORDER BY sequence ASC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();

    let now_ms = 1_700_000_000_000_i64;
    let d1 = Sha256Digest::from_bytes(b"obj-live-1").as_prefixed_str();
    let d2 = Sha256Digest::from_bytes(b"obj-live-2").as_prefixed_str();
    let d3 = Sha256Digest::from_bytes(b"obj-del-a").as_prefixed_str();
    let d4 = Sha256Digest::from_bytes(b"obj-del-b").as_prefixed_str();

    let principal_id = "uid:fixture-core";
    tx.execute(
        "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
         VALUES(?1, 'user', 'actor:fixture-core', 'active', ?2)",
        params![principal_id, now_ms],
    )
    .unwrap();

    let repos_json =
        json!([{"repo_id": "repo-a", "root_path": repo_dir.to_string_lossy()}]).to_string();
    tx.execute(
        "UPDATE projects SET repositories_json = ?1 WHERE project_id = ?2",
        params![repos_json, PROJECT_A.to_string()],
    )
    .unwrap();

    let n2_a = AgentId::from_u128(0x3ba2_0001);
    let n1_a = AgentId::from_u128(0x3ba2_0002);
    let n1_b = AgentId::from_u128(0x3ba2_0003);
    for (aid, lvl, parent, pid) in [
        (n2_a, "N+2", None, PROJECT_A),
        (n1_a, "N+1", Some(n2_a), PROJECT_A),
        (n1_b, "N+1", None, PROJECT_B),
    ] {
        tx.execute(
            "INSERT INTO agents(agent_id, level, organization_parent_id, created_by_agent_id, project_id, state, revision)
             VALUES(?1, ?2, ?3, ?3, ?4, 'active', 1)",
            params![aid.to_string(), lvl, parent.map(|a| a.to_string()), pid.to_string()],
        )
        .unwrap();
    }

    let del_op_a = OperationId::from_u128(0x3ba2_0010);
    let del_op_b = OperationId::from_u128(0x3ba2_0011);
    for (hash, rel, state, del_id, pid) in [
        (&d1, "objects/live-1", "live", None, Some(PROJECT_A)),
        (&d2, "objects/live-2", "live", None, Some(PROJECT_A)),
        (
            &d3,
            "objects/del-a",
            "tombstone",
            Some(del_op_a.to_string()),
            Some(PROJECT_A),
        ),
        (
            &d4,
            "objects/del-b",
            "tombstone",
            Some(del_op_b.to_string()),
            Some(PROJECT_B),
        ),
    ] {
        tx.execute(
            "INSERT INTO object_records(object_hash, object_generation, relative_path, byte_length, media_type, state, delete_operation_id, created_at_ms, project_id)
             VALUES(?1, 1, ?2, 16, 'application/json', ?3, ?4, ?5, ?6)",
            params![hash, rel, state, del_id, now_ms, pid.map(|p| p.to_string())],
        )
        .unwrap();
    }
    for (op_id, hash, rel, rsn) in [
        (del_op_a, &d3, "objects/del-a", "purge objet A"),
        (del_op_b, &d4, "objects/del-b", "purge objet B"),
    ] {
        tx.execute(
            "INSERT INTO object_deletions(delete_operation_id, object_hash, object_generation, relative_path, reason, decision_receipt_id, state, created_at_ms, completed_at_ms)
             VALUES(?1, ?2, 1, ?3, ?4, NULL, 'completed', ?5, ?5)",
            params![op_id.to_string(), hash, rel, rsn, now_ms],
        )
        .unwrap();
    }

    let sess_a = SessionId::from_u128(0x3ba2_0020);
    let sess_b = SessionId::from_u128(0x3ba2_0021);
    for (sid, aid) in [(sess_a, n1_a), (sess_b, n1_b)] {
        tx.execute(
            "INSERT INTO sessions(session_id, agent_id, head_manifest_id, revision, state, created_at_ms)
             VALUES(?1, ?2, NULL, 1, 'open', ?3)",
            params![sid.to_string(), aid.to_string(), now_ms],
        )
        .unwrap();
    }

    let manifest_left_a1 = ManifestId::from_u128(0x3ba2_0030);
    let manifest_right_a2 = ManifestId::from_u128(0x3ba2_0031);
    let manifest_other_b1 = ManifestId::from_u128(0x3ba2_0032);
    for (mid, sid, parent, rev, hash) in [
        (manifest_left_a1, sess_a, None, 0, &d1),
        (manifest_right_a2, sess_a, Some(manifest_left_a1), 1, &d2),
        (manifest_other_b1, sess_b, None, 0, &d1),
    ] {
        tx.execute(
            "INSERT INTO context_manifests(manifest_id, session_id, parent_manifest_id, base_session_revision, content_hash, schema_version, created_at_ms)
             VALUES(?1, ?2, ?3, ?4, ?5, 1, ?6)",
            params![mid.to_string(), sid.to_string(), parent.map(|m| m.to_string()), rev, hash, now_ms],
        )
        .unwrap();
    }
    tx.execute(
        "UPDATE sessions SET head_manifest_id = ?1 WHERE session_id = ?2",
        params![manifest_right_a2.to_string(), sess_a.to_string()],
    )
    .unwrap();
    tx.execute(
        "UPDATE sessions SET head_manifest_id = ?1 WHERE session_id = ?2",
        params![manifest_other_b1.to_string(), sess_b.to_string()],
    )
    .unwrap();

    tx.execute(
        "INSERT INTO workflow_versions(workflow_version_id, schema_version, visibility, content_hash, created_at_ms, publication_project_id)
         VALUES('wfv-core-1', 1, 'published', ?1, ?2, ?3)",
        params![d1, now_ms, PROJECT_A.to_string()],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO effective_bundles(bundle_hash, schema_version, role_version_id, workflow_version_id, requested_model_profile_version_id, allowed_model_policy_hash, initial_context_manifest_id, scope_id, scope_revision, content_object_hash)
         VALUES(?1, 1, 'role:dev:v1', 'wfv-core-1', 'prof:v1', ?1, ?2, ?3, 1, ?1)",
        params![d1, manifest_left_a1.to_string(), PROJECT_A.to_string()],
    )
    .unwrap();

    let goal_a = GoalId::from_u128(0x3ba2_0040);
    let goal_b = GoalId::from_u128(0x3ba2_0041);
    let mission_a = MissionId::from_u128(0x3ba2_0042);
    let mission_b = MissionId::from_u128(0x3ba2_0043);
    for (gid, pid) in [(goal_a, PROJECT_A), (goal_b, PROJECT_B)] {
        tx.execute(
            "INSERT INTO goals(goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, owner_epoch, completion_policy, state, definition_ref, revision, created_at_ms)
             VALUES(?1, ?2, 'user', ?3, NULL, 0, 'human', 'active', 'goal:v1', 1, ?4)",
            params![gid.to_string(), pid.to_string(), principal_id, now_ms],
        )
        .unwrap();
    }
    for (mid, gid, pid, leader) in [
        (mission_a, goal_a, PROJECT_A, n1_a),
        (mission_b, goal_b, PROJECT_B, n1_b),
    ] {
        tx.execute(
            "INSERT INTO missions(mission_id, goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, completion_policy, leader_agent_id, worktree_id, state, revision)
             VALUES(?1, ?2, ?3, 'user', ?4, NULL, 'human', ?5, NULL, 'active', 1)",
            params![mid.to_string(), gid.to_string(), pid.to_string(), principal_id, leader.to_string()],
        )
        .unwrap();
    }

    let run_a = RunId::from_u128(0x3ba2_0050);
    tx.execute(
        "INSERT INTO workflow_runs(run_id, mission_id, workflow_version_id, selection_reason, effective_bundle_hash, state, revision, started_at_ms)
         VALUES(?1, ?2, 'wfv-core-1', 'fixture', ?3, 'running', 1, ?4)",
        params![run_a.to_string(), mission_a.to_string(), d1, now_ms],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO tasks(task_id, mission_id, run_id, step_id, contract_version_id, scope_id, scope_revision, state, revision)
         VALUES('task-a', ?1, ?2, NULL, 'contract:v1', ?3, 1, 'running', 1)",
        params![mission_a.to_string(), run_a.to_string(), PROJECT_A.to_string()],
    )
    .unwrap();

    let inv_waiting = InvocationId::from_u128(0x3ba2_0060);
    tx.execute(
        "INSERT INTO invocations(invocation_id, agent_id, session_id, trigger_event_id, task_id, run_id, effective_bundle_hash, context_manifest_id, state, wait_reason, admission_class, revision, created_at_ms)
         VALUES(?1, ?2, ?3, ?4, 'task-a', ?5, ?6, ?7, 'waiting_durable', 'timer', NULL, 1, ?8)",
        params![inv_waiting.to_string(), n1_a.to_string(), sess_a.to_string(), trigger_event_id, run_a.to_string(), d1, manifest_right_a2.to_string(), now_ms],
    )
    .unwrap();

    let wt_clean = WorktreeId::from_u128(0x3ba2_0070);
    let wt_dirty = WorktreeId::from_u128(0x3ba2_0071);
    let wt_b = WorktreeId::from_u128(0x3ba2_0072);
    for (wtid, pid, rid, path, st) in [
        (wt_clean, PROJECT_A, "repo-a", &wt_clean_dir, "active"),
        (wt_dirty, PROJECT_A, "repo-a", &wt_dirty_dir, "active"),
        (wt_b, PROJECT_B, "repo-b", &wt_b_dir, "active"),
    ] {
        tx.execute(
            "INSERT INTO worktrees(worktree_id, project_id, repo_id, canonical_path, state, revision, created_at_ms)
             VALUES(?1, ?2, ?3, ?4, ?5, 1, ?6)",
            params![wtid.to_string(), pid.to_string(), rid, path.to_string_lossy().as_ref(), st, now_ms],
        )
        .unwrap();
    }

    let snapshot_alpha1 = "snap-a1".to_owned();
    let snapshot_alpha2 = "snap-a2".to_owned();
    let snapshot_beta1 = "snap-b1".to_owned();
    for (sid, pid, digest, rev) in [
        (&snapshot_alpha1, PROJECT_A, &d1, 1),
        (&snapshot_alpha2, PROJECT_A, &d2, 2),
        (&snapshot_beta1, PROJECT_B, &d1, 1),
    ] {
        tx.execute(
            "INSERT INTO source_snapshots(snapshot_id, project_id, source_kind, source_ref, content_digest, generation, consistency, manifest_object_hash, policy_revision, revision, observed_at_ms, state)
             VALUES(?1, ?2, 'git_snapshot', 'refs/heads/main', ?3, ?4, 'git_tree_coherent', ?3, 1, 1, ?5, 'live')",
            params![sid, pid.to_string(), digest, rev, now_ms],
        )
        .unwrap();
    }

    tx.execute(
        "INSERT INTO workspaces(workspace_id, project_id, kind, worktree_id, root_path, active_snapshot_id, state, revision, created_at_ms, updated_at_ms)
         VALUES('ws-clean', ?1, 'git_worktree', ?2, ?3, ?4, 'active', 1, ?5, ?5)",
        params![PROJECT_A.to_string(), wt_clean.to_string(), wt_clean_dir.to_string_lossy().as_ref(), snapshot_alpha1, now_ms],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO workspaces(workspace_id, project_id, kind, worktree_id, root_path, active_snapshot_id, state, revision, created_at_ms, updated_at_ms)
         VALUES('ws-b', ?1, 'git_worktree', ?2, ?3, ?4, 'active', 1, ?5, ?5)",
        params![PROJECT_B.to_string(), wt_b.to_string(), wt_b_dir.to_string_lossy().as_ref(), snapshot_beta1, now_ms],
    )
    .unwrap();

    let act_live = ActionId::from_u128(0x3ba2_0080);
    let act_mismatch = ActionId::from_u128(0x3ba2_0081);
    let act_b = ActionId::from_u128(0x3ba2_0082);
    let act_unk = ActionId::from_u128(0x3ba2_0083);
    for (aid, pid, st, auth_ref) in [
        (act_live, PROJECT_A, "in_flight", Some("auth-live")),
        (act_mismatch, PROJECT_A, "in_flight", Some("auth-mis")),
        (act_b, PROJECT_B, "in_flight", Some("auth-b")),
        (act_unk, PROJECT_A, "outcome_unknown", Some("auth-unk")),
    ] {
        tx.execute(
            "INSERT INTO actions(action_id, origin_kind, control_principal_id, run_id, action_type, payload_hash, authorization_ref, policy_revision, authority_generation, daemon_epoch, fence, state, reconcile_strategy, revision, created_at_ms, project_id, updated_at_ms)
             VALUES(?1, 'control_plane', ?2, ?3, 'terminal_spawn', ?4, ?5, 1, ?6, ?7, 1, ?8, 'observe_then_decide', 1, ?9, ?10, ?9)",
            params![
                aid.to_string(),
                principal_id,
                (pid == PROJECT_A).then(|| run_a.to_string()),
                d1,
                auth_ref,
                auth_gen,
                daemon_epoch,
                st,
                now_ms,
                pid.to_string()
            ],
        )
        .unwrap();
    }

    let lease_a = LeaseId::from_u128(0x3ba2_0090);
    let lease_b = LeaseId::from_u128(0x3ba2_0091);
    let term_a = TerminalId::from_u128(0x3ba2_0092);
    let term_b = TerminalId::from_u128(0x3ba2_0093);
    for (tid, lid, mid, fence) in [
        (term_a, lease_a, mission_a, 3_i64),
        (term_b, lease_b, mission_b, 1_i64),
    ] {
        tx.execute(
            "INSERT INTO resource_fences(authority_generation, resource_kind, resource_key, last_fence)
             VALUES(?1, 'terminal', ?2, ?3)",
            params![auth_gen, tid.to_string(), fence],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO resource_leases(lease_id, authority_generation, resource_kind, resource_key, owner_type, owner_id, daemon_epoch, fence, boot_identity, ttl_ms, last_heartbeat_seq, expires_at_ms, state)
             VALUES(?1, ?2, 'terminal', ?3, 'mission', ?4, ?5, ?6, ?7, 60000, 1, ?8, 'held')",
            params![lid.to_string(), auth_gen, tid.to_string(), mid.to_string(), daemon_epoch, fence, boot_id, now_ms + 60_000],
        )
        .unwrap();
    }

    let proc_live = ProcessId::from_u128(0x3ba2_00a0);
    let proc_mismatch = ProcessId::from_u128(0x3ba2_00a1);
    let proc_b = ProcessId::from_u128(0x3ba2_00a2);
    for (pid, aid, st, dir) in [
        (proc_live, act_live, "live", &wt_clean_dir),
        (
            proc_mismatch,
            act_mismatch,
            "identity_mismatch",
            &wt_clean_dir,
        ),
        (proc_b, act_b, "live", &wt_b_dir),
    ] {
        tx.execute(
            "INSERT INTO processes(process_id, action_id, process_run_uuid, authority_generation, host_id, pid, pgid, identity_backend, owner_uid, cwd_ref, worktree_id, state, last_observed_at_ms)
             VALUES(?1, ?2, ?3, ?4, NULL, NULL, NULL, 'procfs', 1000, ?5, NULL, ?6, ?7)",
            params![
                pid.to_string(),
                aid.to_string(),
                Uuid::new_v4().to_string(),
                auth_gen,
                dir.to_string_lossy().as_ref(),
                st,
                now_ms
            ],
        )
        .unwrap();
    }
    for (tid, pid, aid, mid, lid) in [
        (term_a, proc_live, n1_a, mission_a, lease_a),
        (term_b, proc_b, n1_b, mission_b, lease_b),
    ] {
        tx.execute(
            "INSERT INTO terminal_sessions(terminal_id, process_id, owner_agent_id, mission_id, purpose_key, rows, cols, lease_id, input_seq, durable_log_seq, state, control_revision)
             VALUES(?1, ?2, ?3, ?4, 'shell', 24, 80, ?5, 5, 10, 'ready', 1)",
            params![tid.to_string(), pid.to_string(), aid.to_string(), mid.to_string(), lid.to_string()],
        )
        .unwrap();
    }

    tx.execute(
        "INSERT INTO alerts(alert_id, kind, severity, state, blocking, project_id, subject_kind, subject_id, title, summary, allowed_operations_json, revision, created_at_ms, updated_at_ms)
         VALUES('alert-a', 'ops', 'blocking', 'active', 1, ?1, 'mission', ?2, 'Alerte A', 'Blocage test', '[]', 1, ?3, ?3)",
        params![PROJECT_A.to_string(), mission_a.to_string(), now_ms],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO alerts(alert_id, kind, severity, state, blocking, project_id, subject_kind, subject_id, title, summary, allowed_operations_json, revision, created_at_ms, updated_at_ms)
         VALUES('alert-b', 'ops', 'warning', 'active', 0, ?1, 'mission', ?2, 'Alerte B', 'Projet B', '[]', 1, ?3, ?3)",
        params![PROJECT_B.to_string(), mission_b.to_string(), now_ms],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO guided_setup_drafts(draft_id, name, project_id, template_version_id, content_hash, state, revision, created_by_actor, created_at_ms, saved_at_ms)
         VALUES('draft-a1', 'Brouillon A', ?1, 'tmpl:v1', ?2, 'draft', 1, 'actor', ?3, ?3)",
        params![PROJECT_A.to_string(), d1, now_ms],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO guided_setup_drafts(draft_id, name, project_id, template_version_id, content_hash, state, revision, created_by_actor, created_at_ms, saved_at_ms)
         VALUES('draft-a2', 'Brouillon A2', ?1, 'tmpl:v1', ?2, 'draft', 1, 'actor', ?3, ?4)",
        params![PROJECT_A.to_string(), d2, now_ms - 10, now_ms - 10],
    )
    .unwrap();

    tx.commit().unwrap();
    CoreFixtureIds {
        _git_root: git_root,
        repo_dir,
        wt_clean_dir,
        wt_dirty_dir,
        mission_a,
        mission_b,
        run_a,
        sess_a,
        man_a1: manifest_left_a1,
        man_a2: manifest_right_a2,
        man_b1: manifest_other_b1,
        inv_waiting,
        proc_live,
        proc_mismatch,
        proc_b,
        term_a,
        lease_a,
        wt_clean,
        wt_dirty,
        wt_b,
        snap_a1: snapshot_alpha1,
        snap_a2: snapshot_alpha2,
        snap_b1: snapshot_beta1,
        del_op_a,
        del_op_b,
    }
}

#[tokio::test]
async fn core_admin_19_ops_full_ipc_and_scoping() {
    let mut h = DaemonHarness::start("3ba-core").await;
    h.create_projects().await;
    let fx = seed_core_admin_fixtures(&h.db_path());

    // 1. GetClientCapabilities
    let (r, caps): (_, GetClientCapabilitiesResponse) = h
        .query_ok(true, "GetClientCapabilities", None, json!({}))
        .await;
    assert!(r.watermark.is_some());
    assert_eq!(caps.catalog_revision, "R7");
    assert!(caps.supported_operations.len() >= 190);
    let q_bad = with_unknown_field_query(
        &h.build_query("GetClientCapabilities", None, json!({})),
        "NO_ECHO_CAP",
    );
    assert_invalid_no_echo_query(h.admin.query(&q_bad).await, "NO_ECHO_CAP");
    let q_scope = h.build_query(
        "GetClientCapabilities",
        None,
        json!({"scope_kind": "global"}),
    );
    assert_scope_denied(h.scoped.query(&q_scope).await);

    // 2. GetOverview (pagination + scoping)
    let (_, ov_page1): (_, GetOverviewResponse) = h
        .query_ok(true, "GetOverview", None, json!({"page_size": 1}))
        .await;
    assert_eq!(ov_page1.projects_count, 2);
    assert_eq!(ov_page1.guided_setup_drafts.len(), 1);
    assert!(ov_page1.next_cursor.is_some());
    let (_, ov_scoped): (_, GetOverviewResponse) =
        h.query_ok(false, "GetOverview", None, json!({})).await;
    assert_eq!(ov_scoped.projects_count, 1);
    assert!(ov_scoped.alerts.iter().all(|a| a.alert_id != "alert-b"));

    // 3. GetActivitySnapshot
    let (_, act_snap): (_, GetActivitySnapshotResponse) = h
        .query_ok(
            false,
            "GetActivitySnapshot",
            Some(PROJECT_A),
            json!({"mission_id": fx.mission_a, "run_id": fx.run_a, "limit": 10}),
        )
        .await;
    assert_eq!(act_snap.active_runs, 1);
    assert_eq!(act_snap.active_terminals, 1);
    assert_eq!(act_snap.unknown_outcome_actions, 1);
    assert!(
        act_snap
            .recent_events
            .iter()
            .all(|e| e.project_id == Some(PROJECT_A))
    );
    let q_act_b = h.build_query(
        "GetActivitySnapshot",
        None,
        json!({"mission_id": fx.mission_b}),
    );
    assert_scope_denied(h.scoped.query(&q_act_b).await);

    // 4. ListAlerts
    let (_, alerts): (_, ListAlertsResponse) = h
        .query_ok(
            false,
            "ListAlerts",
            None,
            json!({"state": "active", "blocking_only": true}),
        )
        .await;
    assert_eq!(alerts.items.len(), 1);
    assert_eq!(alerts.items[0].alert_id, "alert-a");

    // 5. GetOperation
    let (_, op_a): (_, GetOperationResponse) = h
        .query_ok(
            false,
            "GetOperation",
            Some(PROJECT_A),
            json!({"operation_id": fx.del_op_a}),
        )
        .await;
    assert_eq!(op_a.state, "completed");
    assert_eq!(op_a.project_id, Some(PROJECT_A));
    let q_op_b = h.build_query("GetOperation", None, json!({"operation_id": fx.del_op_b}));
    assert_scope_denied(h.scoped.query(&q_op_b).await);

    // 6. GetProcess
    let (_, proc_proj): (_, ProcessProjection) = h
        .query_ok(
            false,
            "GetProcess",
            Some(PROJECT_A),
            json!({"terminal_id": fx.term_a}),
        )
        .await;
    assert_eq!(proc_proj.process_id, fx.proc_live.to_string());
    assert_eq!(proc_proj.resource_fence, Some(3));
    assert_eq!(proc_proj.next_input_seq, Some(6));
    let q_proc_b = h.build_query(
        "GetProcess",
        None,
        json!({"process_id": fx.proc_b.to_string()}),
    );
    assert_scope_denied(h.scoped.query(&q_proc_b).await);

    // 7. ListProcesses
    let (_, procs_a): (_, ListProcessesResponse) = h
        .query_ok(false, "ListProcesses", None, json!({"state": "live"}))
        .await;
    assert_eq!(procs_a.items.len(), 1);
    assert_eq!(procs_a.items[0].process_id, fx.proc_live.to_string());

    // 8. DiscoverTerminals (+ ScopeDenied cross-mission)
    let (_, terms_a): (_, DiscoverTerminalsResponse) = h
        .query_ok(false, "DiscoverTerminals", None, json!({}))
        .await;
    assert_eq!(terms_a.items.len(), 1);
    assert_eq!(terms_a.items[0].terminal_id, fx.term_a.to_string());
    let q_term_b = h.build_query(
        "DiscoverTerminals",
        None,
        json!({"mission_id": fx.mission_b}),
    );
    assert_scope_denied(h.scoped.query(&q_term_b).await);

    // 9. GetWorktree
    let (_, wt_clean_r): (_, GetWorktreeResponse) = h
        .query_ok(
            false,
            "GetWorktree",
            Some(PROJECT_A),
            json!({"worktree_id": fx.wt_clean.to_string(), "repo_id": "repo-a"}),
        )
        .await;
    assert!(!wt_clean_r.dirty);
    assert!(wt_clean_r.head_oid.is_some());
    let (_, wt_dirty_r): (_, GetWorktreeResponse) = h
        .query_ok(
            true,
            "GetWorktree",
            Some(PROJECT_A),
            json!({"worktree_id": fx.wt_dirty.to_string()}),
        )
        .await;
    assert!(wt_dirty_r.dirty);
    let q_wt_b = h.build_query(
        "GetWorktree",
        None,
        json!({"worktree_id": fx.wt_b.to_string()}),
    );
    assert_scope_denied(h.scoped.query(&q_wt_b).await);

    // 10 & 11. GetWorkspace & ListWorkspaces
    let (_, ws): (_, WorkspaceProjection) = h
        .query_ok(
            false,
            "GetWorkspace",
            None,
            json!({"workspace_id": "ws-clean"}),
        )
        .await;
    assert_eq!(
        ws.worktree_id.as_deref(),
        Some(fx.wt_clean.to_string().as_str())
    );
    let (_, ws_list): (_, ListWorkspacesResponse) =
        h.query_ok(false, "ListWorkspaces", None, json!({})).await;
    assert_eq!(ws_list.items.len(), 1);
    assert_eq!(ws_list.items[0].workspace_id, "ws-clean");

    // 12. GetWorkspaceDiff (git diff + snapshot diff + path safety)
    assert!(fx.repo_dir.exists());
    let (_, diff_git): (_, GetWorkspaceDiffResponse) = h
        .query_ok(
            false,
            "GetWorkspaceDiff",
            Some(PROJECT_A),
            json!({"repo_id": "repo-a", "base_ref": "HEAD~1", "target_ref": "HEAD"}),
        )
        .await;
    assert!(!diff_git.entries.is_empty());
    assert!(diff_git.lines.iter().any(|l| l.contains("updated line")));
    let (_, diff_snaps): (_, GetWorkspaceDiffResponse) = h
        .query_ok(
            false,
            "GetWorkspaceDiff",
            Some(PROJECT_A),
            json!({"base_snapshot_id": fx.snap_a1, "target_snapshot_id": fx.snap_a2}),
        )
        .await;
    assert_eq!(diff_snaps.entries.len(), 1);
    assert_eq!(diff_snaps.entries[0].change_kind, "modified");
    let q_diff_bad_path = h.build_query(
        "GetWorkspaceDiff",
        Some(PROJECT_A),
        json!({"repo_id": "repo-a", "path": "../secret"}),
    );
    assert_invalid_no_echo_query(h.admin.query(&q_diff_bad_path).await, "secret");
    let q_diff_b = h.build_query(
        "GetWorkspaceDiff",
        None,
        json!({"base_snapshot_id": fx.snap_b1, "target_snapshot_id": fx.snap_b1}),
    );
    assert_scope_denied(h.scoped.query(&q_diff_b).await);

    // 13. GetSnapshot
    let (_, snap_proj): (_, SourceSnapshotProjection) = h
        .query_ok(
            false,
            "GetSnapshot",
            Some(PROJECT_A),
            json!({"snapshot_id": fx.snap_a1}),
        )
        .await;
    assert_eq!(snap_proj.snapshot_id, fx.snap_a1);

    // 14. GetContextManifest
    let (_, man_proj): (_, ContextManifestProjection) = h
        .query_ok(
            false,
            "GetContextManifest",
            Some(PROJECT_A),
            json!({"invocation_id": fx.inv_waiting}),
        )
        .await;
    assert_eq!(man_proj.manifest_id, fx.man_a2.to_string());
    assert_eq!(man_proj.availability, "available");
    let q_man_b = h.build_query(
        "GetContextManifest",
        None,
        json!({"manifest_id": fx.man_b1}),
    );
    assert_scope_denied(h.scoped.query(&q_man_b).await);

    // 15. CompareContexts
    let (_, cmp): (_, CompareContextsResponse) = h
        .query_ok(
            false,
            "CompareContexts",
            Some(PROJECT_A),
            json!({"left_manifest_id": fx.man_a1, "right_manifest_id": fx.man_a2}),
        )
        .await;
    assert!(
        cmp.entries
            .iter()
            .any(|e| e.summary.contains("gauche ancêtre de droite"))
    );
    let q_cmp_b = h.build_query(
        "CompareContexts",
        None,
        json!({"left_manifest_id": fx.man_a1, "right_manifest_id": fx.man_b1}),
    );
    assert_scope_denied(h.scoped.query(&q_cmp_b).await);

    // 16. SearchEvents
    let (_, ev_page): (_, SearchEventsResponse) = h
        .query_ok(
            false,
            "SearchEvents",
            None,
            json!({"event_type": "ProjectCreated", "query": "project"}),
        )
        .await;
    assert_eq!(ev_page.items.len(), 1);
    assert_eq!(ev_page.items[0].project_id, Some(PROJECT_A));

    // 17. StopProcess (+ identity_mismatch refusal + idempotent replay + ScopeDenied)
    let cmd_mismatch = h.build_cmd(
        "StopProcess",
        Some(PROJECT_A),
        fx.proc_mismatch.as_uuid(),
        Revision::new(1),
        json!({"process_id": fx.proc_mismatch, "reason": "stop mismatch"}),
    );
    assert!(h.admin.send_command(&cmd_mismatch).await.is_err());

    let cmd_stop_b = h.build_cmd(
        "StopProcess",
        Some(PROJECT_B),
        fx.proc_b.as_uuid(),
        Revision::new(1),
        json!({"process_id": fx.proc_b, "reason": "cross project"}),
    );
    assert_scope_denied(h.scoped.send_command(&cmd_stop_b).await);

    let cmd_stop = h.build_cmd(
        "StopProcess",
        Some(PROJECT_A),
        fx.term_a.as_uuid(),
        Revision::new(1),
        json!({
            "process_id": fx.proc_live,
            "terminal_id": fx.term_a,
            "lease_id": fx.lease_a,
            "fence": 3,
            "reason": "arrêt propre"
        }),
    );
    assert_invalid_no_echo_cmd(
        h.admin
            .send_command(&with_unknown_field_cmd(&cmd_stop, "NO_ECHO_STOP"))
            .await,
        "NO_ECHO_STOP",
    );
    let stop_rcpt = h.admin.send_command(&cmd_stop).await.unwrap();
    assert_eq!(stop_rcpt.state, ReceiptState::Completed);
    let stop_replay = h.replay_admin(&cmd_stop).await;
    assert_eq!(stop_replay.receipt_id, stop_rcpt.receipt_id);

    // 18. RetireWorktree (+ dirty refusal + clean retirement + replay even after dir change)
    let cmd_retire_dirty = h.build_cmd(
        "RetireWorktree",
        Some(PROJECT_A),
        fx.wt_dirty.as_uuid(),
        Revision::new(1),
        json!({
            "worktree_id": fx.wt_dirty.to_string(),
            "path": fx.wt_dirty_dir.to_string_lossy(),
            "reason": "test dirty"
        }),
    );
    match h.admin.send_command(&cmd_retire_dirty).await {
        Err(ClientError::Remote(e)) => {
            assert_eq!(e.reason_code, Some(ReasonCode::DirtyWorktree));
        }
        other => panic!("DirtyWorktree attendu, reçu: {other:?}"),
    }

    let cmd_retire_b = h.build_cmd(
        "RetireWorktree",
        Some(PROJECT_B),
        fx.wt_b.as_uuid(),
        Revision::new(1),
        json!({"worktree_id": fx.wt_b.to_string(), "reason": "cross"}),
    );
    assert_scope_denied(h.scoped.send_command(&cmd_retire_b).await);

    let cmd_retire = h.build_cmd(
        "RetireWorktree",
        Some(PROJECT_A),
        fx.wt_clean.as_uuid(),
        Revision::new(1),
        json!({
            "worktree_id": fx.wt_clean.to_string(),
            "path": fx.wt_clean_dir.to_string_lossy(),
            "reason": "fin tâche",
            "retention_policy": "keep_branch"
        }),
    );
    assert_invalid_no_echo_cmd(
        h.admin
            .send_command(&with_unknown_field_cmd(&cmd_retire, "NO_ECHO_WT"))
            .await,
        "NO_ECHO_WT",
    );
    let ret_rcpt = h.admin.send_command(&cmd_retire).await.unwrap();
    std::fs::write(fx.wt_clean_dir.join("after-retire.txt"), "post").unwrap();
    let ret_replay = h.replay_admin(&cmd_retire).await;
    assert_eq!(ret_replay.receipt_id, ret_rcpt.receipt_id);
    let (_, ws_after): (_, WorkspaceProjection) = h
        .query_ok(
            true,
            "GetWorkspace",
            None,
            json!({"workspace_id": "ws-clean"}),
        )
        .await;
    assert_eq!(
        ws_after.status,
        unleash_protocol::dto::WorkspaceState::Retired
    );

    // 19. RequestContextCompaction (+ replay + ScopeDenied)
    let cmd_compact = h.build_cmd(
        "RequestContextCompaction",
        Some(PROJECT_A),
        fx.sess_a.as_uuid(),
        Revision::new(1),
        json!({
            "session_id": fx.sess_a,
            "manifest_id": fx.man_a2,
            "strategy": "summary",
            "target_token_budget": 4096,
            "reason": "compaction IPC"
        }),
    );
    assert_invalid_no_echo_cmd(
        h.admin
            .send_command(&with_unknown_field_cmd(&cmd_compact, "NO_ECHO_CMP"))
            .await,
        "NO_ECHO_CMP",
    );
    let cmp_rcpt = h.admin.send_command(&cmd_compact).await.unwrap();
    let cmp_replay = h.replay_admin(&cmd_compact).await;
    assert_eq!(cmp_replay.receipt_id, cmp_rcpt.receipt_id);
    let (_, new_head): (_, ContextManifestProjection) = h
        .query_ok(
            true,
            "GetContextManifest",
            Some(PROJECT_A),
            json!({"session_id": fx.sess_a}),
        )
        .await;
    assert_ne!(new_head.manifest_id, fx.man_a2.to_string());
    assert_eq!(
        new_head.parent_manifest_id.as_deref(),
        Some(fx.man_a2.to_string().as_str())
    );

    h.handle.shutdown_graceful("test fini").await.unwrap();
}

struct SecurityFixtureIds {
    act_approval: ActionId,
    approval_digest: Sha256Digest,
    act_unk_rec: ActionId,
    act_unk_disp: ActionId,
    act_b: ActionId,
    ev_avail: EvidenceId,
    ev_purged: EvidenceId,
    inv_wait: InvocationId,
    inv_done: InvocationId,
    inv_b: InvocationId,
    man_a: ManifestId,
    obj_digest: Sha256Digest,
}

fn seed_security_fixtures(db_path: &Path) -> SecurityFixtureIds {
    let mut conn = open_rw_conn(db_path);
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();

    let (auth_gen, daemon_epoch): (String, i64) = tx
        .query_row(
            "SELECT authority_generation, daemon_epoch FROM daemon_state WHERE singleton = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let trigger_ev: String = tx
        .query_row(
            "SELECT event_id FROM events ORDER BY sequence ASC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let now_ms = 1_700_000_100_000_i64;
    let obj_digest = Sha256Digest::from_bytes(b"sec-obj-live");
    let obj_s = obj_digest.as_prefixed_str();
    let purged_s = Sha256Digest::from_bytes(b"sec-obj-purged").as_prefixed_str();
    let approval_digest = Sha256Digest::from_bytes(b"approval-payload-v1");

    tx.execute(
        "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
         VALUES('uid:fixture-sec', 'user', 'actor:fixture-sec', 'active', ?1)",
        [now_ms],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO object_records(object_hash, object_generation, relative_path, byte_length, media_type, state, created_at_ms, project_id)
         VALUES(?1, 1, 'objects/sec-live', 32, 'application/json', 'live', ?2, ?3)",
        params![obj_s, now_ms, PROJECT_A.to_string()],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO object_records(object_hash, object_generation, relative_path, byte_length, media_type, state, created_at_ms, project_id)
         VALUES(?1, 1, 'objects/sec-purged', 32, 'application/json', 'tombstone', ?2, ?3)",
        params![purged_s, now_ms, PROJECT_A.to_string()],
    )
    .unwrap();

    let n1_a = AgentId::from_u128(0x3ba3_0001);
    let n1_b = AgentId::from_u128(0x3ba3_0002);
    for (aid, pid) in [(n1_a, PROJECT_A), (n1_b, PROJECT_B)] {
        tx.execute(
            "INSERT INTO agents(agent_id, level, project_id, state, revision)
             VALUES(?1, 'N+1', ?2, 'active', 1)",
            params![aid.to_string(), pid.to_string()],
        )
        .unwrap();
    }
    let sess_a = SessionId::from_u128(0x3ba3_0010);
    let sess_b = SessionId::from_u128(0x3ba3_0011);
    for (sid, aid) in [(sess_a, n1_a), (sess_b, n1_b)] {
        tx.execute(
            "INSERT INTO sessions(session_id, agent_id, head_manifest_id, revision, state, created_at_ms)
             VALUES(?1, ?2, NULL, 1, 'open', ?3)",
            params![sid.to_string(), aid.to_string(), now_ms],
        )
        .unwrap();
    }
    let man_a = ManifestId::from_u128(0x3ba3_0020);
    let man_b = ManifestId::from_u128(0x3ba3_0021);
    for (mid, sid) in [(man_a, sess_a), (man_b, sess_b)] {
        tx.execute(
            "INSERT INTO context_manifests(manifest_id, session_id, parent_manifest_id, base_session_revision, content_hash, schema_version, created_at_ms)
             VALUES(?1, ?2, NULL, 0, ?3, 1, ?4)",
            params![mid.to_string(), sid.to_string(), obj_s, now_ms],
        )
        .unwrap();
    }
    tx.execute(
        "INSERT INTO effective_bundles(bundle_hash, schema_version, role_version_id, requested_model_profile_version_id, allowed_model_policy_hash, initial_context_manifest_id, scope_id, scope_revision, content_object_hash)
         VALUES(?1, 1, 'role:sec:v1', 'prof:v1', ?1, ?2, ?3, 1, ?1)",
        params![obj_s, man_a.to_string(), PROJECT_A.to_string()],
    )
    .unwrap();

    let inv_wait = InvocationId::from_u128(0x3ba3_0030);
    let inv_done = InvocationId::from_u128(0x3ba3_0031);
    let inv_b = InvocationId::from_u128(0x3ba3_0032);
    for (iid, aid, sid, mid, st) in [
        (inv_wait, n1_a, sess_a, man_a, "waiting_durable"),
        (inv_done, n1_a, sess_a, man_a, "completed"),
        (inv_b, n1_b, sess_b, man_b, "waiting_durable"),
    ] {
        tx.execute(
            "INSERT INTO invocations(invocation_id, agent_id, session_id, trigger_event_id, effective_bundle_hash, context_manifest_id, state, wait_reason, admission_class, revision, created_at_ms)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, 1, ?8)",
            params![iid.to_string(), aid.to_string(), sid.to_string(), trigger_ev, obj_s, mid.to_string(), st, now_ms],
        )
        .unwrap();
    }

    let act_approval = ActionId::from_u128(0x3ba3_0040);
    let act_unk_rec = ActionId::from_u128(0x3ba3_0041);
    let act_unk_disp = ActionId::from_u128(0x3ba3_0042);
    let act_b = ActionId::from_u128(0x3ba3_0043);
    for (aid, pid, st, scope, digest, auth_ref) in [
        (
            act_approval,
            PROJECT_A,
            "approval_required",
            Some("scope:write:ext"),
            approval_digest.as_prefixed_str(),
            None,
        ),
        (
            act_unk_rec,
            PROJECT_A,
            "outcome_unknown",
            None,
            obj_s.clone(),
            Some("auth-rec"),
        ),
        (
            act_unk_disp,
            PROJECT_A,
            "outcome_unknown",
            None,
            obj_s.clone(),
            Some("auth-disp"),
        ),
        (
            act_b,
            PROJECT_B,
            "outcome_unknown",
            None,
            obj_s.clone(),
            Some("auth-b"),
        ),
    ] {
        tx.execute(
            "INSERT INTO actions(action_id, origin_kind, control_principal_id, action_type, payload_hash, authorization_ref, approval_scope, policy_revision, authority_generation, daemon_epoch, fence, state, reconcile_strategy, revision, created_at_ms, project_id, updated_at_ms)
             VALUES(?1, 'control_plane', 'uid:fixture-sec', 'connector_write', ?2, ?3, ?4, 1, ?5, ?6, 1, ?7, 'observe_then_decide', 1, ?8, ?9, ?8)",
            params![aid.to_string(), digest, auth_ref, scope, auth_gen, daemon_epoch, st, now_ms, pid.to_string()],
        )
        .unwrap();
    }

    let ev_avail = EvidenceId::from_u128(0x3ba3_0050);
    let ev_purged = EvidenceId::from_u128(0x3ba3_0051);
    tx.execute(
        "INSERT INTO evidence(evidence_id, kind, action_id, object_hash, producer_id, observed_at_ms, schema_version, availability)
         VALUES(?1, 'observation', ?2, ?3, 'probe', ?4, 1, 'available')",
        params![ev_avail.to_string(), act_unk_rec.to_string(), obj_s, now_ms],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO evidence(evidence_id, kind, action_id, object_hash, producer_id, observed_at_ms, schema_version, availability)
         VALUES(?1, 'observation', ?2, ?3, 'probe', ?4, 1, 'purged')",
        params![ev_purged.to_string(), act_unk_rec.to_string(), purged_s, now_ms],
    )
    .unwrap();

    tx.commit().unwrap();
    SecurityFixtureIds {
        act_approval,
        approval_digest,
        act_unk_rec,
        act_unk_disp,
        act_b,
        ev_avail,
        ev_purged,
        inv_wait,
        inv_done,
        inv_b,
        man_a,
        obj_digest,
    }
}

#[tokio::test]
async fn security_recovery_12_ops_secrets_approvals_reconcile_subjects_and_resume() {
    let mut h = DaemonHarness::start("3ba-sec").await;
    h.create_projects().await;
    let fx = seed_security_fixtures(&h.db_path());

    // 1. BeginSecretImport (rejet secret brut + succès + rejeu + ScopeDenied)
    let import_id = Uuid::from_u128(0x3ba4_0001);
    let bad_raw = h.build_cmd(
        "BeginSecretImport",
        Some(PROJECT_A),
        import_id,
        Revision::INITIAL,
        json!({"namespace": "sk-live-secret-999", "purpose": "api_key", "target_kind": "provider_profile"}),
    );
    assert_invalid_no_echo_cmd(h.admin.send_command(&bad_raw).await, "sk-live-secret-999");

    let cmd_begin = h.build_cmd(
        "BeginSecretImport",
        Some(PROJECT_A),
        import_id,
        Revision::INITIAL,
        json!({
            "namespace": "provider",
            "purpose": "api_key",
            "secret_kind": "bearer_token",
            "target_kind": "provider_profile",
            "target_id": "prof-a",
            "scope_kind": "project",
            "scope_id": PROJECT_A.to_string()
        }),
    );
    let begin_rcpt = h.admin.send_command(&cmd_begin).await.unwrap();
    assert_eq!(
        h.replay_admin(&cmd_begin).await.receipt_id,
        begin_rcpt.receipt_id
    );
    let cmd_begin_b = h.build_cmd(
        "BeginSecretImport",
        Some(PROJECT_B),
        Uuid::from_u128(0x3ba4_0002),
        Revision::INITIAL,
        json!({"namespace": "provider", "purpose": "api_key", "target_kind": "provider_profile"}),
    );
    assert_scope_denied(h.scoped.send_command(&cmd_begin_b).await);

    // 2. SetSecretReference (rejet secret brut + succès opaque + rejeu)
    let sref_uuid = Uuid::from_u128(0x3ba4_0010);
    let bad_set = h.build_cmd(
        "SetSecretReference",
        Some(PROJECT_A),
        sref_uuid,
        Revision::INITIAL,
        json!({
            "opaque_secret_ref": "sk-secret-raw-token",
            "target_kind": "provider_profile",
            "target_id": "prof-a",
            "scope_kind": "project"
        }),
    );
    assert_invalid_no_echo_cmd(h.admin.send_command(&bad_set).await, "sk-secret-raw-token");

    let opaque_marker = "keychain://ovpt/test/prof-a-opaque";
    let cmd_set = h.build_cmd(
        "SetSecretReference",
        Some(PROJECT_A),
        sref_uuid,
        Revision::INITIAL,
        json!({
            "opaque_secret_ref": opaque_marker,
            "target_kind": "provider_profile",
            "target_id": "prof-a",
            "scope_kind": "project",
            "scope_id": PROJECT_A.to_string(),
            "reason": "import via keychain"
        }),
    );
    assert_invalid_no_echo_cmd(
        h.admin
            .send_command(&with_unknown_field_cmd(&cmd_set, "NO_ECHO_SEC"))
            .await,
        "NO_ECHO_SEC",
    );
    let set_rcpt = h.admin.send_command(&cmd_set).await.unwrap();
    assert_eq!(
        h.replay_admin(&cmd_set).await.receipt_id,
        set_rcpt.receipt_id
    );

    // 3. GetSecretReferenceStatus (INV-048: aucune opaque_secret_ref ni secret brut exposé)
    let (resp, status_res): (_, GetSecretReferenceStatusResponse) = h
        .query_ok(
            false,
            "GetSecretReferenceStatus",
            Some(PROJECT_A),
            json!({"secret_ref_id": sref_uuid.to_string()}),
        )
        .await;
    assert_eq!(status_res.items.len(), 1);
    assert_eq!(status_res.items[0].status, SecretReferenceState::Active);
    assert!(!resp.result.to_string().contains(opaque_marker));
    let q_sec_global = h.build_query(
        "GetSecretReferenceStatus",
        None,
        json!({"scope_kind": "user"}),
    );
    assert_scope_denied(h.scoped.query(&q_sec_global).await);

    // 4. RevokeSecretReference (distinction local_revoked vs remote Pending, jamais confirmed)
    let cmd_revoke_sec = h.build_cmd(
        "RevokeSecretReference",
        Some(PROJECT_A),
        sref_uuid,
        Revision::new(1),
        json!({
            "secret_ref_id": sref_uuid.to_string(),
            "revocation": "local_and_remote",
            "reason": "rotation demandée"
        }),
    );
    let rev_sec_rcpt = h.admin.send_command(&cmd_revoke_sec).await.unwrap();
    assert_eq!(
        h.replay_admin(&cmd_revoke_sec).await.receipt_id,
        rev_sec_rcpt.receipt_id
    );
    let (_, after_rev): (_, GetSecretReferenceStatusResponse) = h
        .query_ok(
            false,
            "GetSecretReferenceStatus",
            Some(PROJECT_A),
            json!({"secret_ref_id": sref_uuid.to_string()}),
        )
        .await;
    assert_eq!(
        after_rev.items[0].status,
        SecretReferenceState::RevokedLocal
    );
    assert_eq!(
        after_rev.items[0].remote_revocation_state,
        RemoteRevocationState::Pending
    );

    // 5. ResolveActionApproval (refus digest divergent + succès approve + rejeu + ScopeDenied)
    let bad_approval = h.build_cmd(
        "ResolveActionApproval",
        Some(PROJECT_A),
        fx.act_approval.as_uuid(),
        Revision::new(1),
        json!({
            "action_id": fx.act_approval,
            "approval_scope": "scope:write:ext",
            "payload_digest": Sha256Digest::from_bytes(b"wrong").as_prefixed_str(),
            "decision": "approve",
            "reason": "digest erroné"
        }),
    );
    assert!(h.admin.send_command(&bad_approval).await.is_err());

    let cmd_approve = h.build_cmd(
        "ResolveActionApproval",
        Some(PROJECT_A),
        fx.act_approval.as_uuid(),
        Revision::new(1),
        json!({
            "action_id": fx.act_approval,
            "approval_scope": "scope:write:ext",
            "payload_digest": fx.approval_digest,
            "decision": "approve",
            "reason": "approuvé par opérateur"
        }),
    );
    let app_rcpt = h.admin.send_command(&cmd_approve).await.unwrap();
    assert_eq!(
        h.replay_admin(&cmd_approve).await.receipt_id,
        app_rcpt.receipt_id
    );

    // 6. ReconcileAction (INV-035: observation_unavailable laisse outcome_unknown, confirmed_success exige preuve dispo)
    let cmd_rec_unavail = h.build_cmd(
        "ReconcileAction",
        Some(PROJECT_A),
        fx.act_unk_rec.as_uuid(),
        Revision::new(1),
        json!({
            "action_id": fx.act_unk_rec,
            "outcome": "observation_unavailable",
            "reason": "service distant injoignable"
        }),
    );
    h.admin.send_command(&cmd_rec_unavail).await.unwrap();

    let cmd_rec_no_ev = h.build_cmd(
        "ReconcileAction",
        Some(PROJECT_A),
        fx.act_unk_rec.as_uuid(),
        Revision::new(2),
        json!({
            "action_id": fx.act_unk_rec,
            "outcome": "confirmed_success",
            "observation_evidence_id": fx.ev_purged,
            "reason": "preuve purgée insuffisante"
        }),
    );
    assert!(h.admin.send_command(&cmd_rec_no_ev).await.is_err());

    let cmd_rec_ok = h.build_cmd(
        "ReconcileAction",
        Some(PROJECT_A),
        fx.act_unk_rec.as_uuid(),
        Revision::new(2),
        json!({
            "action_id": fx.act_unk_rec,
            "outcome": "confirmed_success",
            "observation_evidence_id": fx.ev_avail,
            "reason": "confirmé par observation"
        }),
    );
    let rec_rcpt = h.admin.send_command(&cmd_rec_ok).await.unwrap();
    assert_eq!(
        h.replay_admin(&cmd_rec_ok).await.receipt_id,
        rec_rcpt.receipt_id
    );

    // 7. ResolveActionOutcome (INV-035: garde actions.state == 'outcome_unknown')
    let cmd_res_out = h.build_cmd(
        "ResolveActionOutcome",
        Some(PROJECT_A),
        fx.act_unk_disp.as_uuid(),
        Revision::new(1),
        json!({
            "action_id": fx.act_unk_disp,
            "disposition": "acknowledge_unknown",
            "evidence_ids": [fx.ev_avail],
            "reason": "opérateur reconnaît issue incertaine"
        }),
    );
    let res_out_rcpt = h.admin.send_command(&cmd_res_out).await.unwrap();
    assert_eq!(
        h.replay_admin(&cmd_res_out).await.receipt_id,
        res_out_rcpt.receipt_id
    );
    let cmd_res_b = h.build_cmd(
        "ResolveActionOutcome",
        Some(PROJECT_A),
        fx.act_b.as_uuid(),
        Revision::new(1),
        json!({
            "action_id": fx.act_b,
            "disposition": "acknowledge_unknown",
            "reason": "cross project should deny"
        }),
    );
    assert_scope_denied(h.scoped.send_command(&cmd_res_b).await);

    // 8. ResumeRecoveredInvocation (budget_verified=false refusé, completed refusé, waiting_durable -> queued)
    let bad_budget = h.build_cmd(
        "ResumeRecoveredInvocation",
        Some(PROJECT_A),
        fx.inv_wait.as_uuid(),
        Revision::new(1),
        json!({
            "invocation_id": fx.inv_wait,
            "budget_verified": false,
            "reason": "pas de budget"
        }),
    );
    assert!(h.admin.send_command(&bad_budget).await.is_err());

    let bad_done = h.build_cmd(
        "ResumeRecoveredInvocation",
        Some(PROJECT_A),
        fx.inv_done.as_uuid(),
        Revision::new(1),
        json!({"invocation_id": fx.inv_done, "budget_verified": true, "reason": "terminale"}),
    );
    assert!(h.admin.send_command(&bad_done).await.is_err());

    let cmd_resume_inv = h.build_cmd(
        "ResumeRecoveredInvocation",
        Some(PROJECT_A),
        fx.inv_wait.as_uuid(),
        Revision::new(1),
        json!({
            "invocation_id": fx.inv_wait,
            "neutralization_evidence_id": fx.ev_avail,
            "context_manifest_id": fx.man_a,
            "budget_verified": true,
            "reason": "ancien exécuteur neutralisé"
        }),
    );
    let inv_rcpt = h.admin.send_command(&cmd_resume_inv).await.unwrap();
    assert_eq!(
        h.replay_admin(&cmd_resume_inv).await.receipt_id,
        inv_rcpt.receipt_id
    );
    let cmd_inv_b = h.build_cmd(
        "ResumeRecoveredInvocation",
        Some(PROJECT_A),
        fx.inv_b.as_uuid(),
        Revision::new(1),
        json!({"invocation_id": fx.inv_b, "budget_verified": true, "reason": "cross"}),
    );
    assert_scope_denied(h.scoped.send_command(&cmd_inv_b).await);

    // 9, 10, 11. SuspendSubject -> ResumeSubject -> RevokeSubject -> ResumeSubject refusé (SubjectRevoked)
    let subj_agg = Uuid::from_u128(0x3ba4_0099);
    let cmd_susp = h.build_cmd(
        "SuspendSubject",
        Some(PROJECT_A),
        subj_agg,
        Revision::INITIAL,
        json!({
            "subject_kind": "agent",
            "subject_id": "agent-suspect-1",
            "scope_kind": "project",
            "scope_id": PROJECT_A.to_string(),
            "reason": "dérive observée"
        }),
    );
    let susp_rcpt = h.admin.send_command(&cmd_susp).await.unwrap();
    assert_eq!(
        h.replay_admin(&cmd_susp).await.receipt_id,
        susp_rcpt.receipt_id
    );

    let cmd_resume_subject = h.build_cmd(
        "ResumeSubject",
        Some(PROJECT_A),
        subj_agg,
        Revision::new(1),
        json!({
            "subject_kind": "agent",
            "subject_id": "agent-suspect-1",
            "scope_kind": "project",
            "scope_id": PROJECT_A.to_string(),
            "reason": "levée vérifiée"
        }),
    );
    h.admin.send_command(&cmd_resume_subject).await.unwrap();

    let cmd_revoke_subject = h.build_cmd(
        "RevokeSubject",
        Some(PROJECT_A),
        subj_agg,
        Revision::new(2),
        json!({
            "subject_kind": "agent",
            "subject_id": "agent-suspect-1",
            "scope_kind": "project",
            "scope_id": PROJECT_A.to_string(),
            "reason": "révocation permanente"
        }),
    );
    h.admin.send_command(&cmd_revoke_subject).await.unwrap();

    let cmd_res_after_rev = h.build_cmd(
        "ResumeSubject",
        Some(PROJECT_A),
        subj_agg,
        Revision::new(3),
        json!({
            "subject_kind": "agent",
            "subject_id": "agent-suspect-1",
            "scope_kind": "project",
            "scope_id": PROJECT_A.to_string(),
            "reason": "tentative reprise après révocation"
        }),
    );
    match h.admin.send_command(&cmd_res_after_rev).await {
        Err(ClientError::Remote(e)) => {
            assert_eq!(e.reason_code, Some(ReasonCode::SubjectRevoked));
        }
        other => panic!("SubjectRevoked attendu, reçu: {other:?}"),
    }

    // 12. RecordDeclassificationDecision (+ validation valid_until_ms + ScopeDenied cross-project)
    let dec_id = Uuid::from_u128(0x3ba4_0120);
    let bad_declass = h.build_cmd(
        "RecordDeclassificationDecision",
        Some(PROJECT_A),
        dec_id,
        Revision::INITIAL,
        json!({
            "sources": [{"source_ref": "file:secret.txt", "policy_before": "confidential", "policy_after": "project"}],
            "transformation": "redact",
            "destination": "profile:local",
            "content_digest": fx.obj_digest,
            "scope": "session",
            "justification": "sans échéance interdit"
        }),
    );
    assert!(h.admin.send_command(&bad_declass).await.is_err());

    let cross_declass = h.build_cmd(
        "RecordDeclassificationDecision",
        Some(PROJECT_A),
        dec_id,
        Revision::INITIAL,
        json!({
            "sources": [{"source_ref": format!("project:{PROJECT_B}"), "policy_before": "confidential", "policy_after": "project"}],
            "transformation": "redact",
            "destination": "profile:local",
            "content_digest": fx.obj_digest,
            "scope": "session",
            "valid_until_ms": 4_102_444_800_000_i64,
            "justification": "source hors projet"
        }),
    );
    assert_scope_denied(h.scoped.send_command(&cross_declass).await);

    let cmd_declass = h.build_cmd(
        "RecordDeclassificationDecision",
        Some(PROJECT_A),
        dec_id,
        Revision::INITIAL,
        json!({
            "sources": [{"source_ref": format!("project:{PROJECT_A}"), "policy_before": "confidential", "policy_after": "project"}],
            "transformation": "redact_tokens",
            "destination": "profile:ollama-local",
            "content_digest": fx.obj_digest,
            "scope": "session",
            "valid_until_ms": 4_102_444_800_000_i64,
            "justification": "revue humaine explicite"
        }),
    );
    let dec_rcpt = h.admin.send_command(&cmd_declass).await.unwrap();
    assert_eq!(
        h.replay_admin(&cmd_declass).await.receipt_id,
        dec_rcpt.receipt_id
    );
    let (_, dec_manifest): (_, ContextManifestProjection) = h
        .query_ok(
            false,
            "GetContextManifest",
            Some(PROJECT_A),
            json!({"manifest_id": fx.man_a}),
        )
        .await;
    assert_eq!(dec_manifest.declassification_refs.len(), 1);

    // Vérification finale SQLite des invariants de persistance (`outcome_unknown`, `authorized`, `observed_success`, `queued`).
    let conn = Connection::open_with_flags(h.db_path(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let app_st: String = conn
        .query_row(
            "SELECT state FROM actions WHERE action_id = ?1",
            [fx.act_approval.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(app_st, "authorized");
    let rec_st: String = conn
        .query_row(
            "SELECT state FROM actions WHERE action_id = ?1",
            [fx.act_unk_rec.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rec_st, "observed_success");
    let (disp_st, disp_kind): (String, Option<String>) = conn
        .query_row(
            "SELECT state, disposition FROM actions WHERE action_id = ?1",
            [fx.act_unk_disp.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(disp_st, "outcome_unknown");
    assert_eq!(disp_kind.as_deref(), Some("abandon_effect"));
    let inv_st: String = conn
        .query_row(
            "SELECT state FROM invocations WHERE invocation_id = ?1",
            [fx.inv_wait.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(inv_st, "queued");

    h.handle.shutdown_graceful("test fini").await.unwrap();
}

#[tokio::test]
async fn security_recovery_validate_and_restore_backup_ipc() {
    let mut h = DaemonHarness::start("3ba-bkp").await;
    h.create_projects().await;

    let backup_id = BackupId::from_u128(0x3ba5_0001);
    let cmd_bkp = h.build_cmd(
        "RequestBackup",
        None,
        backup_id.as_uuid(),
        Revision::INITIAL,
        json!({}),
    );
    let bkp_rcpt = h.admin.send_command(&cmd_bkp).await.unwrap();
    assert_eq!(bkp_rcpt.state, ReceiptState::Accepted);

    let manifest_digest_str = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let q = h.build_query("GetBackupManifest", None, json!({"backup_id": backup_id}));
            let res = h.admin.query(&q).await.unwrap();
            if res.result["state"] == "completed" {
                break res.result["manifest_digest"].as_str().unwrap().to_owned();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("sauvegarde complétée attendue");
    let manifest_digest: Sha256Digest = manifest_digest_str.parse().unwrap();

    // 13. ValidateBackup (ScopeDenied + wrong digest + path traversal + succès + rejeu)
    let val_scoped = h.build_cmd(
        "ValidateBackup",
        Some(PROJECT_A),
        backup_id.as_uuid(),
        Revision::INITIAL,
        json!({"backup_id": backup_id}),
    );
    assert_scope_denied(h.scoped.send_command(&val_scoped).await);

    let val_bad_digest = h.build_cmd(
        "ValidateBackup",
        None,
        backup_id.as_uuid(),
        Revision::INITIAL,
        json!({
            "backup_id": backup_id,
            "expected_manifest_digest": Sha256Digest::from_bytes(b"bad-digest").as_prefixed_str()
        }),
    );
    assert!(h.admin.send_command(&val_bad_digest).await.is_err());

    let val_traversal = h.build_cmd(
        "ValidateBackup",
        None,
        backup_id.as_uuid(),
        Revision::INITIAL,
        json!({"backup_id": backup_id, "manifest_path": "../../etc/passwd"}),
    );
    assert!(h.admin.send_command(&val_traversal).await.is_err());

    let cmd_validate = h.build_cmd(
        "ValidateBackup",
        None,
        backup_id.as_uuid(),
        Revision::INITIAL,
        json!({
            "backup_id": backup_id,
            "expected_manifest_digest": manifest_digest
        }),
    );
    assert_invalid_no_echo_cmd(
        h.admin
            .send_command(&with_unknown_field_cmd(&cmd_validate, "NO_ECHO_VAL"))
            .await,
        "NO_ECHO_VAL",
    );
    let val_rcpt = h.admin.send_command(&cmd_validate).await.unwrap();
    assert_eq!(val_rcpt.state, ReceiptState::Completed);
    assert_eq!(
        h.replay_admin(&cmd_validate).await.receipt_id,
        val_rcpt.receipt_id
    );

    // 14. RestoreBackup (confirm=false refusé + ScopeDenied + bascule ReadOnlyRecovery + nouvelle lignée + rejeu)
    let rest_scoped = h.build_cmd(
        "RestoreBackup",
        Some(PROJECT_A),
        backup_id.as_uuid(),
        Revision::INITIAL,
        json!({"backup_id": backup_id, "confirm_exclusive_recovery": true}),
    );
    assert_scope_denied(h.scoped.send_command(&rest_scoped).await);

    let rest_unconfirmed = h.build_cmd(
        "RestoreBackup",
        None,
        backup_id.as_uuid(),
        Revision::INITIAL,
        json!({"backup_id": backup_id, "confirm_exclusive_recovery": false}),
    );
    assert_invalid_no_echo_cmd(
        h.admin.send_command(&rest_unconfirmed).await,
        "confirm_exclusive_recovery_unused",
    );

    let cmd_restore = h.build_cmd(
        "RestoreBackup",
        None,
        backup_id.as_uuid(),
        Revision::INITIAL,
        json!({
            "backup_id": backup_id,
            "expected_manifest_digest": manifest_digest,
            "confirm_exclusive_recovery": true,
            "reason": "bascule de reprise testée sur IPC"
        }),
    );
    let restore_rcpt = h.admin.send_command(&cmd_restore).await.unwrap();
    assert_eq!(restore_rcpt.state, ReceiptState::Accepted);

    let replay_restore = h.replay_admin(&cmd_restore).await;
    assert_eq!(replay_restore.receipt_id, restore_rcpt.receipt_id);

    let target_root = h
        .data
        .path()
        .join("restored")
        .join(cmd_restore.command_id.to_string());
    let restored_auth = tokio::task::spawn_blocking(move || {
        let restored_store = UnleashStore::open(StoreConfig::new(target_root)).unwrap();
        let auth = restored_store.active_authority_generation().unwrap();
        restored_store.shutdown().unwrap();
        auth
    })
    .await
    .unwrap();
    assert_ne!(restored_auth, h.auth_gen());

    let q_status = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(h.alloc_id()),
        query_type: "GetDaemonStatus".to_owned(),
        project_id: None,
        payload: Map::new(),
    };
    let status = h.admin.query(&q_status).await.unwrap();
    let mode: DaemonMode = serde_json::from_value(status.result["mode"].clone()).unwrap();
    assert_eq!(mode, DaemonMode::ReadOnlyRecovery);

    h.handle.shutdown_graceful("test fini").await.unwrap();
}
