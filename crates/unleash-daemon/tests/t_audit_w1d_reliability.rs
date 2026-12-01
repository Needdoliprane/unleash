// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration ciblés des constats d'audit W1D :
//! - `FUN-008` (`REQ-GIT-001` / `GetWorkspaceDiff`) : distinguer diff propre vide, diff réel
//!   tronqué/non tronqué, échec Git / référence absente avec diagnostic rédigé et timeout ;
//! - `FUN-009` (`REQ-CORE-001` / qualification montage local avant `SQLite` RW) ;
//! - `FUN-010` (`REQ-REC-005` / Q-12 ordonnanceur périodique 24h / hebdomadaire, redémarrage et reports).

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing,
    reason = "Tests d'intégration de fiabilité W1D sur vrai daemon et vrais sockets Unix"
)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::daemon::ScheduledBackupTickOutcome;
use unleash_daemon::{DaemonConfig, DaemonError, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{AuthorityGeneration, CommandId, DaemonMode, ProjectId, RequestId, Revision};
use unleash_platform::{
    OsFilesystemQualifier, PlatformError, SimulatedFilesystemQualifier, qualify_local_filesystem,
};
use unleash_protocol::dto::{GetWorkspaceDiffResponse, ListAlertsResponse, SearchEventsResponse};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, EventCausationKind, IpcError, ProtocolVersion,
    QueryEnvelope, QueryResponse, ReasonCode,
};
use unleash_store::store::{
    DAILY_BACKUP_INTERVAL_MS, SCHEDULED_BACKUP_DEFERRED_ALERT_ID, ScheduledBackupDeferralReason,
    SimulatedStoreMountQualifier,
};
use unleash_store::{
    BackupRetentionTier, FixedDiskSpaceProbe, StoreConfig, StoreError, StoreOpenStage, UnleashStore,
};
use unleash_testkit::{ManualClock, OwnedChild, local_test_dir};
use uuid::Uuid;

struct IdSeq(AtomicU64);

impl IdSeq {
    fn new(seed: u64) -> Self {
        Self(AtomicU64::new(seed))
    }

    fn next(&self) -> u128 {
        u128::from(self.0.fetch_add(1, Ordering::Relaxed))
    }
}

fn cmd_env(
    auth: AuthorityGeneration,
    seq: &IdSeq,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    expected_revision: Revision,
    command_type: &str,
    payload: Value,
) -> CommandEnvelope {
    let id = seq.next();
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: auth,
        actor_ref: None,
        project_id,
        aggregate_id,
        expected_revision,
        command_type: command_type.to_owned(),
        payload: serde_json::from_value(payload).unwrap(),
    }
}

fn qry_env(
    seq: &IdSeq,
    project_id: Option<ProjectId>,
    query_type: &str,
    payload: Value,
) -> QueryEnvelope {
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(seq.next()),
        query_type: query_type.to_owned(),
        project_id,
        payload: serde_json::from_value(payload).unwrap(),
    }
}

fn decode_query<T: serde::de::DeserializeOwned>(resp: QueryResponse) -> T {
    serde_json::from_value(resp.result).unwrap()
}

fn expect_remote_err<T: std::fmt::Debug>(res: Result<T, ClientError>) -> IpcError {
    match res {
        Err(ClientError::Remote(err)) => err,
        other => panic!("Erreur IPC distante attendue, reçu : {other:?}"),
    }
}

fn run_git_owned(repo: &Path, args: &[&str]) -> String {
    let child = Command::new("git")
        .args(args)
        .current_dir(repo)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut owned = OwnedChild::new(child);
    let stdout_pipe = owned.stdout.take().unwrap();
    let stderr_pipe = owned.stderr.take().unwrap();
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut std::io::BufReader::new(stdout_pipe), &mut buf).unwrap();
        buf
    });
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut std::io::BufReader::new(stderr_pipe), &mut buf).unwrap();
        buf
    });
    let status = owned.wait().unwrap();
    let stdout_bytes = out_reader.join().unwrap();
    let stderr_bytes = err_reader.join().unwrap();
    assert!(
        status.success(),
        "git {:?} échoué ({}): {}",
        args,
        status,
        String::from_utf8_lossy(&stderr_bytes)
    );
    String::from_utf8_lossy(&stdout_bytes).trim().to_owned()
}

async fn start_default_daemon(data_root: &Path, rdv_dir: &Path) -> DaemonHandle {
    fs::set_permissions(rdv_dir, PermissionsExt::from_mode(0o700)).unwrap();
    let cfg = DaemonConfig {
        data_root: Some(data_root.to_path_buf()),
        rendezvous_dir: Some(rdv_dir.to_path_buf()),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg).await.unwrap() else {
        panic!("Le daemon doit démarrer en mode Started");
    };
    handle
}

// ============================================================================
// FUN-008 : GetWorkspaceDiff distingue propre vide, modifs réelles, erreur Git
//           (référence absente / dépôt cassé) avec rédaction secrets, et timeout
// ============================================================================
#[tokio::test]
async fn fun008_get_workspace_diff_distinguishes_clean_dirty_errors_and_timeout() {
    let data = local_test_dir("w1d-f8-dat").unwrap();
    let rdv = local_test_dir("w1d-f8-rdv").unwrap();
    let repo_holder = local_test_dir("w1d-f8-repo").unwrap();
    let repo = repo_holder.path();

    run_git_owned(repo, &["init", "-b", "main"]);
    run_git_owned(repo, &["config", "user.email", "w1d@example.invalid"]);
    run_git_owned(repo, &["config", "user.name", "Unleash W1D"]);
    fs::write(repo.join("README.md"), "ligne initiale\n").unwrap();
    run_git_owned(repo, &["add", "README.md"]);
    run_git_owned(repo, &["commit", "-m", "commit initial"]);

    let canon_repo = repo.canonicalize().unwrap();
    let handle = start_default_daemon(data.path(), rdv.path()).await;
    let client_cfg = ClientConfig::new(handle.socket_path().to_path_buf(), ClientKind::Cli, "w1d");
    let mut cli = UnleashClient::connect(client_cfg).await.unwrap();
    let auth = cli.hello().authority_generation;
    let seq = IdSeq::new(0xF800_0001);
    let pid = ProjectId::from_u128(0xF800_1001);

    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(pid),
        pid.as_uuid(),
        Revision::INITIAL,
        "CreateProject",
        json!({ "name": "Projet FUN-008", "weight": 1 }),
    ))
    .await
    .unwrap();
    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(pid),
        pid.as_uuid(),
        Revision::new(1),
        "ReviseProject",
        json!({
            "name": "Projet FUN-008",
            "description": "repo git réel",
            "weight": 1,
            "primary_root_path": canon_repo.to_string_lossy(),
            "sources": [],
            "repositories": [{
                "repo_id": "repo-fun008",
                "root_path": canon_repo.to_string_lossy(),
                "default_branch": "main"
            }],
            "settings_json": {}
        }),
    ))
    .await
    .unwrap();

    // (a) Dépôt propre : diff vide explicite sans erreur ni troncature
    let clean_diff: GetWorkspaceDiffResponse = decode_query(
        cli.query(&qry_env(
            &seq,
            Some(pid),
            "GetWorkspaceDiff",
            json!({ "repo_id": "repo-fun008" }),
        ))
        .await
        .unwrap(),
    );
    assert!(
        clean_diff.entries.is_empty(),
        "Dépôt propre : entries doit être vide"
    );
    assert!(
        clean_diff.lines.is_empty(),
        "Dépôt propre : lines doit être vide"
    );
    assert!(!clean_diff.truncated);

    // (b1) Modification réelle du worktree : diff exact et non tronqué
    fs::write(repo.join("README.md"), "ligne initiale\najout réel W1D\n").unwrap();
    let dirty_diff: GetWorkspaceDiffResponse = decode_query(
        cli.query(&qry_env(
            &seq,
            Some(pid),
            "GetWorkspaceDiff",
            json!({ "repo_id": "repo-fun008" }),
        ))
        .await
        .unwrap(),
    );
    assert_eq!(dirty_diff.entries.len(), 1);
    assert!(
        dirty_diff
            .lines
            .iter()
            .any(|l| l.contains("+ajout réel W1D"))
    );
    assert!(!dirty_diff.truncated);

    // (b2) Modification volumineuse (> 512 KiB) -> truncated = true
    let big_body = "x".repeat(600 * 1024);
    fs::write(repo.join("BIG.txt"), format!("{big_body}\n")).unwrap();
    run_git_owned(repo, &["add", "BIG.txt"]);
    run_git_owned(repo, &["commit", "-m", "commit volumineux"]);
    let large_diff: GetWorkspaceDiffResponse = decode_query(
        cli.query(&qry_env(
            &seq,
            Some(pid),
            "GetWorkspaceDiff",
            json!({
                "repo_id": "repo-fun008",
                "base_ref": "HEAD~1",
                "target_ref": "HEAD",
                "page_size": 200
            }),
        ))
        .await
        .unwrap(),
    );
    assert!(
        large_diff.truncated,
        "Un diff > 512 KiB doit conserver truncated=true"
    );
    assert!(!large_diff.lines.is_empty());

    // (c1) Référence absente contenant un secret canari -> erreur explicite SourceMissing + rédaction stderr
    let canary_ref = "sk-live-canary-w1d-998877";
    let missing_ref_err = expect_remote_err(
        cli.query(&qry_env(
            &seq,
            Some(pid),
            "GetWorkspaceDiff",
            json!({
                "repo_id": "repo-fun008",
                "base_ref": canary_ref,
                "target_ref": "HEAD"
            }),
        ))
        .await,
    );
    assert_eq!(missing_ref_err.code, ErrorCode::NotFoundOrHidden);
    assert_eq!(missing_ref_err.reason_code, Some(ReasonCode::SourceMissing));
    assert!(
        !missing_ref_err.message.contains(canary_ref),
        "Le diagnostic stderr ne doit jamais fuiter le secret canari : {}",
        missing_ref_err.message
    );
    assert!(
        missing_ref_err.message.contains("[REDACTED]"),
        "Le secret canari du diagnostic stderr doit être rédigé : {}",
        missing_ref_err.message
    );

    // (c2) Dépôt cassé / .git absent -> jamais déguisé en diff propre vide !
    let git_dir = repo.join(".git");
    let git_bak = repo.join(".git.disabled");
    fs::rename(&git_dir, &git_bak).unwrap();
    let missing_git_err = expect_remote_err(
        cli.query(&qry_env(
            &seq,
            Some(pid),
            "GetWorkspaceDiff",
            json!({ "repo_id": "repo-fun008" }),
        ))
        .await,
    );
    fs::rename(&git_bak, &git_dir).unwrap();
    assert_eq!(missing_git_err.code, ErrorCode::InternalFailure);

    // (c3) .git présent mais HEAD corrompu -> erreur explicite InternalFailure ou NotFoundOrHidden
    let head_path = git_dir.join("HEAD");
    let original_head = fs::read_to_string(&head_path).unwrap();
    fs::write(&head_path, "corrupted-non-ref-head-content\n").unwrap();
    let corrupt_err = expect_remote_err(
        cli.query(&qry_env(
            &seq,
            Some(pid),
            "GetWorkspaceDiff",
            json!({ "repo_id": "repo-fun008" }),
        ))
        .await,
    );
    fs::write(&head_path, original_head).unwrap();
    assert!(
        matches!(
            corrupt_err.code,
            ErrorCode::InternalFailure | ErrorCode::NotFoundOrHidden
        ),
        "Dépôt corrompu doit retourner une erreur explicite, reçu: {corrupt_err:?}"
    );

    // (d) Timeout réel via FIFO sur référence Git bloquante -> ResourceBusy / LocalResourceExhausted
    let slow_ref = git_dir.join("refs/heads/slow-fifo");
    let mkfifo_status = Command::new("mkfifo").arg(&slow_ref).status().unwrap();
    assert!(mkfifo_status.success());
    let timeout_res = cli
        .query(&qry_env(
            &seq,
            Some(pid),
            "GetWorkspaceDiff",
            json!({
                "repo_id": "repo-fun008",
                "base_ref": "HEAD",
                "target_ref": "slow-fifo"
            }),
        ))
        .await;
    let _ = fs::remove_file(&slow_ref);
    let timeout_err = expect_remote_err(timeout_res);
    assert_eq!(timeout_err.code, ErrorCode::ResourceBusy);
    assert_eq!(
        timeout_err.reason_code,
        Some(ReasonCode::LocalResourceExhausted)
    );

    drop(cli);
    handle.shutdown_graceful("fun008 terminé").await.unwrap();
}

// ============================================================================
// FUN-009 : Qualification montage local AVANT mkdir ou ouverture SQLite RW
// ============================================================================
#[tokio::test]
async fn fun009_local_mount_qualification_rejects_network_fs_before_mkdir_or_sqlite_rw_and_allows_local()
 {
    let holder = local_test_dir("w1d-f9-holder").unwrap();
    let net_data = holder.path().join("network-data-never-created");
    let net_rdv = holder.path().join("network-rdv-never-created");

    let mut store_cfg = StoreConfig::new(&net_data);
    store_cfg.owner_uid = unleash_platform::effective_uid();
    let nfs_qualifier = SimulatedStoreMountQualifier::network("nfs", "/mnt/nfs-share");
    let store_fail = tokio::task::spawn_blocking(move || {
        UnleashStore::open_classified_with_mount_qualifier(store_cfg, &nfs_qualifier)
    })
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(store_fail.stage, StoreOpenStage::ReadOnlyPreflight);
    assert!(matches!(
        store_fail.error,
        StoreError::InvalidArgument { .. }
    ));
    assert!(
        store_fail.error.to_string().contains("nfs"),
        "L'erreur store doit nommer le FS réseau refusé : {}",
        store_fail.error
    );
    assert!(
        !net_data.exists(),
        "UnleashStore ne doit créer aucun répertoire ni base SQLite sur montage réseau"
    );

    let daemon_net_cfg = DaemonConfig {
        data_root: Some(net_data.clone()),
        rendezvous_dir: Some(net_rdv.clone()),
        ..DaemonConfig::default()
    };
    let smb_qualifier = Arc::new(SimulatedFilesystemQualifier::network(
        "smbfs",
        "/Volumes/corp-share",
    ));
    let daemon_err = UnleashDaemon::start_with_filesystem_qualifier(daemon_net_cfg, smb_qualifier)
        .await
        .unwrap_err();
    assert!(
        matches!(
            daemon_err,
            DaemonError::Platform(PlatformError::InvalidPath { .. })
        ),
        "Démarrage attendu en échec InvalidPath sur montage SMB, reçu: {daemon_err:?}"
    );
    assert!(daemon_err.to_string().contains("smbfs"));
    assert!(
        !net_data.exists(),
        "UnleashDaemon ne doit créer aucun dossier de données avant qualification montage"
    );
    assert!(
        !net_rdv.exists(),
        "UnleashDaemon ne doit créer ni rendez-vous ni verrou sur montage refusé"
    );

    let local_data = holder.path().join("qualified-local-data");
    let local_rdv = holder.path().join("qualified-local-rdv");
    fs::create_dir_all(&local_rdv).unwrap();
    fs::set_permissions(&local_rdv, PermissionsExt::from_mode(0o700)).unwrap();

    let real_mount = qualify_local_filesystem(&local_data).unwrap();
    assert!(real_mount.is_local);

    let local_cfg = DaemonConfig {
        data_root: Some(local_data.clone()),
        rendezvous_dir: Some(local_rdv.clone()),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start_with_filesystem_qualifier(
        local_cfg.clone(),
        Arc::new(OsFilesystemQualifier),
    )
    .await
    .unwrap() else {
        panic!("Le daemon doit démarrer sur un montage local qualifié");
    };
    assert!(local_data.join("unleash-authority.db").exists());
    handle.shutdown_graceful("fun009 stop 1").await.unwrap();

    let DaemonStartOutcome::Started(reopened) = UnleashDaemon::start(local_cfg).await.unwrap()
    else {
        panic!("La réouverture sur volume local qualifié doit réussir");
    };
    reopened.shutdown_graceful("fun009 stop 2").await.unwrap();
}

// ============================================================================
// FUN-010 : Ordonnanceur périodique Daily 24h / Weekly 7j, survie au reboot,
//           rotation Q-12 (7+4) et reports durables explicites
// ============================================================================
#[tokio::test]
async fn fun010_periodic_backup_scheduler_cadence_restart_rotation_and_deferrals() {
    let holder = local_test_dir("w1d-f10-sched").unwrap();
    let data1 = holder.path().join("data1");
    let rdv1 = holder.path().join("rdv1");
    fs::create_dir_all(&rdv1).unwrap();
    fs::set_permissions(&rdv1, PermissionsExt::from_mode(0o700)).unwrap();

    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let probe = Arc::new(FixedDiskSpaceProbe::new(20 * 1024 * 1024 * 1024));
    let mut cfg = DaemonConfig {
        data_root: Some(data1.clone()),
        rendezvous_dir: Some(rdv1.clone()),
        ..DaemonConfig::default()
    };
    cfg.store_overrides.clock = Some(Arc::clone(&clock) as Arc<dyn unleash_domain::ClockPort>);
    cfg.store_overrides.disk_space_probe =
        Some(Arc::clone(&probe) as Arc<dyn unleash_store::DiskSpaceProbe>);

    // 1. Démarrage T0 -> +1h pas dû -> +24h première sauvegarde Daily
    let DaemonStartOutcome::Started(h1) = UnleashDaemon::start(cfg.clone()).await.unwrap() else {
        panic!("Daemon 1 attendu démarré");
    };
    clock.advance(Duration::from_secs(3_600));
    assert!(matches!(
        h1.evaluate_scheduled_backup().await.unwrap(),
        ScheduledBackupTickOutcome::NotDue { .. }
    ));

    clock.advance(Duration::from_secs(23 * 3_600));
    let (day1_id, day1_dir) = match h1.evaluate_scheduled_backup().await.unwrap() {
        ScheduledBackupTickOutcome::Executed {
            backup_id,
            tier,
            destination_dir,
            ..
        } => {
            assert_eq!(tier, BackupRetentionTier::Daily);
            (backup_id, destination_dir)
        }
        other => panic!("Attendu Daily #1 à T0+24h, reçu {other:?}"),
    };
    assert!(day1_dir.starts_with(data1.join("backups")));
    assert!(day1_dir.exists());
    let mut validate_cfg = StoreConfig::new(&data1);
    validate_cfg.owner_uid = unleash_platform::effective_uid();
    let val_dir = day1_dir.clone();
    let val_rep =
        tokio::task::spawn_blocking(move || UnleashStore::validate_backup(&val_dir, &validate_cfg))
            .await
            .unwrap()
            .unwrap();
    assert!(val_rep.integrity_check_ok);

    // Vérifier la traçabilité événementielle via SearchEvents IPC
    let mut cli1 = UnleashClient::connect(ClientConfig::new(
        h1.socket_path().to_path_buf(),
        ClientKind::Cli,
        "f10-cli1",
    ))
    .await
    .unwrap();
    let seq = IdSeq::new(0xF100_0001);
    let ev_resp: SearchEventsResponse = decode_query(
        cli1.query(&qry_env(
            &seq,
            None,
            "SearchEvents",
            json!({ "event_type": "ScheduledBackupCompleted" }),
        ))
        .await
        .unwrap(),
    );
    assert_eq!(ev_resp.items.len(), 1);
    assert_eq!(ev_resp.items[0].causation.kind, EventCausationKind::Timer);
    drop(cli1);

    // 2. Arrêt et redémarrage avant la prochaine échéance (T0+26h) : zéro duplication
    clock.advance(Duration::from_secs(2 * 3_600));
    h1.shutdown_graceful("reboot avant échéance").await.unwrap();

    let DaemonStartOutcome::Started(h2) = UnleashDaemon::start(cfg.clone()).await.unwrap() else {
        panic!("Daemon 2 attendu démarré");
    };
    assert!(matches!(
        h2.evaluate_scheduled_backup().await.unwrap(),
        ScheduledBackupTickOutcome::NotDue { .. }
    ));
    h2.shutdown_graceful("arrêt avant T0+48h").await.unwrap();

    // 3. Avance au-delà de 48h pendant l'arrêt : rattrapage automatique au redémarrage sans doublon
    clock.advance(Duration::from_secs(22 * 3_600));
    let DaemonStartOutcome::Started(h3) = UnleashDaemon::start(cfg.clone()).await.unwrap() else {
        panic!("Daemon 3 attendu démarré");
    };
    assert!(
        matches!(
            h3.evaluate_scheduled_backup().await.unwrap(),
            ScheduledBackupTickOutcome::NotDue { .. }
        ),
        "Le rattrapage au démarrage doit déjà avoir exécuté Daily #2 sans doublon"
    );

    // 4. Jours 3..9 : jour 7 doit produire Weekly ; jours 8 et 9 produisent Daily et déclenchent rotation (7 quotidiennes gardées)
    let day_secs = u64::try_from(DAILY_BACKUP_INTERVAL_MS / 1000).unwrap();
    for day in 3_u32..=9_u32 {
        clock.advance(Duration::from_secs(day_secs));
        match h3.evaluate_scheduled_backup().await.unwrap() {
            ScheduledBackupTickOutcome::Executed { tier, .. } => {
                let expected = if day == 7 {
                    BackupRetentionTier::Weekly
                } else {
                    BackupRetentionTier::Daily
                };
                assert_eq!(tier, expected, "Palier inattendu au jour {day}");
            }
            other => panic!("Attendu sauvegarde au jour {day}, reçu {other:?}"),
        }
    }
    assert!(
        !day1_dir.exists(),
        "La 8e sauvegarde quotidienne (jour 9) doit faire tourner Q-12 et retirer l'ancienne '{day1_id}'"
    );

    // 5. Quatre paliers hebdomadaires supplémentaires (+7j chacun -> 5 weekly -> 4 conservés par rotation Q-12)
    for step in 2_u32..=5_u32 {
        clock.advance(Duration::from_secs(7 * day_secs));
        match h3.evaluate_scheduled_backup().await.unwrap() {
            ScheduledBackupTickOutcome::Executed { tier, .. } => {
                assert_eq!(tier, BackupRetentionTier::Weekly, "Semaine {step}");
            }
            other => panic!("Attendu Weekly #{step}, reçu {other:?}"),
        }
    }
    h3.shutdown_graceful("vérification Q-12").await.unwrap();

    let mut verify_cfg = StoreConfig::new(&data1);
    verify_cfg.owner_uid = unleash_platform::effective_uid();
    verify_cfg.clock = Arc::clone(&clock) as Arc<dyn unleash_domain::ClockPort>;
    let jobs = tokio::task::spawn_blocking(move || {
        let verify_store = UnleashStore::open(verify_cfg).unwrap();
        let jobs = verify_store.list_backup_jobs().unwrap();
        verify_store.shutdown().unwrap();
        jobs
    })
    .await
    .unwrap();
    let daily_count = jobs
        .iter()
        .filter(|j| j.retention_tier == BackupRetentionTier::Daily && j.state == "complete")
        .count();
    let weekly_count = jobs
        .iter()
        .filter(|j| j.retention_tier == BackupRetentionTier::Weekly && j.state == "complete")
        .count();
    assert_eq!(
        daily_count, 7,
        "Q-12 doit conserver exactement 7 quotidiennes"
    );
    assert_eq!(
        weekly_count, 4,
        "Q-12 doit conserver exactement 4 hebdomadaires"
    );

    // 6. Reports durables explicites : StorageLowSpace (< 5 GiB) puis reprise, et ReadOnlyRecovery
    let data2 = holder.path().join("data2");
    let rdv2 = holder.path().join("rdv2");
    fs::create_dir_all(&rdv2).unwrap();
    fs::set_permissions(&rdv2, PermissionsExt::from_mode(0o700)).unwrap();

    let clock2 = Arc::new(ManualClock::new(1_767_225_600_000));
    let probe2 = Arc::new(FixedDiskSpaceProbe::new(20 * 1024 * 1024 * 1024));
    let mut cfg2 = DaemonConfig {
        data_root: Some(data2.clone()),
        rendezvous_dir: Some(rdv2.clone()),
        ..DaemonConfig::default()
    };
    cfg2.store_overrides.clock = Some(Arc::clone(&clock2) as Arc<dyn unleash_domain::ClockPort>);
    cfg2.store_overrides.disk_space_probe =
        Some(Arc::clone(&probe2) as Arc<dyn unleash_store::DiskSpaceProbe>);

    let DaemonStartOutcome::Started(hd1) = UnleashDaemon::start(cfg2.clone()).await.unwrap() else {
        panic!("Daemon deferral attendu démarré");
    };
    probe2.set_bytes(3 * 1024 * 1024 * 1024); // 3 GiB < 5 GiB requis Q-12
    clock2.advance(Duration::from_secs(day_secs));
    match hd1.evaluate_scheduled_backup().await.unwrap() {
        ScheduledBackupTickOutcome::Deferred { tier, reason, .. } => {
            assert_eq!(tier, BackupRetentionTier::Daily);
            assert!(matches!(
                reason,
                ScheduledBackupDeferralReason::StorageLowSpace { .. }
            ));
        }
        other => panic!("Attendu report StorageLowSpace, reçu {other:?}"),
    }

    let mut cli2 = UnleashClient::connect(ClientConfig::new(
        hd1.socket_path().to_path_buf(),
        ClientKind::Cli,
        "f10-cli2",
    ))
    .await
    .unwrap();
    let alerts_active: ListAlertsResponse = decode_query(
        cli2.query(&qry_env(
            &seq,
            None,
            "ListAlerts",
            json!({ "state": "active" }),
        ))
        .await
        .unwrap(),
    );
    let low_alert = alerts_active
        .items
        .iter()
        .find(|a| a.alert_id == SCHEDULED_BACKUP_DEFERRED_ALERT_ID)
        .expect("Alerte durable de report attendue");
    assert_eq!(low_alert.reason_code.as_deref(), Some("STORAGE_LOW_SPACE"));

    // Rétablissement de l'espace disque -> la sauvegarde due s'exécute et résout l'alerte
    probe2.set_bytes(10 * 1024 * 1024 * 1024);
    clock2.advance(Duration::from_secs(60));
    assert!(matches!(
        hd1.evaluate_scheduled_backup().await.unwrap(),
        ScheduledBackupTickOutcome::Executed {
            tier: BackupRetentionTier::Daily,
            ..
        }
    ));
    let alerts_resolved: ListAlertsResponse = decode_query(
        cli2.query(&qry_env(
            &seq,
            None,
            "ListAlerts",
            json!({ "state": "resolved" }),
        ))
        .await
        .unwrap(),
    );
    assert!(
        alerts_resolved
            .items
            .iter()
            .any(|a| a.alert_id == SCHEDULED_BACKUP_DEFERRED_ALERT_ID),
        "L'alerte de report doit être résolue après exécution réussie"
    );
    drop(cli2);
    hd1.shutdown_graceful("préparation test ReadOnlyRecovery")
        .await
        .unwrap();

    // Basculer en ReadOnlyRecovery hors ligne, avancer +24h et redémarrer : report durable explicite
    let mut ro_cfg = StoreConfig::new(&data2);
    ro_cfg.owner_uid = unleash_platform::effective_uid();
    ro_cfg.clock = Arc::clone(&clock2) as Arc<dyn unleash_domain::ClockPort>;
    tokio::task::spawn_blocking(move || {
        let ro_store = UnleashStore::open(ro_cfg).unwrap();
        ro_store.enter_read_only_recovery().unwrap();
        ro_store.shutdown().unwrap();
    })
    .await
    .unwrap();

    clock2.advance(Duration::from_secs(day_secs));
    let DaemonStartOutcome::Started(hd2) = UnleashDaemon::start(cfg2).await.unwrap() else {
        panic!("Daemon en mode read_only_recovery attendu démarré");
    };
    assert_eq!(hd2.mode(), DaemonMode::ReadOnlyRecovery);
    match hd2.evaluate_scheduled_backup().await.unwrap() {
        ScheduledBackupTickOutcome::Deferred { reason, .. } => {
            assert_eq!(reason, ScheduledBackupDeferralReason::ReadOnlyRecovery);
        }
        other => panic!("Attendu report ReadOnlyRecovery, reçu {other:?}"),
    }

    let mut cli_ro = UnleashClient::connect(ClientConfig::new(
        hd2.socket_path().to_path_buf(),
        ClientKind::Cli,
        "f10-cli-ro",
    ))
    .await
    .unwrap();
    let ro_alerts: ListAlertsResponse = decode_query(
        cli_ro
            .query(&qry_env(
                &seq,
                None,
                "ListAlerts",
                json!({ "state": "active" }),
            ))
            .await
            .unwrap(),
    );
    let ro_alert = ro_alerts
        .items
        .iter()
        .find(|a| a.alert_id == SCHEDULED_BACKUP_DEFERRED_ALERT_ID)
        .expect("Alerte de report ReadOnlyRecovery attendue");
    assert_eq!(
        ro_alert.reason_code.as_deref(),
        Some("RECOVERY_IN_PROGRESS")
    );
    let ro_events: SearchEventsResponse = decode_query(
        cli_ro
            .query(&qry_env(
                &seq,
                None,
                "SearchEvents",
                json!({ "event_type": "ScheduledBackupDeferred" }),
            ))
            .await
            .unwrap(),
    );
    assert!(
        ro_events.items.iter().any(
            |ev| ev.payload.get("reason").and_then(Value::as_str) == Some("read_only_recovery")
        ),
        "Un événement ScheduledBackupDeferred décrivant read_only_recovery doit être journalisé"
    );

    drop(cli_ro);
    hd2.shutdown_graceful("fun010 terminé").await.unwrap();
}
