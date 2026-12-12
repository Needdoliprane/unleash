// SPDX-License-Identifier: Apache-2.0
//! Wave 3B-A : couverture d'intégration IPC complète sur UDS réel des 33 opérations
//! (`core_admin` 19 ops + `security_recovery` 14 ops), avec contrôles de périmètre non-oracle,
//! lignée en premier (`E1`), rejeu idempotent filaire complet (`E2`), champs inconnus refusés
//! sans écho, hygiène secrets (`INV-048`), `INV-035`, CAS & intégrité restauration.
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing,
    reason = "Setup et assertions dans un harnais d'intégration IPC réel sans code produit"
)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::executors::{
    ExecutorRegistration, ExecutorState, RendezvousExecutorController,
};
use unleash_daemon::terminal_host_launcher::TerminalHostLauncher;
use unleash_daemon::{
    AuthVerifierPort, AuthenticatedSession, DaemonConfig, DaemonHandle, DaemonStartOutcome,
    PeerUidAuthVerifier, StoreOverrides, UnleashDaemon,
};
use unleash_domain::{
    ActionId, ActorId, AgentId, AuthorityGeneration, BackupId, CommandId, DaemonMode, EvidenceId,
    GoalId, InvocationId, ManifestId, MissionId, OperationId, ProcessId, ProcessRunUuid, ProjectId,
    RequestId, Revision, RunId, SessionId, Sha256Digest, TerminalId, WorktreeId,
};
use unleash_platform::read_private_file_to_string;
use unleash_process_host::{
    HostBootstrapSpec, OsIsolationBackendProbe, OsProcessInspector, ProcessHostServer,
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
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, EventCausationKind, ProtocolVersion,
    QueryEnvelope, QueryResponse, ReasonCode, ReceiptState, Sensitivity,
};
use unleash_store::{
    AggregateKind, CommandMutation, CommitCommandRequest, EventAppendSpec, StoreConfig,
    UnleashStore, WriteCriticality,
};
use unleash_testkit::{ManualClock, local_test_dir};
use uuid::Uuid;

const PROJECT_A: ProjectId = ProjectId::from_u128(0x3ba0_0001);
const PROJECT_B: ProjectId = ProjectId::from_u128(0x3ba0_0002);
const ENV_BOOTSTRAP: &str = "UNLEASH_WAVE3BA_BOOTSTRAP";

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

/// Lanceur d'hôte terminal autonome s'appuyant sur le binaire sibling `unleash-process-host`
/// s'il est déjà construit, ou sinon sur le driver de test `wave3ba_process_host_driver`.
#[derive(Debug, Clone)]
struct Wave3baHostLauncher {
    spawned_pids: Arc<StdMutex<Vec<u32>>>,
}

impl TerminalHostLauncher for Wave3baHostLauncher {
    fn spawn(&self, executable: &Path, bootstrap: &Path) -> std::io::Result<Child> {
        let child = if executable.is_file() {
            unleash_daemon::terminal_host_launcher::PackagedTerminalHostLauncher
                .spawn(executable, bootstrap)?
        } else {
            let self_exe = std::env::current_exe()?;
            let mut command = Command::new(self_exe);
            command
                .args([
                    "--ignored",
                    "--exact",
                    "wave3ba_process_host_driver",
                    "--nocapture",
                ])
                .env_clear()
                .env(ENV_BOOTSTRAP, bootstrap.as_os_str())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            unleash_process_host::configure_setsid_pre_exec(&mut command);
            command.spawn()?
        };
        if let Ok(mut guard) = self.spawned_pids.lock() {
            guard.push(child.id());
        }
        Ok(child)
    }
}

#[test]
#[ignore = "driver hôte terminal interne exécuté exclusivement par Wave3baHostLauncher"]
fn wave3ba_process_host_driver() {
    let Some(bootstrap_env) = std::env::var_os(ENV_BOOTSTRAP) else {
        return;
    };
    let bootstrap_path = PathBuf::from(bootstrap_env);
    let raw = read_private_file_to_string(&bootstrap_path)
        .unwrap()
        .expect("fichier bootstrap hôte présent");
    let spec = HostBootstrapSpec::decode(raw.as_bytes()).unwrap();
    let probe = OsIsolationBackendProbe::new();
    let server =
        ProcessHostServer::start(&spec, &probe, Box::new(OsProcessInspector), None).unwrap();
    server.serve_until_shutdown().unwrap();
}

struct DaemonHarness {
    rdv: TempDir,
    data: TempDir,
    handle: DaemonHandle,
    admin: UnleashClient,
    scoped: UnleashClient,
    next_id: u128,
    spawned_hosts: Arc<StdMutex<Vec<u32>>>,
}

impl Drop for DaemonHarness {
    fn drop(&mut self) {
        let host_pids = self
            .spawned_hosts
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        for pid in host_pids {
            let pid_text = pid.to_string();
            let Ok(out) = Command::new("ps")
                .args(["-o", "args=", "-p", &pid_text])
                .output()
            else {
                continue;
            };
            let args = String::from_utf8_lossy(&out.stdout);
            if args.contains("t_v1_ipc_3b_a") || args.contains("unleash-process-host") {
                let _ = Command::new("kill")
                    .args(["-KILL", "--", &format!("-{pid}")])
                    .output();
                let _ = Command::new("kill")
                    .args(["-KILL", "--", &pid_text])
                    .output();
                for _ in 0..40 {
                    let Ok(probe) = Command::new("ps")
                        .args(["-o", "stat=", "-p", &pid_text])
                        .output()
                    else {
                        break;
                    };
                    let stat = String::from_utf8_lossy(&probe.stdout);
                    let trimmed = stat.trim();
                    if trimmed.is_empty() || trimmed.starts_with('Z') {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }
}

impl DaemonHarness {
    async fn start_with_seed_res<R, F>(prefix: &str, seed_fn: F) -> (Self, R)
    where
        R: Send + 'static,
        F: FnOnce(&Path) -> R + Send + 'static,
    {
        Self::start_with_seed_and_overrides(prefix, seed_fn, StoreOverrides::default()).await
    }

    async fn start_with_seed_and_overrides<R, F>(
        prefix: &str,
        seed_fn: F,
        store_overrides: StoreOverrides,
    ) -> (Self, R)
    where
        R: Send + 'static,
        F: FnOnce(&Path) -> R + Send + 'static,
    {
        let rdv = local_test_dir(&format!("{prefix}-rdv")).unwrap();
        std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let data = local_test_dir(&format!("{prefix}-data")).unwrap();
        let data_path = data.path().to_path_buf();
        let seeded = tokio::task::spawn_blocking(move || seed_fn(&data_path))
            .await
            .unwrap();
        let h = Self::boot_daemon(rdv, data, store_overrides).await;
        (h, seeded)
    }

    async fn start(prefix: &str) -> Self {
        let rdv = local_test_dir(&format!("{prefix}-rdv")).unwrap();
        std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let data = local_test_dir(&format!("{prefix}-data")).unwrap();
        Self::boot_daemon(rdv, data, StoreOverrides::default()).await
    }

    async fn start_with_paths_and_keyring(
        rdv_path: &Path,
        data_path: &Path,
        provider_keyring: Arc<dyn unleash_platform::KeyringPort>,
    ) -> (DaemonHandle, UnleashClient) {
        let spawned_hosts = Arc::new(StdMutex::new(Vec::new()));
        let cfg = DaemonConfig {
            data_root: Some(data_path.to_path_buf()),
            rendezvous_dir: Some(rdv_path.to_path_buf()),
            auth_verifier: Arc::new(ScopedProjectAVerifier),
            terminal_host_launcher: Arc::new(Wave3baHostLauncher {
                spawned_pids: Arc::clone(&spawned_hosts),
            }),
            provider_keyring,
            ..DaemonConfig::default()
        };
        let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg).await.unwrap() else {
            panic!("daemon attendu démarré");
        };
        let sock = handle.socket_path().to_path_buf();
        let admin =
            UnleashClient::connect(ClientConfig::new(sock, ClientKind::Cli, "wave3ba-admin"))
                .await
                .unwrap();
        (handle, admin)
    }

    async fn boot_daemon(rdv: TempDir, data: TempDir, store_overrides: StoreOverrides) -> Self {
        Self::boot_daemon_with_keyring(
            rdv,
            data,
            store_overrides,
            DaemonConfig::default().provider_keyring,
        )
        .await
    }

    async fn boot_daemon_with_keyring(
        rdv: TempDir,
        data: TempDir,
        store_overrides: StoreOverrides,
        provider_keyring: Arc<dyn unleash_platform::KeyringPort>,
    ) -> Self {
        let spawned_hosts = Arc::new(StdMutex::new(Vec::new()));
        let cfg = DaemonConfig {
            data_root: Some(data.path().to_path_buf()),
            rendezvous_dir: Some(rdv.path().to_path_buf()),
            auth_verifier: Arc::new(ScopedProjectAVerifier),
            terminal_host_launcher: Arc::new(Wave3baHostLauncher {
                spawned_pids: Arc::clone(&spawned_hosts),
            }),
            store_overrides,
            provider_keyring,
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
            rdv,
            data,
            handle,
            admin,
            scoped,
            next_id: 0x3ba1_0000,
            spawned_hosts,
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

    async fn configure_terminal_runtime(&mut self) {
        let cfg_cmd = self.build_cmd(
            "SetSettings",
            None,
            self.auth_gen().as_uuid(),
            Revision::INITIAL,
            json!({
                "scope_kind": "user",
                "scope_id": "default",
                "patch": {
                    "terminal_runtime": {
                        "schema_version": 1,
                        "profiles": [{
                            "profile_id": "terminal-test",
                            "version": 1,
                            "variables": {"LANG": "C", "TERM": "xterm"}
                        }],
                        "max_hosts": 4,
                        "max_processes": 4,
                        "max_ptys": 4,
                        "lease_ttl_ms": 60000
                    }
                }
            }),
        );
        self.admin.send_command(&cfg_cmd).await.unwrap();
    }

    async fn acquire_live_terminal(
        &mut self,
        project_id: ProjectId,
        mission_id: MissionId,
        terminal_id: TerminalId,
        scope_revision: u64,
        purpose_key: &str,
    ) -> ProcessProjection {
        let sleep_bin = if Path::new("/bin/sleep").exists() {
            "/bin/sleep"
        } else {
            "/usr/bin/sleep"
        };
        let cmd = self.build_cmd(
            "AcquireTerminal",
            Some(project_id),
            terminal_id.as_uuid(),
            Revision::INITIAL,
            json!({
                "mission_id": mission_id,
                "invocation_id": null,
                "purpose_key": purpose_key,
                "reuse_policy": "reuse_compatible",
                "scope_id": project_id.to_string(),
                "scope_revision": scope_revision,
                "worktree_id": null,
                "cwd": ".",
                "program": sleep_bin,
                "arguments": ["20"],
                "environment_profile_id": "terminal-test",
                "pty": {"rows": 24, "cols": 80},
                "readiness": {"kind": "process_started", "timeout_ms": 10000}
            }),
        );
        let rcpt = self.admin.send_command(&cmd).await.unwrap();
        assert_eq!(rcpt.state, ReceiptState::Accepted);

        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let q = self.build_query(
                "GetProcess",
                Some(project_id),
                json!({"terminal_id": terminal_id}),
            );
            if let Ok(resp) = self.admin.query(&q).await {
                let proc_proj: ProcessProjection = serde_json::from_value(resp.result).unwrap();
                if proc_proj.state == "live"
                    && proc_proj.lease_id.is_some()
                    && proc_proj.resource_fence.is_some()
                {
                    return proc_proj;
                }
            }
            assert!(
                Instant::now() < deadline,
                "terminal {terminal_id} attendu actif (live)"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

fn create_projects_in_store(store: &UnleashStore) {
    let authority = store.active_authority_generation().unwrap();
    let actor = ActorId::new(format!("uid:{}", store.config().owner_uid)).unwrap();
    for (idx, (pid, name)) in [(PROJECT_A, "Projet A"), (PROJECT_B, "Projet B")]
        .into_iter()
        .enumerate()
    {
        let cid_u128 = 0x3ba0_f000 + u128::try_from(idx).unwrap() + 1;
        let mut ev_payload = Map::new();
        ev_payload.insert(String::from("name"), Value::String(name.to_owned()));
        ev_payload.insert(String::from("weight"), Value::from(1));
        store
            .commit_command(CommitCommandRequest {
                actor_id: actor.clone(),
                envelope: CommandEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(cid_u128),
                    command_id: CommandId::from_u128(cid_u128),
                    authority_generation: authority,
                    actor_ref: None,
                    project_id: Some(pid),
                    aggregate_id: pid.as_uuid(),
                    expected_revision: Revision::INITIAL,
                    command_type: "CreateProject".to_owned(),
                    payload: Map::new(),
                },
                target_aggregate: AggregateKind::Project,
                operation_id: None,
                receipt_state: ReceiptState::Completed,
                result_ref: None,
                retention_days_override: None,
                fence_assertion: None,
                mutation: CommandMutation::CreateProject {
                    project_id: pid,
                    name: name.to_owned(),
                    weight: 1,
                },
                events: vec![EventAppendSpec {
                    event_type: String::from("ProjectCreated"),
                    aggregate_type: AggregateKind::Project,
                    aggregate_id: pid.as_uuid(),
                    aggregate_revision: Revision::new(1),
                    project_id: Some(pid),
                    correlation_id: pid.as_uuid(),
                    causation_kind: EventCausationKind::Command,
                    causation_id: None,
                    payload: ev_payload,
                    sensitivity: Sensitivity::Project,
                    outbox_destinations: Vec::new(),
                }],
                capacity_reservations: Vec::new(),
                budget_reservations: Vec::new(),
            })
            .unwrap();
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

fn assert_not_found_or_hidden<T: std::fmt::Debug>(res: Result<T, ClientError>) {
    match res {
        Err(ClientError::Remote(e)) => {
            assert_eq!(e.code, ErrorCode::NotFoundOrHidden);
        }
        other => panic!("NotFoundOrHidden attendu (non-oracle E3), reçu: {other:?}"),
    }
}

fn assert_stale_authority<T: std::fmt::Debug>(res: Result<T, ClientError>) {
    match res {
        Err(ClientError::Remote(e)) => {
            assert_eq!(e.code, ErrorCode::StaleFence);
            assert_eq!(e.reason_code, Some(ReasonCode::StaleAuthorityGeneration));
        }
        other => panic!("StaleFence/StaleAuthorityGeneration attendu (E1), reçu: {other:?}"),
    }
}

fn assert_idempotency_conflict<T: std::fmt::Debug>(res: Result<T, ClientError>) {
    match res {
        Err(ClientError::Remote(e)) => {
            assert_eq!(e.code, ErrorCode::IdempotencyConflict);
        }
        other => panic!("IdempotencyConflict attendu (E2), reçu: {other:?}"),
    }
}

// T-F001-005: inspect receipts and durable effects from concurrent clients.
#[tokio::test]
async fn concurrent_clients_replay_or_reject_the_same_command_id() {
    let mut h = DaemonHarness::start("3ba-parallel-receipt").await;
    let mut second_client = UnleashClient::connect(ClientConfig::new(
        h.handle.socket_path().to_path_buf(),
        ClientKind::Gui,
        "3ba-parallel-receipt-second",
    ))
    .await
    .unwrap();
    let first = h.build_cmd(
        "CreateProject",
        Some(PROJECT_A),
        PROJECT_A.as_uuid(),
        Revision::INITIAL,
        json!({"name": "Same command", "weight": 1}),
    );
    let same_payload = CommandEnvelope {
        request_id: RequestId::from_u128(h.alloc_id()),
        ..first.clone()
    };
    let (a, b) = tokio::join!(
        h.admin.send_command(&first),
        second_client.send_command(&same_payload)
    );
    assert_eq!(a.unwrap(), b.unwrap());

    let other_project = ProjectId::from_u128(0x3ba0_0003);
    let left = h.build_cmd(
        "CreateProject",
        Some(PROJECT_B),
        PROJECT_B.as_uuid(),
        Revision::INITIAL,
        json!({"name": "Concurrent left", "weight": 1}),
    );
    let mut right = h.build_cmd(
        "CreateProject",
        Some(other_project),
        other_project.as_uuid(),
        Revision::INITIAL,
        json!({"name": "Concurrent right", "weight": 1}),
    );
    right.command_id = left.command_id;
    let (a, b) = tokio::join!(
        h.admin.send_command(&left),
        second_client.send_command(&right)
    );
    let (winner, loser, conflict) = match (a, b) {
        (Ok(receipt), Err(error)) => {
            assert_eq!(receipt.aggregate_id, left.aggregate_id);
            (left, right, error)
        }
        (Err(error), Ok(receipt)) => {
            assert_eq!(receipt.aggregate_id, right.aggregate_id);
            (right, left, error)
        }
        other => panic!("un reçu et un conflit attendus: {other:?}"),
    };
    assert_idempotency_conflict::<CommandReceipt>(Err(conflict));

    let db_path = h.db_path();
    h.handle
        .shutdown_graceful("parallel receipt test")
        .await
        .unwrap();
    let ro = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    for (command, expected) in [(first, 1), (winner, 1), (loser, 0)] {
        let project_id = command.aggregate_id.to_string();
        let (projects, receipts, events): (i64, i64, i64) = ro
            .query_row(
                "SELECT
                   (SELECT count(*) FROM projects WHERE project_id = ?1),
                   (SELECT count(*) FROM command_receipts
                     WHERE aggregate_id = ?1 AND state = 'completed' AND command_id = ?2),
                   (SELECT count(*) FROM events WHERE aggregate_id = ?1 AND event_type = 'ProjectCreated')",
                params![project_id, command.command_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!((projects, receipts, events), (expected, expected, expected));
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
    wt_b_dir: PathBuf,
    mission_a: MissionId,
    mission_b: MissionId,
    assigned_a: AgentId,
    superseded_a: AgentId,
    assigned_b: AgentId,
    run_a: RunId,
    sess_a: SessionId,
    man_a1: ManifestId,
    man_a2: ManifestId,
    man_b1: ManifestId,
    inv_waiting: InvocationId,
    proc_mismatch: ProcessId,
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

    // Commit volumineux pour tester truncated = true sur dépassement de 512 KiB (M3)
    let large_body = "x".repeat(600 * 1024);
    std::fs::write(repo_dir.join("large_diff.txt"), format!("{large_body}\n")).unwrap();
    run_git(&repo_dir, &["add", "large_diff.txt"]);
    run_git(&repo_dir, &["commit", "-m", "add large file"]);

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

fn seed_core_admin_fixtures_offline(data_root: &Path) -> CoreFixtureIds {
    let (git_root, repo_dir, wt_clean_dir, wt_dirty_dir, wt_b_dir) =
        setup_git_repo_and_worktrees("wave3ba-git");
    let store = UnleashStore::open(StoreConfig::new(data_root)).unwrap();
    store.initialize_daemon_principals().unwrap();
    create_projects_in_store(&store);

    let daemon = store.daemon_state().unwrap();
    let auth_gen = daemon.authority_generation.to_string();
    let daemon_epoch = i64::try_from(daemon.daemon_epoch.as_u64()).unwrap();

    let n2_a = AgentId::from_u128(0x3ba2_0001);
    let n1_a = AgentId::from_u128(0x3ba2_0002);
    let n1_b = AgentId::from_u128(0x3ba2_0003);
    let del_op_a = OperationId::from_u128(0x3ba2_0010);
    let del_op_b = OperationId::from_u128(0x3ba2_0011);
    let sess_a = SessionId::from_u128(0x3ba2_0020);
    let sess_b = SessionId::from_u128(0x3ba2_0021);
    let manifest_left_a1 = ManifestId::from_u128(0x3ba2_0030);
    let manifest_right_a2 = ManifestId::from_u128(0x3ba2_0031);
    let manifest_other_b1 = ManifestId::from_u128(0x3ba2_0032);
    let goal_a = GoalId::from_u128(0x3ba2_0040);
    let goal_b = GoalId::from_u128(0x3ba2_0041);
    let mission_a = MissionId::from_u128(0x3ba2_0042);
    let mission_b = MissionId::from_u128(0x3ba2_0043);
    let run_a = RunId::from_u128(0x3ba2_0050);
    let inv_waiting = InvocationId::from_u128(0x3ba2_0060);
    let wt_clean = WorktreeId::from_u128(0x3ba2_0070);
    let wt_dirty = WorktreeId::from_u128(0x3ba2_0071);
    let wt_b = WorktreeId::from_u128(0x3ba2_0072);
    let snapshot_alpha1 = "snap-a1".to_owned();
    let snapshot_alpha2 = "snap-a2".to_owned();
    let snapshot_beta1 = "snap-b1".to_owned();
    let act_mismatch = ActionId::from_u128(0x3ba2_0081);
    let act_unk = ActionId::from_u128(0x3ba2_0083);
    let proc_mismatch = ProcessId::from_u128(0x3ba2_00a1);

    let repo_dir_c = repo_dir.clone();
    let wt_clean_c = wt_clean_dir.clone();
    let wt_dirty_c = wt_dirty_dir.clone();
    let wt_b_c = wt_b_dir.clone();
    let alpha_snap1 = snapshot_alpha1.clone();
    let alpha_snap2 = snapshot_alpha2.clone();
    let beta_snap1 = snapshot_beta1.clone();
    let owner_principal = format!("uid:{}", store.config().owner_uid);

    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let now_ms = now.as_i64();
            let trigger_event_id: String = tx.query_row(
                "SELECT event_id FROM events ORDER BY sequence ASC LIMIT 1",
                [],
                |r| r.get(0),
            )?;
            let d1 = Sha256Digest::from_bytes(b"obj-live-1").as_prefixed_str();
            let d2 = Sha256Digest::from_bytes(b"obj-live-2").as_prefixed_str();
            let d3 = Sha256Digest::from_bytes(b"obj-del-a").as_prefixed_str();
            let d4 = Sha256Digest::from_bytes(b"obj-del-b").as_prefixed_str();

            let principal_id = owner_principal.as_str();

            for (aid, lvl, parent, pid) in [
                (n2_a, "N+2", None, PROJECT_A),
                (n1_a, "N+1", Some(n2_a), PROJECT_A),
                (n1_b, "N+1", None, PROJECT_B),
            ] {
                tx.execute(
                    "INSERT INTO agents(agent_id, level, organization_parent_id, created_by_agent_id, project_id, state, revision)
                     VALUES(?1, ?2, ?3, ?3, ?4, 'active', 1)",
                    params![aid.to_string(), lvl, parent.map(|a| a.to_string()), pid.to_string()],
                )?;
            }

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
                )?;
            }
            for (op_id, hash, rel, rsn) in [
                (del_op_a, &d3, "objects/del-a", "purge objet A"),
                (del_op_b, &d4, "objects/del-b", "purge objet B"),
            ] {
                tx.execute(
                    "INSERT INTO object_deletions(delete_operation_id, object_hash, object_generation, relative_path, reason, decision_receipt_id, state, created_at_ms, completed_at_ms)
                     VALUES(?1, ?2, 1, ?3, ?4, NULL, 'completed', ?5, ?5)",
                    params![op_id.to_string(), hash, rel, rsn, now_ms],
                )?;
            }

            for (sid, aid) in [(sess_a, n1_a), (sess_b, n1_b)] {
                tx.execute(
                    "INSERT INTO sessions(session_id, agent_id, head_manifest_id, revision, state, created_at_ms)
                     VALUES(?1, ?2, NULL, 1, 'open', ?3)",
                    params![sid.to_string(), aid.to_string(), now_ms],
                )?;
            }

            for (mid, sid, parent, rev, hash) in [
                (manifest_left_a1, sess_a, None, 0, &d1),
                (manifest_right_a2, sess_a, Some(manifest_left_a1), 1, &d2),
                (manifest_other_b1, sess_b, None, 0, &d1),
            ] {
                tx.execute(
                    "INSERT INTO context_manifests(manifest_id, session_id, parent_manifest_id, base_session_revision, content_hash, schema_version, created_at_ms)
                     VALUES(?1, ?2, ?3, ?4, ?5, 1, ?6)",
                    params![mid.to_string(), sid.to_string(), parent.map(|m| m.to_string()), rev, hash, now_ms],
                )?;
            }
            tx.execute(
                "UPDATE sessions SET head_manifest_id = ?1 WHERE session_id = ?2",
                params![manifest_right_a2.to_string(), sess_a.to_string()],
            )?;
            tx.execute(
                "UPDATE sessions SET head_manifest_id = ?1 WHERE session_id = ?2",
                params![manifest_other_b1.to_string(), sess_b.to_string()],
            )?;

            tx.execute(
                "INSERT INTO workflow_versions(workflow_version_id, schema_version, visibility, content_hash, created_at_ms, publication_project_id)
                 VALUES('wfv-core-1', 1, 'published', ?1, ?2, ?3)",
                params![d1, now_ms, PROJECT_A.to_string()],
            )?;
            tx.execute(
                "INSERT INTO effective_bundles(bundle_hash, schema_version, role_version_id, workflow_version_id, requested_model_profile_version_id, allowed_model_policy_hash, initial_context_manifest_id, scope_id, scope_revision, content_object_hash)
                 VALUES(?1, 1, 'role:dev:v1', 'wfv-core-1', 'prof:v1', ?1, ?2, ?3, 1, ?1)",
                params![d1, manifest_left_a1.to_string(), PROJECT_A.to_string()],
            )?;

            for (gid, pid) in [(goal_a, PROJECT_A), (goal_b, PROJECT_B)] {
                tx.execute(
                    "INSERT INTO goals(goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, owner_epoch, completion_policy, state, definition_ref, revision, created_at_ms)
                     VALUES(?1, ?2, 'user', ?3, NULL, 0, 'human', 'active', 'goal:v1', 1, ?4)",
                    params![gid.to_string(), pid.to_string(), principal_id, now_ms],
                )?;
            }
            for (mid, gid, pid, leader) in [
                (mission_a, goal_a, PROJECT_A, n1_a),
                (mission_b, goal_b, PROJECT_B, n1_b),
            ] {
                tx.execute(
                    "INSERT INTO missions(mission_id, goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, completion_policy, leader_agent_id, worktree_id, state, revision)
                     VALUES(?1, ?2, ?3, 'user', ?4, NULL, 'human', ?5, NULL, 'active', 1)",
                    params![mid.to_string(), gid.to_string(), pid.to_string(), principal_id, leader.to_string()],
                )?;
            }

            for (assignment_id, mission_id, agent_id, project_id, state) in [
                (0x3ba2_0044, mission_a, n1_a, PROJECT_A, "active"),
                (0x3ba2_0045, mission_a, n2_a, PROJECT_A, "superseded"),
                (0x3ba2_0046, mission_b, n1_b, PROJECT_B, "active"),
            ] {
                tx.execute(
                    "INSERT INTO mission_assignments(assignment_id, mission_id, agent_id, role_version_id,
                        scope_id, scope_revision, assignment_epoch, state, revision)
                     VALUES(?1, ?2, ?3, 'role:dev:v1', ?4, 1, 1, ?5, 1)",
                    params![
                        Uuid::from_u128(assignment_id).to_string(),
                        mission_id.to_string(),
                        agent_id.to_string(),
                        project_id.to_string(),
                        state,
                    ],
                )?;
            }

            tx.execute(
                "INSERT INTO workflow_runs(run_id, mission_id, workflow_version_id, selection_reason, effective_bundle_hash, state, revision, started_at_ms)
                 VALUES(?1, ?2, 'wfv-core-1', 'fixture', ?3, 'running', 1, ?4)",
                params![run_a.to_string(), mission_a.to_string(), d1, now_ms],
            )?;
            tx.execute(
                "INSERT INTO tasks(task_id, mission_id, run_id, step_id, contract_version_id, scope_id, scope_revision, state, revision)
                 VALUES('task-a', ?1, ?2, NULL, 'contract:v1', ?3, 1, 'running', 1)",
                params![mission_a.to_string(), run_a.to_string(), PROJECT_A.to_string()],
            )?;

            tx.execute(
                "INSERT INTO invocations(invocation_id, agent_id, session_id, trigger_event_id, task_id, run_id, effective_bundle_hash, context_manifest_id, state, wait_reason, admission_class, revision, created_at_ms)
                 VALUES(?1, ?2, ?3, ?4, 'task-a', ?5, ?6, ?7, 'waiting_durable', 'timer', NULL, 1, ?8)",
                params![inv_waiting.to_string(), n1_a.to_string(), sess_a.to_string(), trigger_event_id, run_a.to_string(), d1, manifest_right_a2.to_string(), now_ms],
            )?;

            for (wtid, pid, rid, path, st) in [
                (wt_clean, PROJECT_A, "repo-a", &wt_clean_c, "active"),
                (wt_dirty, PROJECT_A, "repo-a", &wt_dirty_c, "active"),
                (wt_b, PROJECT_B, "repo-b", &wt_b_c, "active"),
            ] {
                tx.execute(
                    "INSERT INTO worktrees(worktree_id, project_id, repo_id, canonical_path, state, revision, created_at_ms)
                     VALUES(?1, ?2, ?3, ?4, ?5, 1, ?6)",
                    params![wtid.to_string(), pid.to_string(), rid, path.to_string_lossy().as_ref(), st, now_ms],
                )?;
            }

            for (sid, pid, digest, rev) in [
                (&alpha_snap1, PROJECT_A, &d1, 1),
                (&alpha_snap2, PROJECT_A, &d2, 2),
                (&beta_snap1, PROJECT_B, &d1, 1),
            ] {
                tx.execute(
                    "INSERT INTO source_snapshots(snapshot_id, project_id, source_kind, source_ref, content_digest, generation, consistency, manifest_object_hash, policy_revision, revision, observed_at_ms, state)
                     VALUES(?1, ?2, 'git_snapshot', 'refs/heads/main', ?3, ?4, 'git_tree_coherent', ?3, 1, 1, ?5, 'live')",
                    params![sid, pid.to_string(), digest, rev, now_ms],
                )?;
            }

            tx.execute(
                "INSERT INTO workspaces(workspace_id, project_id, kind, worktree_id, root_path, active_snapshot_id, state, revision, created_at_ms, updated_at_ms)
                 VALUES('ws-clean', ?1, 'git_worktree', ?2, ?3, ?4, 'active', 1, ?5, ?5)",
                params![PROJECT_A.to_string(), wt_clean.to_string(), wt_clean_c.to_string_lossy().as_ref(), alpha_snap1, now_ms],
            )?;
            tx.execute(
                "INSERT INTO workspaces(workspace_id, project_id, kind, worktree_id, root_path, active_snapshot_id, state, revision, created_at_ms, updated_at_ms)
                 VALUES('ws-b', ?1, 'git_worktree', ?2, ?3, ?4, 'active', 1, ?5, ?5)",
                params![PROJECT_B.to_string(), wt_b.to_string(), wt_b_c.to_string_lossy().as_ref(), beta_snap1, now_ms],
            )?;

            // Actions et processus non-live (identity_mismatch + outcome_unknown) préservés au boot
            for (aid, pid, st, auth_ref) in [
                (act_mismatch, PROJECT_A, "authorized", Some("auth-mis")),
                (act_unk, PROJECT_A, "outcome_unknown", Some("auth-unk")),
            ] {
                tx.execute(
                    "INSERT INTO actions(action_id, origin_kind, control_principal_id, run_id, action_type, payload_hash, authorization_ref, policy_revision, authority_generation, daemon_epoch, fence, state, reconcile_strategy, revision, created_at_ms, project_id, updated_at_ms)
                     VALUES(?1, 'control_plane', ?2, ?3, 'terminal_spawn', ?4, ?5, 1, ?6, ?7, 1, ?8, 'observe_then_decide', 1, ?9, ?10, ?9)",
                    params![
                        aid.to_string(),
                        principal_id,
                        run_a.to_string(),
                        d1,
                        auth_ref,
                        auth_gen,
                        daemon_epoch,
                        st,
                        now_ms,
                        pid.to_string()
                    ],
                )?;
            }
            tx.execute(
                "INSERT INTO processes(process_id, action_id, process_run_uuid, authority_generation, host_id, pid, pgid, identity_backend, owner_uid, cwd_ref, worktree_id, state, last_observed_at_ms)
                 VALUES(?1, ?2, ?3, ?4, NULL, NULL, NULL, 'procfs', 1000, ?5, NULL, 'identity_mismatch', ?6)",
                params![
                    proc_mismatch.to_string(),
                    act_mismatch.to_string(),
                    Uuid::new_v4().to_string(),
                    auth_gen,
                    wt_clean_c.to_string_lossy().as_ref(),
                    now_ms
                ],
            )?;

            tx.execute(
                "INSERT INTO alerts(alert_id, kind, severity, state, blocking, project_id, subject_kind, subject_id, title, summary, allowed_operations_json, revision, created_at_ms, updated_at_ms)
                 VALUES('alert-a', 'ops', 'blocking', 'active', 1, ?1, 'mission', ?2, 'Alerte A', 'Blocage test', '[]', 1, ?3, ?3)",
                params![PROJECT_A.to_string(), mission_a.to_string(), now_ms],
            )?;
            tx.execute(
                "INSERT INTO alerts(alert_id, kind, severity, state, blocking, project_id, subject_kind, subject_id, title, summary, allowed_operations_json, revision, created_at_ms, updated_at_ms)
                 VALUES('alert-b', 'ops', 'warning', 'active', 0, ?1, 'mission', ?2, 'Alerte B', 'Projet B', '[]', 1, ?3, ?3)",
                params![PROJECT_B.to_string(), mission_b.to_string(), now_ms],
            )?;
            tx.execute(
                "INSERT INTO guided_setup_drafts(draft_id, name, project_id, template_version_id, content_hash, state, revision, created_by_actor, created_at_ms, saved_at_ms)
                 VALUES('draft-a1', 'Brouillon A', ?1, 'tmpl:v1', ?2, 'draft', 1, 'actor', ?3, ?3)",
                params![PROJECT_A.to_string(), d1, now_ms],
            )?;
            tx.execute(
                "INSERT INTO guided_setup_drafts(draft_id, name, project_id, template_version_id, content_hash, state, revision, created_by_actor, created_at_ms, saved_at_ms)
                 VALUES('draft-a2', 'Brouillon A2', ?1, 'tmpl:v1', ?2, 'draft', 1, 'actor', ?3, ?4)",
                params![PROJECT_A.to_string(), d2, now_ms - 10, now_ms - 10],
            )?;
            let _ = repo_dir_c;
            Ok(())
        })
        .unwrap();
    store.shutdown().unwrap();

    CoreFixtureIds {
        _git_root: git_root,
        repo_dir,
        wt_clean_dir,
        wt_dirty_dir,
        wt_b_dir,
        mission_a,
        mission_b,
        assigned_a: n1_a,
        superseded_a: n2_a,
        assigned_b: n1_b,
        run_a,
        sess_a,
        man_a1: manifest_left_a1,
        man_a2: manifest_right_a2,
        man_b1: manifest_other_b1,
        inv_waiting,
        proc_mismatch,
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
    let (mut h, fx) =
        DaemonHarness::start_with_seed_res("3ba-core", seed_core_admin_fixtures_offline).await;

    // Renseigner primary_root_path & repositories_json via ReviseProject IPC (révision -> 2)
    let canon_repo = fx.repo_dir.canonicalize().unwrap();
    let canon_wt_b = fx.wt_b_dir.canonicalize().unwrap();
    for (pid, name, root_p, repos) in [
        (
            PROJECT_A,
            "Projet A",
            canon_repo.to_string_lossy().to_string(),
            json!([{"repo_id": "repo-a", "root_path": canon_repo.to_string_lossy(), "default_branch": "main"}]),
        ),
        (
            PROJECT_B,
            "Projet B",
            canon_wt_b.to_string_lossy().to_string(),
            json!([]),
        ),
    ] {
        let rev = h.build_cmd(
            "ReviseProject",
            Some(pid),
            pid.as_uuid(),
            Revision::new(1),
            json!({
                "name": name,
                "description": "fixture core_admin",
                "weight": 1,
                "primary_root_path": root_p,
                "sources": [],
                "repositories": repos,
                "settings_json": {}
            }),
        );
        h.admin.send_command(&rev).await.unwrap();
    }

    h.configure_terminal_runtime().await;
    let term_a = TerminalId::from_u128(0x3ba2_0092);
    let term_b = TerminalId::from_u128(0x3ba2_0093);
    let alpha_proc_proj = h
        .acquire_live_terminal(PROJECT_A, fx.mission_a, term_a, 2, "shell-a")
        .await;
    let beta_proc_proj = h
        .acquire_live_terminal(PROJECT_B, fx.mission_b, term_b, 2, "shell-b")
        .await;
    let proc_live: ProcessId = alpha_proc_proj.process_id.parse().unwrap();
    let proc_b: ProcessId = beta_proc_proj.process_id.parse().unwrap();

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

    // 2. GetOverview (pagination + scoping, single snapshot M1)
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

    // 3. GetActivitySnapshot (non-oracle NotFoundOrHidden sur mission étrangère)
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
    let (_, act_b): (_, GetActivitySnapshotResponse) = h
        .query_ok(
            false,
            "GetActivitySnapshot",
            None,
            json!({"mission_id": fx.mission_b}),
        )
        .await;
    assert_eq!(act_b.active_runs, 0);
    assert_eq!(act_b.active_terminals, 0);
    assert_eq!(act_b.unknown_outcome_actions, 0);
    assert!(act_b.recent_events.is_empty());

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
    assert_not_found_or_hidden(h.scoped.query(&q_op_b).await);

    // 6. GetProcess (par terminal_id ET par process_run_uuid)
    let (_, proc_proj): (_, ProcessProjection) = h
        .query_ok(
            false,
            "GetProcess",
            Some(PROJECT_A),
            json!({"terminal_id": term_a}),
        )
        .await;
    assert_eq!(proc_proj.process_id, proc_live.to_string());
    assert!(proc_proj.resource_fence.is_some());
    assert!(proc_proj.pid.is_some());
    let (_, proc_by_run): (_, ProcessProjection) = h
        .query_ok(
            false,
            "GetProcess",
            Some(PROJECT_A),
            json!({"process_run_uuid": proc_proj.process_run_uuid}),
        )
        .await;
    assert_eq!(proc_by_run.process_id, proc_live.to_string());
    let q_proc_b = h.build_query(
        "GetProcess",
        None,
        json!({"process_id": proc_b.to_string()}),
    );
    assert_not_found_or_hidden(h.scoped.query(&q_proc_b).await);

    // 7. ListProcesses
    let (_, procs_a): (_, ListProcessesResponse) = h
        .query_ok(false, "ListProcesses", None, json!({"state": "live"}))
        .await;
    assert_eq!(procs_a.items.len(), 1);
    assert_eq!(procs_a.items[0].process_id, proc_live.to_string());

    // 8. DiscoverTerminals (+ NotFoundOrHidden cross-mission)
    let (_, discovered_terms): (_, DiscoverTerminalsResponse) = h
        .query_ok(false, "DiscoverTerminals", None, json!({}))
        .await;
    assert_eq!(discovered_terms.items.len(), 1);
    assert_eq!(discovered_terms.items[0].terminal_id, term_a.to_string());
    let (_, discovered_b): (_, DiscoverTerminalsResponse) = h
        .query_ok(
            false,
            "DiscoverTerminals",
            None,
            json!({"mission_id": fx.mission_b}),
        )
        .await;
    assert!(discovered_b.items.is_empty());
    assert!(discovered_b.next_cursor.is_none());

    let (_, by_agent): (_, DiscoverTerminalsResponse) = h
        .query_ok(
            false,
            "DiscoverTerminals",
            Some(PROJECT_A),
            json!({"agent_id": fx.assigned_a, "page_size": 1}),
        )
        .await;
    assert_eq!(by_agent.items.len(), 1);
    assert_eq!(by_agent.items[0].terminal_id, term_a.to_string());
    assert!(by_agent.items[0].owner_agent_id.is_none());
    assert!(by_agent.next_cursor.is_none());
    for agent_id in [
        fx.superseded_a,
        fx.assigned_b,
        AgentId::from_u128(0x3ba2_ffff),
    ] {
        let (_, unrelated): (_, DiscoverTerminalsResponse) = h
            .query_ok(
                false,
                "DiscoverTerminals",
                None,
                json!({"agent_id": agent_id}),
            )
            .await;
        assert!(unrelated.items.is_empty());
        assert!(unrelated.next_cursor.is_none());
    }
    let (_, admin_b): (_, DiscoverTerminalsResponse) = h
        .query_ok(
            true,
            "DiscoverTerminals",
            Some(PROJECT_B),
            json!({"agent_id": fx.assigned_b}),
        )
        .await;
    assert_eq!(admin_b.items.len(), 1);
    assert_eq!(admin_b.items[0].terminal_id, term_b.to_string());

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
    assert_not_found_or_hidden(h.scoped.query(&q_wt_b).await);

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

    // 12. GetWorkspaceDiff (git diff + >512 KiB truncated M3 + snapshot diff + path safety + non-oracle)
    let (_, diff_git): (_, GetWorkspaceDiffResponse) = h
        .query_ok(
            false,
            "GetWorkspaceDiff",
            Some(PROJECT_A),
            json!({"repo_id": "repo-a", "base_ref": "HEAD~2", "target_ref": "HEAD~1"}),
        )
        .await;
    assert!(!diff_git.entries.is_empty());
    assert!(diff_git.lines.iter().any(|l| l.contains("updated line")));

    let (_, diff_large): (_, GetWorkspaceDiffResponse) = h
        .query_ok(
            false,
            "GetWorkspaceDiff",
            Some(PROJECT_A),
            json!({"repo_id": "repo-a", "base_ref": "HEAD~1", "target_ref": "HEAD", "page_size": 200}),
        )
        .await;
    assert!(
        diff_large.truncated,
        "diff > 512 KiB doit marquer truncated=true (M3)"
    );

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
    assert_not_found_or_hidden(h.scoped.query(&q_diff_b).await);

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
    assert_not_found_or_hidden(h.scoped.query(&q_man_b).await);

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
    assert_not_found_or_hidden(h.scoped.query(&q_cmp_b).await);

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

    // 17. StopProcess (+ empty target refusal + identity_mismatch refusal + host réel + process_run_uuid seul + idempotent replay + E2 conflict)
    let cmd_empty_stop = h.build_cmd(
        "StopProcess",
        Some(PROJECT_A),
        Uuid::nil(),
        Revision::new(1),
        json!({"reason": "aucune cible"}),
    );
    assert_invalid_no_echo_cmd(h.admin.send_command(&cmd_empty_stop).await, "NO_MARKER");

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
        proc_b.as_uuid(),
        Revision::new(beta_proc_proj.revision),
        json!({"process_id": proc_b, "reason": "cross project"}),
    );
    assert_scope_denied(h.scoped.send_command(&cmd_stop_b).await);

    let cmd_stop = h.build_cmd(
        "StopProcess",
        Some(PROJECT_A),
        term_a.as_uuid(),
        Revision::new(proc_proj.revision),
        json!({
            "process_id": proc_live,
            "terminal_id": term_a,
            "lease_id": proc_proj.lease_id,
            "fence": proc_proj.resource_fence,
            "grace_timeout_ms": 1000,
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
    // E2 : muter grace_timeout_ms sur rejeu du même command_id doit renvoyer IdempotencyConflict
    let mut stop_mutated = cmd_stop.clone();
    stop_mutated.request_id = RequestId::from_u128(h.alloc_id());
    stop_mutated
        .payload
        .insert("grace_timeout_ms".to_owned(), json!(0));
    assert_idempotency_conflict(h.admin.send_command(&stop_mutated).await);

    // E7 : StopProcess ciblé uniquement par process_run_uuid (avec process_id=None, terminal_id=None)
    let term_a_run = TerminalId::from_u128(0x3ba2_0094);
    let proc_run_target = h
        .acquire_live_terminal(PROJECT_A, fx.mission_a, term_a_run, 2, "shell-run-uuid")
        .await;
    let run_uuid_parsed: ProcessRunUuid = proc_run_target.process_run_uuid.parse().unwrap();
    let cmd_stop_by_run = h.build_cmd(
        "StopProcess",
        Some(PROJECT_A),
        run_uuid_parsed.as_uuid(),
        Revision::new(proc_run_target.revision),
        json!({
            "process_run_uuid": run_uuid_parsed,
            "grace_timeout_ms": 0,
            "reason": "arrêt par process_run_uuid seul"
        }),
    );
    let run_stop_rcpt = h.admin.send_command(&cmd_stop_by_run).await.unwrap();
    assert_eq!(
        run_stop_rcpt.aggregate_id.to_string(),
        proc_run_target.process_id
    );

    // Vérifier qu'une erreur RPC process-host journalise et crée une alerte visible (E7)
    let term_a_broken = TerminalId::from_u128(0x3ba2_0095);
    let proc_broken = h
        .acquire_live_terminal(
            PROJECT_A,
            fx.mission_a,
            term_a_broken,
            2,
            "shell-broken-host",
        )
        .await;
    if let Some(ref host_id) = proc_broken.host_id {
        let sock_path = h
            .data
            .path()
            .join("process-hosts")
            .join(host_id)
            .join("host.sock");
        let _ = std::fs::remove_file(sock_path);
    }
    let cmd_stop_broken = h.build_cmd(
        "StopProcess",
        Some(PROJECT_A),
        term_a_broken.as_uuid(),
        Revision::new(proc_broken.revision),
        json!({
            "terminal_id": term_a_broken,
            "grace_timeout_ms": 0,
            "reason": "test alerte rpc host absent"
        }),
    );
    h.admin.send_command(&cmd_stop_broken).await.unwrap();
    let (_, alerts_after_host_err): (_, ListAlertsResponse) = h
        .query_ok(
            true,
            "ListAlerts",
            Some(PROJECT_A),
            json!({"state": "active"}),
        )
        .await;
    assert!(
        alerts_after_host_err
            .items
            .iter()
            .any(|a| a.alert_id == format!("stop-process-host-signal:{}", proc_broken.process_id)),
        "alerte attendue en cas d'échec RPC process-host (E7)"
    );

    // Stopper term_b proprement avant fin du test
    let cmd_stop_b_ok = h.build_cmd(
        "StopProcess",
        Some(PROJECT_B),
        term_b.as_uuid(),
        Revision::new(beta_proc_proj.revision),
        json!({"terminal_id": term_b, "grace_timeout_ms": 0, "reason": "cleanup"}),
    );
    h.admin.send_command(&cmd_stop_b_ok).await.unwrap();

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
    assert!(
        !fx.wt_clean_dir.exists(),
        "RetireWorktree doit supprimer physiquement le répertoire du worktree propre (GIT-03)"
    );
    std::fs::create_dir_all(&fx.wt_clean_dir).unwrap();
    std::fs::write(fx.wt_clean_dir.join("after-retire.txt"), "post").unwrap();
    let ret_replay = h.replay_admin(&cmd_retire).await;
    assert_eq!(ret_replay.receipt_id, ret_rcpt.receipt_id);
    // E2 : muter path sur rejeu doit renvoyer IdempotencyConflict
    let mut ret_mut = cmd_retire.clone();
    ret_mut.request_id = RequestId::from_u128(h.alloc_id());
    ret_mut
        .payload
        .insert("path".to_owned(), json!("/tmp/mutated-path"));
    assert_idempotency_conflict(h.admin.send_command(&ret_mut).await);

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

    // 19. RequestContextCompaction (+ prévalidation CAS avant écriture B2 + succès + replay + E2)
    let cmd_cmp_bad_rev = h.build_cmd(
        "RequestContextCompaction",
        Some(PROJECT_A),
        fx.sess_a.as_uuid(),
        Revision::new(99),
        json!({
            "session_id": fx.sess_a,
            "manifest_id": fx.man_a2,
            "strategy": "summary",
            "reason": "mauvaise révision"
        }),
    );
    assert!(h.admin.send_command(&cmd_cmp_bad_rev).await.is_err());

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
    // E2 : muter target_token_budget sur rejeu doit renvoyer IdempotencyConflict
    let mut cmp_mut = cmd_compact.clone();
    cmp_mut.request_id = RequestId::from_u128(h.alloc_id());
    cmp_mut
        .payload
        .insert("target_token_budget".to_owned(), json!(8192));
    assert_idempotency_conflict(h.admin.send_command(&cmp_mut).await);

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

    let db_path = h.db_path();
    h.handle.shutdown_graceful("test fini").await.unwrap();

    // Vérifier B2 en lecture seule : aucun objet CAS orphelin créé pour cmd_cmp_bad_rev
    let ro = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let live_objs: i64 = ro
        .query_row(
            "SELECT COUNT(*) FROM object_references WHERE owner_kind = 'context_manifest' AND state = 'live'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        live_objs, 1,
        "seule la compaction réussie doit laisser une référence CAS live (B2)"
    );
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
    agent_b: AgentId,
    man_a: ManifestId,
    obj_digest: Sha256Digest,
    purged_digest_alpha: Sha256Digest,
    purged_digest_beta: Sha256Digest,
}

fn seed_security_fixtures_offline(data_root: &Path) -> SecurityFixtureIds {
    let store = UnleashStore::open(StoreConfig::new(data_root)).unwrap();
    store.initialize_daemon_principals().unwrap();
    create_projects_in_store(&store);

    let daemon = store.daemon_state().unwrap();
    let auth_gen = daemon.authority_generation.to_string();
    let daemon_epoch = i64::try_from(daemon.daemon_epoch.as_u64()).unwrap();

    let obj_digest = Sha256Digest::from_bytes(b"sec-obj-live");
    let purged_digest_alpha = Sha256Digest::from_bytes(b"sec-obj-purged");
    let purged_digest_beta = Sha256Digest::from_bytes(b"sec-obj-b-purged");
    let approval_digest = Sha256Digest::from_bytes(b"approval-payload-v1");
    let n1_a = AgentId::from_u128(0x3ba3_0001);
    let n1_b = AgentId::from_u128(0x3ba3_0002);
    let sess_a = SessionId::from_u128(0x3ba3_0010);
    let sess_b = SessionId::from_u128(0x3ba3_0011);
    let man_a = ManifestId::from_u128(0x3ba3_0020);
    let man_b = ManifestId::from_u128(0x3ba3_0021);
    let inv_wait = InvocationId::from_u128(0x3ba3_0030);
    let inv_done = InvocationId::from_u128(0x3ba3_0031);
    let inv_b = InvocationId::from_u128(0x3ba3_0032);
    let act_approval = ActionId::from_u128(0x3ba3_0040);
    let act_unk_rec = ActionId::from_u128(0x3ba3_0041);
    let act_unk_disp = ActionId::from_u128(0x3ba3_0042);
    let act_b = ActionId::from_u128(0x3ba3_0043);
    let ev_avail = EvidenceId::from_u128(0x3ba3_0050);
    let ev_purged = EvidenceId::from_u128(0x3ba3_0051);

    let obj_s = obj_digest.as_prefixed_str();
    let purged_s = purged_digest_alpha.as_prefixed_str();
    let purged_b_s = purged_digest_beta.as_prefixed_str();
    let approval_dig_s = approval_digest.as_prefixed_str();
    let auth_gen_seed = auth_gen.clone();

    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let now_ms = now.as_i64();
            let trigger_ev: String = tx.query_row(
                "SELECT event_id FROM events ORDER BY sequence ASC LIMIT 1",
                [],
                |r| r.get(0),
            )?;

            tx.execute(
                "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                 VALUES('uid:fixture-sec', 'user', 'actor:fixture-sec', 'active', ?1)",
                [now_ms],
            )?;
            tx.execute(
                "INSERT INTO object_records(object_hash, object_generation, relative_path, byte_length, media_type, state, created_at_ms, project_id)
                 VALUES(?1, 1, 'objects/sec-live', 32, 'application/json', 'live', ?2, ?3)",
                params![obj_s, now_ms, PROJECT_A.to_string()],
            )?;
            tx.execute(
                "INSERT INTO object_records(object_hash, object_generation, relative_path, byte_length, media_type, state, created_at_ms, project_id)
                 VALUES(?1, 1, 'objects/sec-purged', 32, 'application/json', 'tombstone', ?2, ?3)",
                params![purged_s, now_ms, PROJECT_A.to_string()],
            )?;
            tx.execute(
                "INSERT INTO object_records(object_hash, object_generation, relative_path, byte_length, media_type, state, created_at_ms, project_id)
                 VALUES(?1, 1, 'objects/sec-b-purged', 32, 'application/json', 'tombstone', ?2, ?3)",
                params![purged_b_s, now_ms, PROJECT_B.to_string()],
            )?;
            let proj_b_str = PROJECT_B.to_string();
            for (idx, (pref, pid, skind, sow)) in [
                ("ollama-local:v1", "ollama-local", "user", "default"),
                (
                    "prof-b-only:v1",
                    "prof-b-only",
                    "project",
                    proj_b_str.as_str(),
                ),
            ]
            .into_iter()
            .enumerate()
            {
                let off = u128::try_from(idx).unwrap();
                let seed_rcpt = Uuid::from_u128(0x3ba3_f100 + off).to_string();
                let seed_cmd = Uuid::from_u128(0x3ba3_f200 + off).to_string();
                tx.execute(
                    "INSERT INTO command_receipts
                     (actor_id, command_id, authority_generation, receipt_id, request_id,
                      command_type, command_digest, aggregate_id, state, response_state,
                      response_json, response_retained_until_ms, first_event_seq, last_event_seq,
                      committed_at_ms)
                     VALUES('actor:fixture-sec', ?1, ?2, ?3, ?1, 'SetProviderProfile', ?4,
                            ?5, 'completed', 'full', '{}', ?6, NULL, NULL, ?7)",
                    params![
                        seed_cmd,
                        auth_gen_seed,
                        seed_rcpt,
                        obj_s,
                        pref,
                        now_ms + 86_400_000,
                        now_ms
                    ],
                )?;
                tx.execute(
                    "INSERT INTO provider_profiles
                     (profile_version_ref, provider_id, locality, pricing_version, source_kind,
                      created_at_ms, profile_id, profile_version, config_object_hash, config_digest,
                      config_json, preparation_digest, scope_kind, scope_owner_key, principal_id,
                      actor_id, receipt_id)
                     VALUES(?1, 'ollama', 'local_only', 'v1', 'user_declared', ?2, ?3, 1, ?4, ?4,
                            '{}', ?4, ?5, ?6, 'uid:fixture-sec', 'actor:fixture-sec', ?7)",
                    params![pref, now_ms, pid, obj_s, skind, sow, seed_rcpt],
                )?;
            }

            for (aid, pid) in [(n1_a, PROJECT_A), (n1_b, PROJECT_B)] {
                tx.execute(
                    "INSERT INTO agents(agent_id, level, organization_parent_id, created_by_agent_id, project_id, state, revision)
                     VALUES(?1, 'N+1', NULL, NULL, ?2, 'active', 1)",
                    params![aid.to_string(), pid.to_string()],
                )?;
            }
            for (sid, aid) in [(sess_a, n1_a), (sess_b, n1_b)] {
                tx.execute(
                    "INSERT INTO sessions(session_id, agent_id, head_manifest_id, revision, state, created_at_ms)
                     VALUES(?1, ?2, NULL, 1, 'open', ?3)",
                    params![sid.to_string(), aid.to_string(), now_ms],
                )?;
            }
            for (mid, sid) in [(man_a, sess_a), (man_b, sess_b)] {
                tx.execute(
                    "INSERT INTO context_manifests(manifest_id, session_id, parent_manifest_id, base_session_revision, content_hash, schema_version, created_at_ms)
                     VALUES(?1, ?2, NULL, 0, ?3, 1, ?4)",
                    params![mid.to_string(), sid.to_string(), obj_s, now_ms],
                )?;
            }
            tx.execute(
                "INSERT INTO workflow_versions(workflow_version_id, schema_version, visibility, content_hash, created_at_ms, publication_project_id)
                 VALUES('wfv-sec-1', 1, 'published', ?1, ?2, ?3)",
                params![obj_s, now_ms, PROJECT_A.to_string()],
            )?;
            tx.execute(
                "INSERT INTO effective_bundles(bundle_hash, schema_version, role_version_id, workflow_version_id, requested_model_profile_version_id, allowed_model_policy_hash, initial_context_manifest_id, scope_id, scope_revision, content_object_hash)
                 VALUES(?1, 1, 'role:sec:v1', 'wfv-sec-1', 'prof:sec', ?1, ?2, ?3, 1, ?1)",
                params![obj_s, man_a.to_string(), PROJECT_A.to_string()],
            )?;

            for (iid, aid, sid, mid, st, wr) in [
                (inv_wait, n1_a, sess_a, man_a, "waiting_durable", Some("timer")),
                (inv_done, n1_a, sess_a, man_a, "completed", None),
                (inv_b, n1_b, sess_b, man_b, "waiting_durable", Some("timer")),
            ] {
                tx.execute(
                    "INSERT INTO invocations(invocation_id, agent_id, session_id, trigger_event_id, effective_bundle_hash, context_manifest_id, state, wait_reason, admission_class, revision, created_at_ms)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, 1, ?9)",
                    params![iid.to_string(), aid.to_string(), sid.to_string(), trigger_ev, obj_s, mid.to_string(), st, wr, now_ms],
                )?;
            }

            for (aid, pid, st, scope, digest, auth_ref) in [
                (
                    act_approval,
                    PROJECT_A,
                    "approval_required",
                    Some("scope:write:ext"),
                    approval_dig_s,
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
                )?;
            }

            tx.execute(
                "INSERT INTO evidence(evidence_id, kind, action_id, object_hash, producer_id, observed_at_ms, schema_version, availability)
                 VALUES(?1, 'observation', ?2, ?3, 'probe', ?4, 1, 'available')",
                params![ev_avail.to_string(), act_unk_rec.to_string(), obj_s, now_ms],
            )?;
            tx.execute(
                "INSERT INTO evidence(evidence_id, kind, action_id, object_hash, producer_id, observed_at_ms, schema_version, availability)
                 VALUES(?1, 'observation', ?2, ?3, 'probe', ?4, 1, 'purged')",
                params![ev_purged.to_string(), act_unk_rec.to_string(), purged_s, now_ms],
            )?;
            Ok(())
        })
        .unwrap();
    store.shutdown().unwrap();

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
        agent_b: n1_b,
        man_a,
        obj_digest,
        purged_digest_alpha,
        purged_digest_beta,
    }
}

#[tokio::test]
async fn security_recovery_12_ops_secrets_approvals_reconcile_subjects_and_resume() {
    let (mut h, fx) =
        DaemonHarness::start_with_seed_res("3ba-sec", seed_security_fixtures_offline).await;

    // 1. BeginSecretImport (rejet secrets bruts étendus M4 + succès + rejeu + ScopeDenied)
    let import_id = Uuid::from_u128(0x3ba4_0001);
    for raw_secret in [
        "sk-live-secret-999",
        "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
        "glpat-abcdef123456",
        "ya29.a0AfH6SM_token",
    ] {
        let bad_raw = h.build_cmd(
            "BeginSecretImport",
            Some(PROJECT_A),
            import_id,
            Revision::INITIAL,
            json!({"namespace": raw_secret, "purpose": "api_key", "target_kind": "provider_profile"}),
        );
        assert_invalid_no_echo_cmd(h.admin.send_command(&bad_raw).await, raw_secret);
    }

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

    // 2. SetSecretReference (rejet secrets bruts M4 + succès opaque + interdiction écrasement global E3 + rejeu)
    let sref_uuid = Uuid::from_u128(0x3ba4_0010);
    for raw_tok in [
        "sk-secret-raw-token",
        "Bearer live-token-value",
        "-----BEGIN PRIVATE KEY-----",
    ] {
        let bad_set = h.build_cmd(
            "SetSecretReference",
            Some(PROJECT_A),
            sref_uuid,
            Revision::INITIAL,
            json!({
                "opaque_secret_ref": raw_tok,
                "target_kind": "provider_profile",
                "target_id": "prof-a",
                "scope_kind": "project"
            }),
        );
        assert_invalid_no_echo_cmd(h.admin.send_command(&bad_set).await, raw_tok);
    }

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
    // CDX-UNL-031 : la session BeginSecretImport associée est durablement clôturée en 'completed'.
    {
        let ro = Connection::open_with_flags(h.db_path(), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("open db ro for secret_import_sessions");
        let (import_state, linked_ref): (String, Option<String>) = ro
            .query_row(
                "SELECT state, secret_ref_id FROM secret_import_sessions WHERE import_session_id = ?1",
                [import_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("secret_import_sessions row");
        assert_eq!(import_state, "completed");
        assert_eq!(linked_ref.as_deref(), Some(sref_uuid.to_string().as_str()));
    }

    let cmd_overwrite_global = h.build_cmd(
        "SetSecretReference",
        None,
        sref_uuid,
        Revision::new(1),
        json!({
            "opaque_secret_ref": "keychain://ovpt/test/global-override",
            "target_kind": "provider_profile",
            "target_id": "prof-a",
            "scope_kind": "user",
            "scope_id": "default",
            "reason": "tentative ecrasement global"
        }),
    );
    assert_invalid_no_echo_cmd(h.admin.send_command(&cmd_overwrite_global).await, "NO_MARK");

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

    // 5. ResolveActionApproval (refus digest divergent + succès approve + rejeu)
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

    // 6. ReconcileAction (INV-035 + E5: refuse Sha256Digest littéral hors table evidence, refuse purgée, exige preuve dispo en base)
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

    let cmd_rec_fake_digest = h.build_cmd(
        "ReconcileAction",
        Some(PROJECT_A),
        fx.act_unk_rec.as_uuid(),
        Revision::new(2),
        json!({
            "action_id": fx.act_unk_rec,
            "outcome": "confirmed_success",
            "evidence_ref": Sha256Digest::from_bytes(b"digest-sans-preuve").as_prefixed_str(),
            "reason": "digest littéral inexistant dans evidence"
        }),
    );
    assert!(h.admin.send_command(&cmd_rec_fake_digest).await.is_err());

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

    // 7. ResolveActionOutcome (INV-035 + E5: refuse "preuve-manuelle" sans preuve en base, non-oracle E3)
    let cmd_res_fake_manual = h.build_cmd(
        "ResolveActionOutcome",
        Some(PROJECT_A),
        fx.act_unk_disp.as_uuid(),
        Revision::new(1),
        json!({
            "action_id": fx.act_unk_disp,
            "disposition": "external_effect_confirmed_by_evidence",
            "evidence_ref": "preuve-manuelle",
            "reason": "chaine arbitraire sans preuve DB"
        }),
    );
    assert!(h.admin.send_command(&cmd_res_fake_manual).await.is_err());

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
            "reason": "cross project hidden"
        }),
    );
    assert_not_found_or_hidden(h.scoped.send_command(&cmd_res_b).await);

    // 8. ResumeRecoveredInvocation (budget_verified=false refusé, completed refusé, waiting_durable -> queued + non-oracle E3)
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
    assert_not_found_or_hidden(h.scoped.send_command(&cmd_inv_b).await);

    // 9, 10, 11. SuspendSubject -> ResumeSubject -> RevokeSubject -> ResumeSubject refusé (SubjectRevoked) + propriété projet E3
    let cmd_susp_foreign = h.build_cmd(
        "SuspendSubject",
        Some(PROJECT_A),
        Uuid::from_u128(0x3ba4_0098),
        Revision::INITIAL,
        json!({
            "subject_kind": "agent",
            "subject_id": fx.agent_b.to_string(),
            "scope_kind": "project",
            "scope_id": PROJECT_A.to_string(),
            "reason": "agent appartenant à B"
        }),
    );
    assert_not_found_or_hidden(h.admin.send_command(&cmd_susp_foreign).await);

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

    // 12. RecordDeclassificationDecision (+ validation valid_until_ms + ScopeDenied cross-project + GetContextManifest declassification_refs)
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
            "destination": "profile:ollama-local",
            "content_digest": fx.obj_digest,
            "scope": "session",
            "valid_until_ms": 4_102_444_800_000_i64,
            "justification": "source hors projet"
        }),
    );
    assert_scope_denied(h.scoped.send_command(&cross_declass).await);

    // B3 : objet purgé d'un autre projet doit renvoyer NotFoundOrHidden (jamais EvidenceUnavailable)
    let cross_purged_digest = h.build_cmd(
        "RecordDeclassificationDecision",
        Some(PROJECT_A),
        dec_id,
        Revision::INITIAL,
        json!({
            "sources": [{"source_ref": format!("project:{PROJECT_A}"), "policy_before": "confidential", "policy_after": "project"}],
            "transformation": "redact",
            "destination": "profile:ollama-local",
            "content_digest": fx.purged_digest_beta,
            "scope": "session",
            "valid_until_ms": 4_102_444_800_000_i64,
            "justification": "oracle CAS cross-projet interdit sur content_digest"
        }),
    );
    assert_not_found_or_hidden(h.scoped.send_command(&cross_purged_digest).await);
    assert_not_found_or_hidden(h.admin.send_command(&cross_purged_digest).await);

    for prefix in ["artifact", "object"] {
        let cross_purged_src = h.build_cmd(
            "RecordDeclassificationDecision",
            Some(PROJECT_A),
            dec_id,
            Revision::INITIAL,
            json!({
                "sources": [{"source_ref": format!("{prefix}:{}", fx.purged_digest_beta.as_prefixed_str()), "policy_before": "confidential", "policy_after": "project"}],
                "transformation": "redact",
                "destination": "profile:ollama-local",
                "content_digest": fx.obj_digest,
                "scope": "session",
                "valid_until_ms": 4_102_444_800_000_i64,
                "justification": "oracle CAS cross-projet interdit sur artifact/object"
            }),
        );
        assert_not_found_or_hidden(h.scoped.send_command(&cross_purged_src).await);
        assert_not_found_or_hidden(h.admin.send_command(&cross_purged_src).await);
    }

    // B3 : objet purgé du même projet A doit renvoyer EvidenceUnavailable (non masqué)
    let same_proj_purged = h.build_cmd(
        "RecordDeclassificationDecision",
        Some(PROJECT_A),
        dec_id,
        Revision::INITIAL,
        json!({
            "sources": [{"source_ref": format!("artifact:{}", fx.purged_digest_alpha.as_prefixed_str()), "policy_before": "confidential", "policy_after": "project"}],
            "transformation": "redact",
            "destination": "profile:ollama-local",
            "content_digest": fx.obj_digest,
            "scope": "session",
            "valid_until_ms": 4_102_444_800_000_i64,
            "justification": "objet purgé du même projet indisponible"
        }),
    );
    match h.admin.send_command(&same_proj_purged).await {
        Err(ClientError::Remote(e)) => {
            assert_eq!(e.code, ErrorCode::ContractViolation);
            assert_eq!(e.reason_code, Some(ReasonCode::EvidenceUnavailable));
        }
        other => panic!("EvidenceUnavailable attendu sur même projet, reçu: {other:?}"),
    }

    // B3 : profil projet B depuis projet A doit renvoyer NotFoundOrHidden
    let cross_profile = h.build_cmd(
        "RecordDeclassificationDecision",
        Some(PROJECT_A),
        dec_id,
        Revision::INITIAL,
        json!({
            "sources": [{"source_ref": format!("project:{PROJECT_A}"), "policy_before": "confidential", "policy_after": "project"}],
            "transformation": "redact",
            "destination": "profile:prof-b-only",
            "content_digest": fx.obj_digest,
            "scope": "session",
            "valid_until_ms": 4_102_444_800_000_i64,
            "justification": "profil autre projet interdit"
        }),
    );
    assert_not_found_or_hidden(h.scoped.send_command(&cross_profile).await);

    // B3 : préfixes inconnus doivent renvoyer InvalidArgument (jamais Global par défaut)
    let unknown_prefix_src = h.build_cmd(
        "RecordDeclassificationDecision",
        Some(PROJECT_A),
        dec_id,
        Revision::INITIAL,
        json!({
            "sources": [{"source_ref": "rogue:arbitrary", "policy_before": "confidential", "policy_after": "project"}],
            "transformation": "redact",
            "destination": "profile:ollama-local",
            "content_digest": fx.obj_digest,
            "scope": "session",
            "valid_until_ms": 4_102_444_800_000_i64,
            "justification": "préfixe source inconnu refusé"
        }),
    );
    match h.admin.send_command(&unknown_prefix_src).await {
        Err(ClientError::Remote(e)) => assert_eq!(e.code, ErrorCode::InvalidArgument),
        other => panic!("InvalidArgument attendu sur préfixe source inconnu, reçu: {other:?}"),
    }
    let unknown_prefix_dest = h.build_cmd(
        "RecordDeclassificationDecision",
        Some(PROJECT_A),
        dec_id,
        Revision::INITIAL,
        json!({
            "sources": [{"source_ref": format!("project:{PROJECT_A}"), "policy_before": "confidential", "policy_after": "project"}],
            "transformation": "redact",
            "destination": "webhook:external-untracked",
            "content_digest": fx.obj_digest,
            "scope": "session",
            "valid_until_ms": 4_102_444_800_000_i64,
            "justification": "préfixe destination inconnu refusé"
        }),
    );
    match h.admin.send_command(&unknown_prefix_dest).await {
        Err(ClientError::Remote(e)) => assert_eq!(e.code, ErrorCode::InvalidArgument),
        other => panic!("InvalidArgument attendu sur préfixe dest inconnu, reçu: {other:?}"),
    }

    // B3 : expected_revision != Revision::INITIAL doit renvoyer RevisionConflict
    let bad_rev_declass = h.build_cmd(
        "RecordDeclassificationDecision",
        Some(PROJECT_A),
        dec_id,
        Revision::new(2),
        json!({
            "sources": [{"source_ref": format!("project:{PROJECT_A}"), "policy_before": "confidential", "policy_after": "project"}],
            "transformation": "redact",
            "destination": "profile:ollama-local",
            "content_digest": fx.obj_digest,
            "scope": "session",
            "valid_until_ms": 4_102_444_800_000_i64,
            "justification": "révision initiale requise"
        }),
    );
    match h.admin.send_command(&bad_rev_declass).await {
        Err(ClientError::Remote(e)) => assert_eq!(e.code, ErrorCode::RevisionConflict),
        other => panic!("RevisionConflict attendu sur expected_revision != 0, reçu: {other:?}"),
    }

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

    let db_path = h.db_path();
    h.handle.shutdown_graceful("test fini").await.unwrap();

    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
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

    // Créer une copie corrompue (violation FK) dans backups/ pour tester check_fk = true sur RestoreBackup (E4)
    let corrupt_bkp_id = BackupId::from_u128(0x3ba5_0099);
    let src_dir = h.data.path().join("backups").join(backup_id.to_string());
    let bad_dir = h
        .data
        .path()
        .join("backups")
        .join(corrupt_bkp_id.to_string());
    std::fs::create_dir_all(&bad_dir).unwrap();
    for entry in std::fs::read_dir(&src_dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if entry.file_type().unwrap().is_dir() {
            let sub_dst = bad_dir.join(&name);
            std::fs::create_dir_all(&sub_dst).unwrap();
        } else {
            std::fs::copy(entry.path(), bad_dir.join(&name)).unwrap();
        }
    }
    // Mettre à jour backup_id dans manifest.json et casser une FK dans db.sqlite (désactivation FK temporaire sur copie isolée)
    let bad_manifest_path = bad_dir.join("manifest.json");
    let mut bad_manifest: Value =
        serde_json::from_slice(&std::fs::read(&bad_manifest_path).unwrap()).unwrap();
    bad_manifest["backup_id"] = json!(corrupt_bkp_id.to_string());
    std::fs::write(
        &bad_manifest_path,
        serde_json::to_vec_pretty(&bad_manifest).unwrap(),
    )
    .unwrap();
    let bad_conn = Connection::open(bad_dir.join("db.sqlite")).unwrap();
    bad_conn
        .execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO context_manifests(manifest_id, session_id, parent_manifest_id, base_session_revision, content_hash, schema_version, created_at_ms)
             VALUES('bad-man-fk', 'missing-session-fk', NULL, 0, 'sha256:0000000000000000000000000000000000000000000000000000000000000000', 1, 1);",
        )
        .unwrap();
    drop(bad_conn);

    // 13. ValidateBackup (ScopeDenied + wrong digest + path traversal + non-oracle FS + nil aggregate_id + FK cassée + succès + rejeu)
    let val_scoped = h.build_cmd(
        "ValidateBackup",
        Some(PROJECT_A),
        backup_id.as_uuid(),
        Revision::INITIAL,
        json!({"backup_id": backup_id}),
    );
    assert_scope_denied(h.scoped.send_command(&val_scoped).await);

    let val_nil_agg = h.build_cmd(
        "ValidateBackup",
        None,
        Uuid::nil(),
        Revision::INITIAL,
        json!({"backup_id": backup_id}),
    );
    assert!(h.admin.send_command(&val_nil_agg).await.is_err());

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

    let val_outside_oracle = h.build_cmd(
        "ValidateBackup",
        None,
        backup_id.as_uuid(),
        Revision::INITIAL,
        json!({"backup_id": backup_id, "manifest_path": "/tmp/definitely-absent-ovpt-oracle/manifest.json"}),
    );
    assert_scope_denied(h.admin.send_command(&val_outside_oracle).await);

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

    // 14. RestoreBackup (check_fk=true E4 + confirm=false + nil agg + bad revision + ScopeDenied + non-oracle + ReadOnlyRecovery + nouvelle lignée + rejeu)
    let rest_corrupt_fk = h.build_cmd(
        "RestoreBackup",
        None,
        corrupt_bkp_id.as_uuid(),
        Revision::INITIAL,
        json!({
            "backup_id": corrupt_bkp_id,
            "confirm_exclusive_recovery": true,
            "manifest_path": bad_manifest_path.to_string_lossy()
        }),
    );
    assert!(
        h.admin.send_command(&rest_corrupt_fk).await.is_err(),
        "RestoreBackup doit refuser une sauvegarde avec violations FK (check_fk=true E4)"
    );

    let rest_nil = h.build_cmd(
        "RestoreBackup",
        None,
        Uuid::nil(),
        Revision::INITIAL,
        json!({"backup_id": backup_id, "confirm_exclusive_recovery": true}),
    );
    assert!(h.admin.send_command(&rest_nil).await.is_err());

    let rest_bad_rev = h.build_cmd(
        "RestoreBackup",
        None,
        backup_id.as_uuid(),
        Revision::new(7),
        json!({"backup_id": backup_id, "confirm_exclusive_recovery": true}),
    );
    assert!(h.admin.send_command(&rest_bad_rev).await.is_err());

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

    // S2 : une seconde nouvelle restauration alors que déjà en ReadOnlyRecovery doit être refusée
    let cmd_second_restore = h.build_cmd(
        "RestoreBackup",
        None,
        backup_id.as_uuid(),
        Revision::INITIAL,
        json!({
            "backup_id": backup_id,
            "confirm_exclusive_recovery": true,
            "reason": "seconde restauration interdite en read_only_recovery"
        }),
    );
    assert!(h.admin.send_command(&cmd_second_restore).await.is_err());

    let target_root = h
        .data
        .path()
        .join("restored")
        .join(cmd_restore.command_id.to_string());
    let target_root_ro = target_root.clone();
    let (restored_auth, restored_coverage) = tokio::task::spawn_blocking(move || {
        let restored_store = UnleashStore::open(StoreConfig::new(&target_root_ro)).unwrap();
        let auth = restored_store.active_authority_generation().unwrap();
        let cov: String = restored_store
            .read_snapshot(|conn, _| {
                Ok(conn.query_row(
                    "SELECT coverage FROM restore_imports ORDER BY rowid DESC LIMIT 1",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        restored_store.shutdown().unwrap();
        (auth, cov)
    })
    .await
    .unwrap();
    assert_ne!(restored_auth, h.auth_gen());
    assert_eq!(
        restored_coverage, "complete",
        "RestoreBackup sur base active saine doit produire CapsuleCoverage::Complete (B1)"
    );

    // B2 : nouvelle commande mutante en ReadOnlyRecovery doit être rejetée dès preflight_wire_command_conn
    // sans exécuter git ni précontrôle de chemin (RetireWorktree avec chemin factice -> RecoveryInProgress, jamais InvalidArgument).
    let retire_in_ro = h.build_cmd(
        "RetireWorktree",
        Some(PROJECT_A),
        Uuid::from_u128(0x3ba5_9001),
        Revision::new(1),
        json!({
            "worktree_id": Uuid::from_u128(0x3ba5_9001).to_string(),
            "path": "/tmp/never-invoke-git-in-read-only-recovery",
            "reason": "interdit en read_only_recovery"
        }),
    );
    match h.admin.send_command(&retire_in_ro).await {
        Err(ClientError::Remote(e)) => {
            assert_eq!(e.code, ErrorCode::ResourceBusy);
            assert_eq!(e.reason_code, Some(ReasonCode::RecoveryInProgress));
        }
        other => panic!("RecoveryInProgress attendu en read_only_recovery (B2), reçu: {other:?}"),
    }

    let begin_in_ro = h.build_cmd(
        "BeginSecretImport",
        Some(PROJECT_A),
        Uuid::from_u128(0x3ba5_9002),
        Revision::INITIAL,
        json!({"namespace": "n", "purpose": "p", "target_kind": "k"}),
    );
    match h.admin.send_command(&begin_in_ro).await {
        Err(ClientError::Remote(e)) => {
            assert_eq!(e.code, ErrorCode::ResourceBusy);
            assert_eq!(e.reason_code, Some(ReasonCode::RecoveryInProgress));
        }
        other => panic!(
            "RecoveryInProgress attendu sur BeginSecretImport en read_only_recovery, reçu: {other:?}"
        ),
    }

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

    // Vérifier persistance SQLite de daemon_state.mode = 'read_only_recovery' + restore_requests + coverage 'complete'
    let db_path = h.db_path();
    let ro = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let db_mode: String = ro
        .query_row(
            "SELECT mode FROM daemon_state WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(db_mode, "read_only_recovery");
    let rr_state: String = ro
        .query_row(
            "SELECT state FROM restore_requests WHERE backup_id = ?1 ORDER BY rowid DESC LIMIT 1",
            [backup_id.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rr_state, "handed_over");
    let activated_cov: String = ro
        .query_row(
            "SELECT json_extract(payload_json, '$.coverage') FROM events WHERE event_type = 'RestoreActivated' ORDER BY sequence DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(activated_cov, "complete");
    drop(ro);

    h.handle.shutdown_graceful("test fini").await.unwrap();
}

#[tokio::test]
async fn b2_sidecar_c2_gap_and_s5_resilience_ipc() {
    let (mut h, fx) =
        DaemonHarness::start_with_seed_res("3ba-c2", seed_core_admin_fixtures_offline).await;

    // 1. B2 (trou C2) : RetireWorktree engagé -> supprimer le sidecar -> mutation refusée (IdempotencyConflict),
    // rejeu identique toléré via digest SQLite sans relancer git.
    let cmd_retire = h.build_cmd(
        "RetireWorktree",
        Some(PROJECT_A),
        fx.wt_clean.as_uuid(),
        Revision::new(1),
        json!({
            "worktree_id": fx.wt_clean.to_string(),
            "path": fx.wt_clean_dir.to_string_lossy(),
            "retention_policy": "keep_branch",
            "reason": "retrait propre avant coupure C2"
        }),
    );
    let wt_rcpt = h.admin.send_command(&cmd_retire).await.unwrap();

    let sidecar_root = h.data.path().join("ipc-wire-digests");
    let mut removed_wt_sidecar = false;
    for entry in std::fs::read_dir(&sidecar_root).unwrap() {
        let p = entry
            .unwrap()
            .path()
            .join(format!("{}.json", cmd_retire.command_id));
        if p.is_file() {
            std::fs::remove_file(p).unwrap();
            removed_wt_sidecar = true;
        }
    }
    assert!(
        removed_wt_sidecar,
        "sidecar RetireWorktree attendu présent avant simulation C2"
    );

    let mut wt_mut = cmd_retire.clone();
    wt_mut.request_id = RequestId::from_u128(h.alloc_id());
    wt_mut.payload.insert(
        "reason".to_owned(),
        json!("payload altéré après coupure C2"),
    );
    assert_idempotency_conflict(h.admin.send_command(&wt_mut).await);

    let wt_replay = h.replay_admin(&cmd_retire).await;
    assert_eq!(wt_replay.receipt_id, wt_rcpt.receipt_id);

    // 2. B2 (trou C2 sur RequestContextCompaction) : après commit (sessions.revision 1 -> 2),
    // supprimer le sidecar : mutation refuse (IdempotencyConflict, zéro fuite CAS), rejeu identique rend Replay.
    let cmd_cmp = h.build_cmd(
        "RequestContextCompaction",
        Some(PROJECT_A),
        fx.sess_a.as_uuid(),
        Revision::new(1),
        json!({
            "session_id": fx.sess_a,
            "manifest_id": fx.man_a2,
            "strategy": "summary",
            "target_token_budget": 2048,
            "reason": "compaction avant C2"
        }),
    );
    let cmp_rcpt = h.admin.send_command(&cmd_cmp).await.unwrap();

    for entry in std::fs::read_dir(&sidecar_root).unwrap() {
        let p = entry
            .unwrap()
            .path()
            .join(format!("{}.json", cmd_cmp.command_id));
        if p.is_file() {
            std::fs::remove_file(p).unwrap();
        }
    }
    let mut cmp_mut = cmd_cmp.clone();
    cmp_mut.request_id = RequestId::from_u128(h.alloc_id());
    cmp_mut
        .payload
        .insert("strategy".to_owned(), json!("mutated_strategy"));
    assert_idempotency_conflict(h.admin.send_command(&cmp_mut).await);

    let cmp_replay = h.replay_admin(&cmd_cmp).await;
    assert_eq!(cmp_replay.receipt_id, cmp_rcpt.receipt_id);

    // 3. S5 : échec FS du sidecar après commit SQLite ne bloque ni la réponse ni la publication SubscribeEvents.
    let mut sub_client = UnleashClient::connect(ClientConfig::new(
        h.handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "wave3ba-sub-s5",
    ))
    .await
    .unwrap();
    let (_, watermark) = sub_client
        .get_state_snapshot(
            RequestId::from_u128(h.alloc_id()),
            Some(PROJECT_A),
            Map::new(),
        )
        .await
        .unwrap();
    let mut sub_stream = sub_client
        .subscribe_events(&unleash_protocol::SubscribeEventsRequest {
            stream_id: watermark.stream_id,
            after_sequence: watermark.sequence,
            project_id: Some(PROJECT_A),
            aggregate_id: None,
            batch_limit: 32,
        })
        .await
        .unwrap();

    // Bloquer la création du répertoire sidecar avec un fichier régulier (même sous root Docker).
    std::fs::remove_dir_all(&sidecar_root).unwrap();
    std::fs::write(&sidecar_root, b"sidecar-fs-blocked").unwrap();

    let cmd_sec_s5 = h.build_cmd(
        "BeginSecretImport",
        Some(PROJECT_A),
        Uuid::from_u128(0x3ba6_7701),
        Revision::INITIAL,
        json!({
            "namespace": "provider",
            "purpose": "s5_sidecar_failure_resilience",
            "target_kind": "provider_profile",
            "scope_kind": "project",
            "scope_id": PROJECT_A.to_string()
        }),
    );
    let s5_rcpt = h.admin.send_command(&cmd_sec_s5).await.unwrap();
    let ev_frame = tokio::time::timeout(Duration::from_secs(5), sub_stream.next_frame())
        .await
        .expect("événement attendu malgré échec sidecar (S5)")
        .unwrap()
        .expect("trame événement non vide");
    let matched_event = match ev_frame {
        unleash_protocol::SubscribeEventsFrame::Events { events, .. } => events
            .iter()
            .any(|ev| ev.event_type == "SecretImportSessionStarted"),
        _ => false,
    };
    assert!(
        matched_event,
        "l'événement SecretImportSessionStarted doit être publié même si write_wire_sidecar échoue (S5); reçu seq={}",
        s5_rcpt.event_cursor.sequence
    );
    drop(sub_stream);
    h.handle.shutdown_graceful("test fini").await.unwrap();
}

#[tokio::test]
async fn b1_restore_blocked_persisted_in_source_and_quarantined_ipc() {
    let mut h = DaemonHarness::start("3ba-bkp-blk").await;
    h.create_projects().await;

    // B1 : RestorationBlocked doit persister restore_requests.state = 'blocked' dans la base active
    // et conserver ReadOnlyRecovery sans activer de base cible.
    let bkp_id = BackupId::from_u128(0x3ba6_8801);
    let cmd_bkp = h.build_cmd(
        "RequestBackup",
        None,
        bkp_id.as_uuid(),
        Revision::INITIAL,
        json!({}),
    );
    h.admin.send_command(&cmd_bkp).await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let q = h.build_query("GetBackupManifest", None, json!({"backup_id": bkp_id}));
            let res = h.admin.query(&q).await.unwrap();
            if res.result["state"] == "completed" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();

    RendezvousExecutorController::upsert_registration(
        h.rdv.path(),
        ExecutorRegistration {
            executor_id: String::from("host-non-neutralized"),
            data_root: h.data.path().to_path_buf(),
            pid: None,
            boot_identity: None,
            start_identity: None,
            os_identity: None,
            state: ExecutorState::Unknown,
        },
    )
    .unwrap();

    let cmd_rest_blocked = h.build_cmd(
        "RestoreBackup",
        None,
        bkp_id.as_uuid(),
        Revision::INITIAL,
        json!({
            "backup_id": bkp_id,
            "confirm_exclusive_recovery": true,
            "reason": "test RestorationBlocked avec hôte unknown"
        }),
    );
    match h.admin.send_command(&cmd_rest_blocked).await {
        Err(ClientError::Remote(e)) => {
            assert_eq!(e.reason_code, Some(ReasonCode::RestorationBlocked));
        }
        other => panic!("RestorationBlocked attendu (B1), reçu: {other:?}"),
    }
    let mut blocked_replay = cmd_rest_blocked.clone();
    blocked_replay.request_id = RequestId::from_u128(h.alloc_id());
    match h.admin.send_command(&blocked_replay).await {
        Err(ClientError::Remote(e)) => {
            assert_eq!(e.reason_code, Some(ReasonCode::RestorationBlocked));
        }
        other => panic!("Rejeu RestorationBlocked attendu (B1), reçu: {other:?}"),
    }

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

    let q_insp = h.build_query("InspectRecovery", None, json!({}));
    let insp = h.admin.query(&q_insp).await.unwrap();
    let rr_arr = insp.result["restore_requests"].as_array().unwrap();
    assert!(
        rr_arr
            .iter()
            .any(|item| item["state"] == "blocked" && item["backup_id"] == bkp_id.to_string()),
        "InspectRecovery doit exposer restore_requests.state='blocked' (B1)"
    );
    assert!(
        !h.data
            .path()
            .join("restored")
            .join(cmd_rest_blocked.command_id.to_string())
            .join("unleash-authority.db")
            .exists(),
        "aucune DB cible ne doit être créée quand RestorationBlocked survient"
    );

    let db_path = h.db_path();
    let ro = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let (rr_cnt, db_mode): (i64, String) = (
        ro.query_row(
            "SELECT COUNT(*) FROM restore_requests WHERE state = 'blocked'",
            [],
            |r| r.get(0),
        )
        .unwrap(),
        ro.query_row(
            "SELECT mode FROM daemon_state WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .unwrap(),
    );
    assert_eq!(
        rr_cnt, 1,
        "rejeu bloqué ne doit pas dupliquer restore_requests"
    );
    assert_eq!(db_mode, "read_only_recovery");
    drop(ro);

    h.handle.shutdown_graceful("test fini").await.unwrap();
}

struct AdversarialFixtureIds {
    inv_purged_man: InvocationId,
    inv_budget_exhausted: InvocationId,
    inv_resumable_b: InvocationId,
    man_b_live: ManifestId,
    act_a: ActionId,
    ev_proj_a: EvidenceId,
    ev_proj_b: EvidenceId,
    ev_proj_b_neutral: EvidenceId,
}

fn seed_adversarial_fixtures_offline(data_root: &Path) -> AdversarialFixtureIds {
    let store = UnleashStore::open(StoreConfig::new(data_root)).unwrap();
    store.initialize_daemon_principals().unwrap();
    create_projects_in_store(&store);
    let daemon = store.daemon_state().unwrap();
    let auth_gen = daemon.authority_generation.to_string();
    let daemon_epoch = i64::try_from(daemon.daemon_epoch.as_u64()).unwrap();

    let ag_a = AgentId::from_u128(0x3ba6_0001);
    let ag_b = AgentId::from_u128(0x3ba6_0002);
    let ag_a2 = AgentId::from_u128(0x3ba6_0003);
    let sess_a = SessionId::from_u128(0x3ba6_0010);
    let sess_b = SessionId::from_u128(0x3ba6_0011);
    let sess_a2 = SessionId::from_u128(0x3ba6_0012);
    let man_live = ManifestId::from_u128(0x3ba6_0020);
    let man_purged = ManifestId::from_u128(0x3ba6_0021);
    let man_b_live = ManifestId::from_u128(0x3ba6_0022);
    let man_live2 = ManifestId::from_u128(0x3ba6_0023);
    let inv_purged_man = InvocationId::from_u128(0x3ba6_0030);
    let inv_budget_exhausted = InvocationId::from_u128(0x3ba6_0031);
    let inv_resumable_b = InvocationId::from_u128(0x3ba6_0032);
    let act_a = ActionId::from_u128(0x3ba6_0040);
    let act_b = ActionId::from_u128(0x3ba6_0041);
    let ev_proj_b = EvidenceId::from_u128(0x3ba6_0050);
    let ev_proj_a = EvidenceId::from_u128(0x3ba6_0051);
    let ev_proj_b_neutral = EvidenceId::from_u128(0x3ba6_0052);

    let live_s = Sha256Digest::from_bytes(b"adv-live").as_prefixed_str();
    let purged_s = Sha256Digest::from_bytes(b"adv-purged").as_prefixed_str();

    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let now_ms = now.as_i64();
            let trigger_ev: String = tx.query_row(
                "SELECT event_id FROM events ORDER BY sequence ASC LIMIT 1",
                [],
                |r| r.get(0),
            )?;
            tx.execute(
                "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                 VALUES('uid:adv', 'user', 'actor:adv', 'active', ?1)",
                [now_ms],
            )?;
            tx.execute(
                "INSERT INTO object_records(object_hash, object_generation, relative_path, byte_length, media_type, state, created_at_ms, project_id)
                 VALUES(?1, 1, 'objects/adv-live', 32, 'application/json', 'live', ?2, ?3)",
                params![live_s, now_ms, PROJECT_A.to_string()],
            )?;
            tx.execute(
                "INSERT INTO object_records(object_hash, object_generation, relative_path, byte_length, media_type, state, created_at_ms, project_id)
                 VALUES(?1, 1, 'objects/adv-purged', 32, 'application/json', 'tombstone', ?2, ?3)",
                params![purged_s, now_ms, PROJECT_A.to_string()],
            )?;
            tx.execute(
                "INSERT INTO agents(agent_id, level, project_id, state, revision)
                 VALUES(?1, 'N+1', ?2, 'active', 1), (?3, 'N+1', ?4, 'active', 1), (?5, 'N+1', ?2, 'active', 1)",
                params![
                    ag_a.to_string(),
                    PROJECT_A.to_string(),
                    ag_b.to_string(),
                    PROJECT_B.to_string(),
                    ag_a2.to_string(),
                ],
            )?;
            tx.execute(
                "INSERT INTO sessions(session_id, agent_id, head_manifest_id, revision, state, created_at_ms)
                 VALUES(?1, ?2, NULL, 1, 'open', ?3), (?4, ?5, NULL, 1, 'open', ?3), (?6, ?7, NULL, 1, 'open', ?3)",
                params![
                    sess_a.to_string(),
                    ag_a.to_string(),
                    now_ms,
                    sess_b.to_string(),
                    ag_b.to_string(),
                    sess_a2.to_string(),
                    ag_a2.to_string(),
                ],
            )?;
            tx.execute(
                "INSERT INTO context_manifests(manifest_id, session_id, base_session_revision, content_hash, schema_version, created_at_ms)
                 VALUES(?1, ?2, 0, ?3, 1, ?4), (?5, ?2, 1, ?6, 1, ?4), (?7, ?8, 0, ?3, 1, ?4), (?9, ?10, 0, ?3, 1, ?4)",
                params![
                    man_live.to_string(),
                    sess_a.to_string(),
                    live_s,
                    now_ms,
                    man_purged.to_string(),
                    purged_s,
                    man_b_live.to_string(),
                    sess_b.to_string(),
                    man_live2.to_string(),
                    sess_a2.to_string(),
                ],
            )?;
            tx.execute(
                "INSERT INTO workflow_versions(workflow_version_id, schema_version, visibility, content_hash, created_at_ms, publication_project_id)
                 VALUES('wfv-adv', 1, 'published', ?1, ?2, ?3)",
                params![live_s, now_ms, PROJECT_A.to_string()],
            )?;
            tx.execute(
                "INSERT INTO effective_bundles(bundle_hash, schema_version, role_version_id, workflow_version_id, requested_model_profile_version_id, allowed_model_policy_hash, initial_context_manifest_id, scope_id, scope_revision, content_object_hash)
                 VALUES(?1, 1, 'role:adv', 'wfv-adv', 'prof:adv', ?1, ?2, ?3, 1, ?1)",
                params![live_s, man_live.to_string(), PROJECT_A.to_string()],
            )?;
            tx.execute(
                "INSERT INTO invocations(invocation_id, agent_id, session_id, trigger_event_id, effective_bundle_hash, context_manifest_id, state, wait_reason, admission_class, revision, created_at_ms)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, 'waiting_durable', 'timer', NULL, 1, ?7),
                       (?8, ?14, ?15, ?4, ?5, ?9, 'waiting_durable', 'timer', NULL, 1, ?7),
                       (?10, ?11, ?12, ?4, ?5, ?13, 'waiting_durable', 'timer', NULL, 1, ?7)",
                params![
                    inv_purged_man.to_string(),
                    ag_a.to_string(),
                    sess_a.to_string(),
                    trigger_ev,
                    live_s,
                    man_purged.to_string(),
                    now_ms,
                    inv_budget_exhausted.to_string(),
                    man_live2.to_string(),
                    inv_resumable_b.to_string(),
                    ag_b.to_string(),
                    sess_b.to_string(),
                    man_b_live.to_string(),
                    ag_a2.to_string(),
                    sess_a2.to_string(),
                ],
            )?;
            tx.execute(
                "INSERT INTO budget_accounts(account_id, scope_type, scope_id, currency, limit_micros, spent_micros, reserved_micros, revision)
                 VALUES('acc-proj-a', 'project', ?1, 'usd_micros', 1000, 700, 300, 1)",
                [PROJECT_A.to_string()],
            )?;
            tx.execute(
                "INSERT INTO actions(action_id, origin_kind, control_principal_id, action_type, payload_hash, authorization_ref, policy_revision, authority_generation, daemon_epoch, fence, state, reconcile_strategy, revision, created_at_ms, project_id, updated_at_ms)
                 VALUES(?1, 'control_plane', 'uid:adv', 'ext_call', ?2, 'auth-a', 1, ?3, ?4, 1, 'outcome_unknown', 'observe_then_decide', 1, ?5, ?6, ?5),
                       (?7, 'control_plane', 'uid:adv', 'ext_call', ?2, 'auth-b', 1, ?3, ?4, 1, 'outcome_unknown', 'observe_then_decide', 1, ?5, ?8, ?5)",
                params![
                    act_a.to_string(),
                    live_s,
                    auth_gen,
                    daemon_epoch,
                    now_ms,
                    PROJECT_A.to_string(),
                    act_b.to_string(),
                    PROJECT_B.to_string(),
                ],
            )?;
            tx.execute(
                "INSERT INTO evidence(evidence_id, kind, action_id, object_hash, producer_id, observed_at_ms, schema_version, availability)
                 VALUES(?1, 'observation', ?2, ?3, 'probe', ?4, 1, 'available'),
                       (?5, 'observation', ?6, ?3, 'probe', ?4, 1, 'available'),
                       (?7, 'observation', ?2, ?3, 'probe', ?4, 1, 'available')",
                params![
                    ev_proj_b.to_string(),
                    act_b.to_string(),
                    live_s,
                    now_ms,
                    ev_proj_a.to_string(),
                    act_a.to_string(),
                    ev_proj_b_neutral.to_string(),
                ],
            )?;
            Ok(())
        })
        .unwrap();
    store.shutdown().unwrap();

    AdversarialFixtureIds {
        inv_purged_man,
        inv_budget_exhausted,
        inv_resumable_b,
        man_b_live,
        act_a,
        ev_proj_a,
        ev_proj_b,
        ev_proj_b_neutral,
    }
}

#[tokio::test]
async fn adversarial_lineage_first_cross_evidence_and_resume_guards_ipc() {
    let (mut h, fx) =
        DaemonHarness::start_with_seed_res("3ba-adv", seed_adversarial_fixtures_offline).await;
    let stale_auth = AuthorityGeneration::from_u128(0xDEAD_BEEF_CAFE);
    let missing_id = Uuid::from_u128(0x9999_0001);

    // E1 : Toutes les commandes doivent rejeter authority_generation obsolète EN PREMIER (avant NotFound/Scope/InvalidArg)
    let stale_cases = vec![
        (
            "StopProcess",
            Some(PROJECT_A),
            missing_id,
            json!({"process_id": missing_id}),
        ),
        (
            "RetireWorktree",
            Some(PROJECT_A),
            missing_id,
            json!({"worktree_id": missing_id.to_string()}),
        ),
        (
            "RequestContextCompaction",
            Some(PROJECT_A),
            missing_id,
            json!({"session_id": missing_id}),
        ),
        (
            "BeginSecretImport",
            Some(PROJECT_A),
            missing_id,
            json!({"namespace": "n", "purpose": "p", "target_kind": "k"}),
        ),
        (
            "SetSecretReference",
            Some(PROJECT_A),
            missing_id,
            json!({"opaque_secret_ref": "keychain://x/y", "target_kind": "k", "target_id": "t"}),
        ),
        (
            "RevokeSecretReference",
            Some(PROJECT_A),
            missing_id,
            json!({"secret_ref_id": missing_id.to_string()}),
        ),
        (
            "ValidateBackup",
            None,
            missing_id,
            json!({"backup_id": missing_id}),
        ),
        (
            "RestoreBackup",
            None,
            missing_id,
            json!({"backup_id": missing_id, "confirm_exclusive_recovery": false}),
        ),
        (
            "ResolveActionApproval",
            Some(PROJECT_A),
            missing_id,
            json!({"action_id": missing_id, "approval_scope": "s", "payload_digest": Sha256Digest::from_bytes(b"p").as_prefixed_str(), "decision": "approve", "reason": "r"}),
        ),
        (
            "ReconcileAction",
            Some(PROJECT_A),
            missing_id,
            json!({"action_id": missing_id, "outcome": "observation_unavailable", "reason": "r"}),
        ),
        (
            "ResolveActionOutcome",
            Some(PROJECT_A),
            missing_id,
            json!({"action_id": missing_id, "disposition": "abandon_effect", "reason": "r"}),
        ),
        (
            "ResumeRecoveredInvocation",
            Some(PROJECT_A),
            missing_id,
            json!({"invocation_id": missing_id, "reason": "r"}),
        ),
        (
            "SuspendSubject",
            Some(PROJECT_A),
            missing_id,
            json!({"subject_kind": "agent", "reason": "r"}),
        ),
        (
            "ResumeSubject",
            Some(PROJECT_A),
            missing_id,
            json!({"subject_kind": "agent", "reason": "r"}),
        ),
        (
            "RevokeSubject",
            Some(PROJECT_A),
            missing_id,
            json!({"subject_kind": "agent", "reason": "r"}),
        ),
        (
            "RecordDeclassificationDecision",
            Some(PROJECT_A),
            missing_id,
            json!({"sources": [{"source_ref": "project:3ba00001", "policy_before": "confidential", "policy_after": "project"}], "transformation": "redact", "destination": "profile:x", "content_digest": Sha256Digest::from_bytes(b"c").as_prefixed_str(), "scope": "session", "valid_until_ms": 4_102_444_800_000_i64, "justification": "j"}),
        ),
    ];
    for (verb, proj, agg, payload) in stale_cases {
        let mut cmd = h.build_cmd(verb, proj, agg, Revision::INITIAL, payload);
        cmd.authority_generation = stale_auth;
        assert_stale_authority(h.admin.send_command(&cmd).await);
    }

    // E5 : Preuve d'un autre projet refusée sur ReconcileAction & ResolveActionOutcome
    let cross_rec = h.build_cmd(
        "ReconcileAction",
        Some(PROJECT_A),
        fx.act_a.as_uuid(),
        Revision::new(1),
        json!({
            "action_id": fx.act_a,
            "outcome": "confirmed_success",
            "observation_evidence_id": fx.ev_proj_b,
            "reason": "preuve projet B interdite sur projet A"
        }),
    );
    assert!(h.admin.send_command(&cross_rec).await.is_err());

    let cross_outcome_cmd = h.build_cmd(
        "ResolveActionOutcome",
        Some(PROJECT_A),
        fx.act_a.as_uuid(),
        Revision::new(1),
        json!({
            "action_id": fx.act_a,
            "disposition": "external_effect_confirmed_by_evidence",
            "evidence_ids": [fx.ev_proj_b],
            "reason": "preuve projet B interdite"
        }),
    );
    assert!(h.admin.send_command(&cross_outcome_cmd).await.is_err());

    let ok_res = h.build_cmd(
        "ResolveActionOutcome",
        Some(PROJECT_A),
        fx.act_a.as_uuid(),
        Revision::new(1),
        json!({
            "action_id": fx.act_a,
            "disposition": "external_effect_confirmed_by_evidence",
            "evidence_ids": [fx.ev_proj_a],
            "reason": "preuve disponible dans projet A"
        }),
    );
    let ok_res_rcpt = h.admin.send_command(&ok_res).await.unwrap();
    assert_eq!(
        h.replay_admin(&ok_res).await.receipt_id,
        ok_res_rcpt.receipt_id
    );

    // E6 : ResumeRecoveredInvocation refusé quand context_manifest_id=None mais objet CAS du manifeste en base est tombstone
    let res_purged_man = h.build_cmd(
        "ResumeRecoveredInvocation",
        Some(PROJECT_A),
        fx.inv_purged_man.as_uuid(),
        Revision::new(1),
        json!({
            "invocation_id": fx.inv_purged_man,
            "budget_verified": true,
            "reason": "manifeste omis mais purgé"
        }),
    );
    match h.admin.send_command(&res_purged_man).await {
        Err(ClientError::Remote(e)) => {
            assert_ne!(e.code, ErrorCode::NotFoundOrHidden);
        }
        other => panic!("Rejet CAS attendu sur manifeste purgé (E6), reçu: {other:?}"),
    }

    // E6 : ResumeRecoveredInvocation refusé quand budget_accounts du projet est saturé (spent + reserved >= limit)
    let res_budget_full = h.build_cmd(
        "ResumeRecoveredInvocation",
        Some(PROJECT_A),
        fx.inv_budget_exhausted.as_uuid(),
        Revision::new(1),
        json!({
            "invocation_id": fx.inv_budget_exhausted,
            "budget_verified": true,
            "reason": "budget épuisé"
        }),
    );
    match h.admin.send_command(&res_budget_full).await {
        Err(ClientError::Remote(e)) => {
            assert_eq!(e.reason_code, Some(ReasonCode::BudgetExhausted));
        }
        other => panic!("BudgetExhausted attendu (E6), reçu: {other:?}"),
    }

    // E2 : ResumeRecoveredInvocation positif puis rejeux conflictuels si ANY champ filaire change
    let cmd_res_b = h.build_cmd(
        "ResumeRecoveredInvocation",
        Some(PROJECT_B),
        fx.inv_resumable_b.as_uuid(),
        Revision::new(1),
        json!({
            "invocation_id": fx.inv_resumable_b,
            "neutralization_evidence_id": fx.ev_proj_b,
            "context_manifest_id": fx.man_b_live,
            "budget_verified": true,
            "reason": "reprise contrôlée avec sidecar E2"
        }),
    );
    let res_b_rcpt = h.admin.send_command(&cmd_res_b).await.unwrap();
    assert_eq!(
        h.replay_admin(&cmd_res_b).await.receipt_id,
        res_b_rcpt.receipt_id
    );

    let mut mut_ev = cmd_res_b.clone();
    mut_ev.request_id = RequestId::from_u128(h.alloc_id());
    mut_ev.payload.insert(
        String::from("neutralization_evidence_id"),
        json!(fx.ev_proj_b_neutral),
    );
    assert_idempotency_conflict(h.admin.send_command(&mut_ev).await);

    let mut mut_man = cmd_res_b.clone();
    mut_man.request_id = RequestId::from_u128(h.alloc_id());
    mut_man.payload.remove("context_manifest_id");
    assert_idempotency_conflict(h.admin.send_command(&mut_man).await);

    let mut mut_bver = cmd_res_b.clone();
    mut_bver.request_id = RequestId::from_u128(h.alloc_id());
    mut_bver.payload.remove("budget_verified");
    assert_idempotency_conflict(h.admin.send_command(&mut_bver).await);

    let mut mut_expected_rev = cmd_res_b.clone();
    mut_expected_rev.request_id = RequestId::from_u128(h.alloc_id());
    mut_expected_rev.expected_revision = Revision::new(9);
    assert_idempotency_conflict(h.admin.send_command(&mut_expected_rev).await);

    let mut mut_proj = cmd_res_b.clone();
    mut_proj.request_id = RequestId::from_u128(h.alloc_id());
    mut_proj.project_id = None;
    assert_idempotency_conflict(h.admin.send_command(&mut_proj).await);

    h.handle.shutdown_graceful("test fini").await.unwrap();
}

#[tokio::test]
async fn t_v2_process_queries_publish_only_a_live_terminal_lease() {
    let start_ms = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    let clock = Arc::new(ManualClock::new(start_ms));
    let overrides = StoreOverrides {
        clock: Some(Arc::clone(&clock) as Arc<_>),
        ..StoreOverrides::default()
    };
    let (mut h, fx) = DaemonHarness::start_with_seed_and_overrides(
        "3ba-process-lease",
        seed_core_admin_fixtures_offline,
        overrides,
    )
    .await;
    let root = fx.repo_dir.canonicalize().unwrap();
    let revise = h.build_cmd(
        "ReviseProject",
        Some(PROJECT_A),
        PROJECT_A.as_uuid(),
        Revision::new(1),
        json!({
            "name": "Projet A", "description": "projection terminal", "weight": 1,
            "primary_root_path": root.to_string_lossy(),
            "sources": [], "repositories": [], "settings_json": {}
        }),
    );
    h.admin.send_command(&revise).await.unwrap();
    h.configure_terminal_runtime().await;
    let terminal = TerminalId::from_u128(0x3ba2_0171);
    let active = h
        .acquire_live_terminal(PROJECT_A, fx.mission_a, terminal, 2, "lease-expiry-read")
        .await;
    let lease = active.lease_id.as_deref().unwrap();
    let ro = Connection::open_with_flags(h.db_path(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let expires: i64 = ro
        .query_row(
            "SELECT expires_at_ms FROM resource_leases WHERE lease_id=?1",
            [lease],
            |r| r.get(0),
        )
        .unwrap();
    let mut at_boundary = Vec::new();
    let mut discovery_at_boundary = Vec::new();
    for (elapsed, label) in [
        (
            u64::try_from(expires - 1 - start_ms).unwrap(),
            "avant terme",
        ),
        (1, "au terme exact"),
    ] {
        clock.advance_ms(elapsed);
        let (_, detail): (_, ProcessProjection) = h
            .query_ok(
                false,
                "GetProcess",
                Some(PROJECT_A),
                json!({"terminal_id": terminal}),
            )
            .await;
        let (_, list): (_, ListProcessesResponse) = h
            .query_ok(
                false,
                "ListProcesses",
                Some(PROJECT_A),
                json!({"state": "live"}),
            )
            .await;
        let listed = list
            .items
            .iter()
            .find(|row| row.process_id == active.process_id)
            .unwrap();
        assert_eq!(&detail, listed);
        assert_eq!(detail.state, "live");
        assert_eq!(detail.process_run_uuid, active.process_run_uuid);
        assert_eq!(detail.resource_fence, active.resource_fence);
        assert_eq!(detail.control_revision, active.control_revision);
        let (_, discovery): (_, Value) = h
            .query_ok(
                false,
                "DiscoverTerminals",
                Some(PROJECT_A),
                json!({"mission_id": fx.mission_a}),
            )
            .await;
        let terminal_id = terminal.to_string();
        let discovered = discovery["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["terminal_id"] == terminal_id)
            .unwrap();
        assert_eq!(discovered["process_id"], detail.process_id);
        assert_eq!(discovered["process_run_uuid"], detail.process_run_uuid);
        assert_eq!(discovered["resource_fence"], json!(detail.resource_fence));
        assert_eq!(discovered["control_revision"], detail.control_revision);
        assert_eq!(discovered["next_input_seq"], json!(detail.next_input_seq));
        discovery_at_boundary.push((label, discovered.get("lease_id").cloned()));
        at_boundary.push((label, detail.lease_id));
    }

    let pointer: String = ro
        .query_row(
            "SELECT lease_id FROM terminal_sessions WHERE terminal_id=?1",
            [terminal.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(pointer, lease, "la lecture conserve le pointeur historique");
    let foreign = h.build_query(
        "GetProcess",
        Some(PROJECT_B),
        json!({"terminal_id": terminal}),
    );
    assert_not_found_or_hidden(h.admin.query(&foreign).await);
    let (_, log): (_, Value) = h
        .query_ok(
            false,
            "ReadTerminalLog",
            Some(PROJECT_A),
            json!({"terminal_id": terminal, "after_offset": 0, "max_bytes": 4096}),
        )
        .await;
    assert_eq!(log["process_run_uuid"], active.process_run_uuid);

    let pid: ProcessId = active.process_id.parse().unwrap();
    let stop = h.build_cmd(
        "StopProcess",
        Some(PROJECT_A),
        pid.as_uuid(),
        Revision::new(active.revision),
        json!({
            "terminal_id": terminal, "process_id": pid, "process_run_uuid": active.process_run_uuid,
            "reason": "Clôturer le témoin de lecture du bail"
        }),
    );
    let stopped = h.admin.send_command(&stop).await.unwrap();
    assert_eq!(stopped.state, ReceiptState::Completed);
    let (_, exited): (_, ProcessProjection) = h
        .query_ok(
            false,
            "GetProcess",
            Some(PROJECT_A),
            json!({"terminal_id": terminal}),
        )
        .await;
    let (_, retained_log): (_, Value) = h
        .query_ok(
            false,
            "ReadTerminalLog",
            Some(PROJECT_A),
            json!({"terminal_id": terminal, "after_offset": 0, "max_bytes": 4096}),
        )
        .await;
    let (_, retained_discovery): (_, Value) = h
        .query_ok(
            false,
            "DiscoverTerminals",
            Some(PROJECT_A),
            json!({"mission_id": fx.mission_a, "include_exited": true}),
        )
        .await;
    h.handle
        .shutdown_graceful("témoin bail terminé")
        .await
        .unwrap();

    assert_eq!(
        at_boundary,
        [
            ("avant terme", active.lease_id.clone()),
            ("au terme exact", None)
        ]
    );
    assert_eq!(
        discovery_at_boundary,
        [
            ("avant terme", Some(json!(lease))),
            ("au terme exact", None)
        ]
    );
    let terminal_id = terminal.to_string();
    let retained = retained_discovery["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["terminal_id"] == terminal_id)
        .unwrap();
    assert!(retained.get("lease_id").is_none(), "{retained}");
    assert_eq!(retained["state"], "exited");
    assert_eq!(retained["process_run_uuid"], active.process_run_uuid);
    assert_eq!(retained["resource_fence"], json!(exited.resource_fence));
    assert_eq!(retained["control_revision"], exited.control_revision);
    assert_eq!(exited.state, "exited");
    assert!(exited.lease_id.is_none());
    assert_eq!(exited.process_run_uuid, active.process_run_uuid);
    assert_eq!(retained_log["text"], log["text"]);
}

#[tokio::test]
async fn t_a06_214_stop_process_observes_exit_and_detached_descendant() {
    struct KillPidGuard(Vec<PathBuf>);
    impl Drop for KillPidGuard {
        fn drop(&mut self) {
            for p in &self.0 {
                if let Ok(raw) = std::fs::read_to_string(p)
                    && let Ok(pid) = raw.trim().parse::<u32>()
                {
                    let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
                }
            }
        }
    }

    let (mut h, fx) =
        DaemonHarness::start_with_seed_res("3ba-a06-214", seed_core_admin_fixtures_offline).await;
    let canon_repo = fx.repo_dir.canonicalize().unwrap();
    let rev_cmd = h.build_cmd(
        "ReviseProject",
        Some(PROJECT_A),
        PROJECT_A.as_uuid(),
        Revision::new(1),
        json!({
            "name": "Projet A",
            "description": "fixture A06-214",
            "weight": 1,
            "primary_root_path": canon_repo.to_string_lossy(),
            "sources": [],
            "repositories": [{"repo_id": "repo-a", "root_path": canon_repo.to_string_lossy(), "default_branch": "main"}],
            "settings_json": {}
        }),
    );
    h.admin.send_command(&rev_cmd).await.unwrap();
    h.configure_terminal_runtime().await;

    let obs_dir = h.data.path().join("a06-214-obs");
    std::fs::create_dir_all(&obs_dir).unwrap();
    let ord_pid_file = obs_dir.join("ord.pid");
    let det_pid_file = obs_dir.join("det.pid");
    let leader_pid_file = obs_dir.join("leader.pid");
    let _kill_guard = KillPidGuard(vec![
        leader_pid_file.clone(),
        ord_pid_file.clone(),
        det_pid_file.clone(),
    ]);

    let py_bin = if Path::new("/usr/bin/python3").exists() {
        "/usr/bin/python3"
    } else {
        "python3"
    };
    let sleep_bin = if Path::new("/bin/sleep").exists() {
        "/bin/sleep"
    } else {
        "/usr/bin/sleep"
    };
    let prog_sh = obs_dir.join("prog.sh");
    let script = format!(
        "#!/bin/sh\n\
         {sleep_bin} 60 &\n\
         echo $! > '{}'\n\
         {py_bin} -c 'import os,time; os.setsid(); open(\"{}\",\"w\").write(str(os.getpid())); time.sleep(60)' &\n\
         echo $$ > '{}'\n\
         exec /bin/cat\n",
        ord_pid_file.display(),
        det_pid_file.display(),
        leader_pid_file.display(),
    );
    std::fs::write(&prog_sh, script).unwrap();
    std::fs::set_permissions(&prog_sh, std::fs::Permissions::from_mode(0o755)).unwrap();

    let term_id = TerminalId::from_u128(0xA621_4001);
    let acq_cmd = h.build_cmd(
        "AcquireTerminal",
        Some(PROJECT_A),
        term_id.as_uuid(),
        Revision::INITIAL,
        json!({
            "mission_id": fx.mission_a,
            "invocation_id": null,
            "purpose_key": "a06-214-tree",
            "reuse_policy": "reuse_compatible",
            "scope_id": PROJECT_A.to_string(),
            "scope_revision": 2,
            "worktree_id": null,
            "cwd": ".",
            "program": "/bin/sh",
            "arguments": [prog_sh.to_string_lossy()],
            "environment_profile_id": "terminal-test",
            "pty": {"rows": 24, "cols": 80},
            "readiness": {"kind": "process_started", "timeout_ms": 10000}
        }),
    );
    let acq_rcpt = h.admin.send_command(&acq_cmd).await.unwrap();
    assert_eq!(acq_rcpt.state, ReceiptState::Accepted);

    let deadline = Instant::now() + Duration::from_secs(15);
    let proc_proj = loop {
        assert!(
            Instant::now() < deadline,
            "AcquireTerminal ou enfants non observés à temps"
        );
        if ord_pid_file.exists()
            && det_pid_file.exists()
            && leader_pid_file.exists()
            && !std::fs::read_to_string(&det_pid_file)
                .unwrap_or_default()
                .trim()
                .is_empty()
        {
            let q = h.build_query(
                "GetProcess",
                Some(PROJECT_A),
                json!({"terminal_id": term_id}),
            );
            if let Ok(r) = h.admin.query(&q).await {
                let p: ProcessProjection = serde_json::from_value(r.result).unwrap();
                if p.state == "live" && p.lease_id.is_some() && p.resource_fence.is_some() {
                    break p;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    let det_pid: u32 = std::fs::read_to_string(&det_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let proc_id: ProcessId = proc_proj.process_id.parse().unwrap();

    let cmd_stop = h.build_cmd(
        "StopProcess",
        Some(PROJECT_A),
        proc_id.as_uuid(),
        Revision::new(proc_proj.revision),
        json!({
            "process_id": proc_id,
            "terminal_id": term_id,
            "grace_timeout_ms": 0,
            "reason": "arrêt avec descendant détaché A06-214"
        }),
    );
    let stop_rcpt = h.admin.send_command(&cmd_stop).await.unwrap();
    assert_eq!(stop_rcpt.state, ReceiptState::Completed);

    let (_, after_proc): (_, ProcessProjection) = h
        .query_ok(
            true,
            "GetProcess",
            Some(PROJECT_A),
            json!({"process_id": proc_id.to_string()}),
        )
        .await;
    assert_eq!(
        after_proc.state, "exited",
        "A06-214: GetProcess doit refléter state='exited' après observation de StopProcess"
    );
    assert!(
        after_proc.exit_signal.is_some() || after_proc.exit_code.is_some(),
        "A06-214: GetProcess doit porter le code ou signal de sortie observé"
    );

    let (_, disc_excl): (_, DiscoverTerminalsResponse) = h
        .query_ok(
            true,
            "DiscoverTerminals",
            Some(PROJECT_A),
            json!({"include_exited": false}),
        )
        .await;
    assert!(
        !disc_excl
            .items
            .iter()
            .any(|t| t.terminal_id == term_id.to_string()),
        "A06-214: DiscoverTerminals(include_exited=false) ne doit plus exposer un terminal arrêté"
    );

    let (_, alerts): (_, ListAlertsResponse) = h
        .query_ok(
            true,
            "ListAlerts",
            Some(PROJECT_A),
            json!({"state": "active"}),
        )
        .await;
    assert!(
        alerts.items.iter().any(|a| {
            a.alert_id == format!("stop-process-partial:{proc_id}")
                && a.message.contains(&det_pid.to_string())
        }),
        "A06-214: alerte visible attendue signalant le descendant détaché {det_pid}, alerts={:?}",
        alerts.items
    );

    let (_, events): (_, SearchEventsResponse) = h
        .query_ok(
            true,
            "SearchEvents",
            Some(PROJECT_A),
            json!({
                "aggregate_id": proc_id.as_uuid(),
                "event_type": "ProcessStopObserved"
            }),
        )
        .await;
    assert_eq!(
        events.items.len(),
        1,
        "A06-214: événement ProcessStopObserved attendu pour {proc_id}"
    );
    let ev_payload = &events.items[0].payload;
    assert_eq!(ev_payload["confirmed_group_clear"], json!(false));
    let detached = ev_payload["detached_or_unknown_descendants"]
        .as_array()
        .unwrap();
    assert!(
        detached
            .iter()
            .any(|v| v.as_u64() == Some(u64::from(det_pid))),
        "A06-214: descendant détaché {det_pid} absent de l'observation : {ev_payload:?}"
    );

    h.handle.shutdown_graceful("a06-214 done").await.unwrap();
}

fn seed_overview_drafts(data_root: &Path, prefix: &str) {
    let store = UnleashStore::open(StoreConfig::new(data_root)).unwrap();
    store.initialize_daemon_principals().unwrap();
    create_projects_in_store(&store);
    let digest = Sha256Digest::from_bytes(b"q13a-draft").as_prefixed_str();
    let prefix = prefix.to_owned();
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let now_ms = now.as_i64();
            for (idx, (pid, offset_ms)) in [
                (Some(PROJECT_A), 30),
                (Some(PROJECT_A), 20),
                (Some(PROJECT_B), 10),
                (None, 5),
            ]
            .into_iter()
            .enumerate()
            {
                tx.execute(
                    "INSERT INTO guided_setup_drafts(
                        draft_id, name, project_id, template_version_id,
                        content_hash, state, revision, created_by_actor,
                        created_at_ms, saved_at_ms
                     ) VALUES(?1, ?2, ?3, 'tmpl:v1', ?4, 'draft', 1, 'actor', ?5, ?5)",
                    params![
                        format!("{prefix}-{idx}"),
                        format!("Draft {idx}"),
                        pid.map(|p| p.to_string()),
                        digest,
                        now_ms + offset_ms,
                    ],
                )?;
            }
            Ok(())
        })
        .unwrap();
    store.shutdown().unwrap();
}

#[tokio::test]
async fn q13a_overview_cursor_binds_scope_and_authority_generation() {
    let (mut h1, ()) =
        DaemonHarness::start_with_seed_res("q13a-h1", |d| seed_overview_drafts(d, "h1")).await;

    // 1. Pagination valide dans le même scope (PROJECT_A) et même génération d'autorité
    let (_, p1): (_, GetOverviewResponse) = h1
        .query_ok(
            true,
            "GetOverview",
            Some(PROJECT_A),
            json!({"page_size": 1}),
        )
        .await;
    assert_eq!(p1.guided_setup_drafts.len(), 1);
    assert_eq!(p1.guided_setup_drafts[0].draft_id, "h1-0");
    let cursor_a = p1
        .next_cursor
        .clone()
        .expect("next_cursor attendu pour page 1");
    assert!(
        cursor_a.starts_with("ov1:") && !cursor_a.starts_with("offset:"),
        "le curseur GetOverview doit encoder scope et génération sans offset legacy : {cursor_a}"
    );

    let (_, p2): (_, GetOverviewResponse) = h1
        .query_ok(
            true,
            "GetOverview",
            Some(PROJECT_A),
            json!({"page_size": 1, "opaque_cursor": cursor_a}),
        )
        .await;
    assert_eq!(p2.guided_setup_drafts.len(), 1);
    assert_eq!(p2.guided_setup_drafts[0].draft_id, "h1-1");
    assert_eq!(p2.next_cursor, None);

    // 2. Curseur global (project_id = None, admin allowed = None) valide sur même scope
    let (_, g1): (_, GetOverviewResponse) = h1
        .query_ok(true, "GetOverview", None, json!({"page_size": 1}))
        .await;
    let cursor_global = g1.next_cursor.expect("next_cursor global attendu");

    // 3. Refus explicite InvalidArgument de l'ancien format offset:<n> (ADR-23)
    let q_legacy = h1.build_query(
        "GetOverview",
        Some(PROJECT_A),
        json!({"page_size": 1, "opaque_cursor": "offset:1"}),
    );
    assert_invalid_no_echo_query(h1.admin.query(&q_legacy).await, "offset:1");

    // 4. Rejet inter-scope : curseur PROJECT_A réutilisé sur PROJECT_B ou sur global (None)
    let q_cross_b = h1.build_query(
        "GetOverview",
        Some(PROJECT_B),
        json!({"page_size": 1, "opaque_cursor": cursor_a}),
    );
    assert_invalid_no_echo_query(h1.admin.query(&q_cross_b).await, "ov1:");

    let q_cross_none = h1.build_query(
        "GetOverview",
        None,
        json!({"page_size": 1, "opaque_cursor": cursor_a}),
    );
    assert_invalid_no_echo_query(h1.admin.query(&q_cross_none).await, "ov1:");

    // 5. Rejet inter-scope d'autorisation : curseur admin (allowed=None) réutilisé par session scopée
    let q_scoped_global = h1.build_query(
        "GetOverview",
        None,
        json!({"page_size": 1, "opaque_cursor": cursor_global}),
    );
    assert_invalid_no_echo_query(h1.scoped.query(&q_scoped_global).await, "ov1:");

    let q_scoped_proj_a = h1.build_query(
        "GetOverview",
        Some(PROJECT_A),
        json!({"page_size": 1, "opaque_cursor": cursor_a}),
    );
    assert_invalid_no_echo_query(h1.scoped.query(&q_scoped_proj_a).await, "ov1:");

    // 6. Rejet inter-génération : curseur d'une autre authority_generation (second daemon distinct)
    let (mut h2, ()) =
        DaemonHarness::start_with_seed_res("q13a-h2", |d| seed_overview_drafts(d, "h2")).await;
    assert_ne!(h1.auth_gen(), h2.auth_gen());
    let q_cross_gen = h2.build_query(
        "GetOverview",
        Some(PROJECT_A),
        json!({"page_size": 1, "opaque_cursor": cursor_a}),
    );
    assert_invalid_no_echo_query(h2.admin.query(&q_cross_gen).await, "ov1:");

    h2.handle.shutdown_graceful("q13a h2 done").await.unwrap();
    h1.handle.shutdown_graceful("q13a h1 done").await.unwrap();
}

#[tokio::test]
async fn revoke_secret_reference_deletes_keyring_item() {
    use secrecy::SecretString;
    use unleash_domain::SecretRef;
    use unleash_platform::{KeyringPort, LocalSecureKeyring, SecretStatus};

    let keyring = Arc::new(LocalSecureKeyring::new());
    let rdv = local_test_dir("aud016-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("aud016-data").unwrap();
    let (handle1, mut admin1) = DaemonHarness::start_with_paths_and_keyring(
        rdv.path(),
        data.path(),
        Arc::clone(&keyring) as Arc<dyn KeyringPort>,
    )
    .await;
    let auth_gen1 = admin1.hello().authority_generation;
    let mut seq = 0x0160_0000_u128;
    let mut next_id = || {
        seq += 1;
        seq
    };
    let build_cmd = |id_gen: &mut dyn FnMut() -> u128,
                     auth: AuthorityGeneration,
                     name: &str,
                     project_id: Option<ProjectId>,
                     agg_id: Uuid,
                     rev: Revision,
                     payload: Value| CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id_gen()),
        command_id: CommandId::from_u128(id_gen()),
        authority_generation: auth,
        actor_ref: None,
        project_id,
        aggregate_id: agg_id,
        expected_revision: rev,
        command_type: name.to_owned(),
        payload: into_json_map(payload),
    };

    let create_proj = build_cmd(
        &mut next_id,
        auth_gen1,
        "CreateProject",
        Some(PROJECT_A),
        PROJECT_A.as_uuid(),
        Revision::INITIAL,
        json!({"name": "Projet AUD016", "weight": 1}),
    );
    admin1.send_command(&create_proj).await.unwrap();

    let secret_val_ok = "sk-live-aud016-ok-canary";
    let secret_val_locked = "sk-live-aud016-locked-canary";
    let ref_ok = SecretRef::new("keychain://ovpt/test/aud016-ok").unwrap();
    let ref_locked = SecretRef::new("keychain://ovpt/test/aud016-locked").unwrap();
    keyring
        .store(&ref_ok, SecretString::new(secret_val_ok.into()))
        .unwrap();
    keyring
        .store(&ref_locked, SecretString::new(secret_val_locked.into()))
        .unwrap();
    assert_eq!(keyring.status(&ref_ok).unwrap(), SecretStatus::Present);
    assert_eq!(keyring.status(&ref_locked).unwrap(), SecretStatus::Present);

    let sref_ok_uuid = Uuid::from_u128(0x016A_0001);
    let sref_locked_uuid = Uuid::from_u128(0x016A_0002);

    for (uuid, ref_str) in [
        (sref_ok_uuid, ref_ok.as_opaque_str()),
        (sref_locked_uuid, ref_locked.as_opaque_str()),
    ] {
        let cmd_set = build_cmd(
            &mut next_id,
            auth_gen1,
            "SetSecretReference",
            Some(PROJECT_A),
            uuid,
            Revision::INITIAL,
            json!({
                "opaque_secret_ref": ref_str,
                "target_kind": "provider_profile",
                "target_id": "prof-aud016",
                "scope_kind": "project",
                "scope_id": PROJECT_A.to_string(),
                "reason": "test purge AUD-UNL-016"
            }),
        );
        admin1.send_command(&cmd_set).await.unwrap();
    }

    // 1. Cas nominal : RevokeSecretReference supprime réellement le secret du coffre.
    let cmd_revoke_ok = build_cmd(
        &mut next_id,
        auth_gen1,
        "RevokeSecretReference",
        Some(PROJECT_A),
        sref_ok_uuid,
        Revision::new(1),
        json!({
            "secret_ref_id": sref_ok_uuid.to_string(),
            "revocation": "local_only",
            "reason": "purge immédiate requise"
        }),
    );
    let ok_rcpt = admin1.send_command(&cmd_revoke_ok).await.unwrap();
    assert_eq!(
        ok_rcpt.result_ref.as_deref(),
        Some(format!("secret-reference:{sref_ok_uuid}").as_str())
    );
    assert_eq!(
        keyring.status(&ref_ok).unwrap(),
        SecretStatus::Missing,
        "AUD-UNL-016 : la valeur secrète doit être supprimée du trousseau après RevokeSecretReference"
    );

    // 2. Coffre verrouillé lors de RevokeSecretReference :
    //    local_purge_pending=1 + diagnostic explicite (result_ref + alerte bloquante SECRET_PURGE_PENDING, zéro fuite).
    keyring.lock();
    let cmd_revoke_locked = build_cmd(
        &mut next_id,
        auth_gen1,
        "RevokeSecretReference",
        Some(PROJECT_A),
        sref_locked_uuid,
        Revision::new(1),
        json!({
            "secret_ref_id": sref_locked_uuid.to_string(),
            "revocation": "local_only",
            "reason": "purge différée coffre verrouillé"
        }),
    );
    let locked_rcpt = admin1.send_command(&cmd_revoke_locked).await.unwrap();
    let expected_diag_ref = format!("secret-purge-pending:{sref_locked_uuid}");
    assert_eq!(
        locked_rcpt.result_ref.as_deref(),
        Some(expected_diag_ref.as_str()),
        "diagnostic explicite requis en cas d'échec de purge trousseau"
    );
    let mut replay_locked = cmd_revoke_locked.clone();
    replay_locked.request_id = RequestId::from_u128(next_id());
    assert_eq!(
        admin1
            .send_command(&replay_locked)
            .await
            .unwrap()
            .result_ref,
        locked_rcpt.result_ref
    );

    let alerts_resp = admin1
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(next_id()),
            query_type: "ListAlerts".to_owned(),
            project_id: Some(PROJECT_A),
            payload: into_json_map(json!({"state": "active", "blocking_only": true})),
        })
        .await
        .unwrap();
    let alerts: ListAlertsResponse = serde_json::from_value(alerts_resp.result).unwrap();
    let purge_alert = alerts
        .items
        .iter()
        .find(|a| a.alert_id == expected_diag_ref)
        .expect("alerte bloquante SECRET_PURGE_PENDING requise");
    assert!(purge_alert.blocking);
    assert_eq!(
        purge_alert.reason_code.as_deref(),
        Some("SECRET_PURGE_PENDING")
    );
    assert!(!purge_alert.message.contains(secret_val_locked));

    let db_path = data.path().join("unleash-authority.db");
    let conn = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let (pending, purge_err): (i64, Option<String>) = conn
        .query_row(
            "SELECT local_purge_pending, local_purge_error FROM secret_references WHERE secret_ref_id = ?1",
            params![sref_locked_uuid.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(pending, 1);
    assert!(
        purge_err
            .as_deref()
            .is_some_and(|e| !e.is_empty() && !e.contains(secret_val_locked))
    );
    drop(conn);

    // 3. Déverrouillage puis redémarrage du daemon : la reprise au démarrage purge automatiquement l'item.
    keyring.unlock();
    assert_eq!(keyring.status(&ref_locked).unwrap(), SecretStatus::Present);
    drop(admin1);
    handle1
        .shutdown_graceful("restart to retry pending secret purges")
        .await
        .unwrap();

    let (handle2, mut admin2) = DaemonHarness::start_with_paths_and_keyring(
        rdv.path(),
        data.path(),
        Arc::clone(&keyring) as Arc<dyn KeyringPort>,
    )
    .await;

    assert_eq!(
        keyring.status(&ref_locked).unwrap(),
        SecretStatus::Missing,
        "la reprise au démarrage doit purger automatiquement les secrets marqués local_purge_pending"
    );
    let conn = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let (pending_after, purge_err_after): (i64, Option<String>) = conn
        .query_row(
            "SELECT local_purge_pending, local_purge_error FROM secret_references WHERE secret_ref_id = ?1",
            params![sref_locked_uuid.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(pending_after, 0);
    assert_eq!(purge_err_after, None);
    drop(conn);

    let alerts_after_resp = admin2
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(next_id()),
            query_type: "ListAlerts".to_owned(),
            project_id: Some(PROJECT_A),
            payload: into_json_map(json!({"state": "active", "blocking_only": true})),
        })
        .await
        .unwrap();
    let alerts_after: ListAlertsResponse =
        serde_json::from_value(alerts_after_resp.result).unwrap();
    assert!(
        !alerts_after
            .items
            .iter()
            .any(|a| a.alert_id == expected_diag_ref),
        "l'alerte bloquante SECRET_PURGE_PENDING doit être résolue après la purge"
    );

    drop(admin2);
    handle2.shutdown_graceful("aud016 done").await.unwrap();
}
