// SPDX-License-Identifier: Apache-2.0
//! Snapshot K8s sur disque local : monotonie atomique, reprise idempotente et restauration en flux `< 128 MiB`.

#![expect(
    clippy::unwrap_used,
    reason = "Tests d'intégration déterministes snapshot K8s"
)]

use std::{
    fs,
    io::{BufRead, BufReader},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use unleash_testkit::{OwnedChild, local_test_dir};

fn run_restore_bounded(data: &Path, pvc: &Path, timeout: Duration) -> std::io::Result<bool> {
    let mut child = OwnedChild::new(
        Command::new(env!("CARGO_BIN_EXE_unleashd"))
            .arg("--data-root")
            .arg(data)
            .arg("--restore-snapshot-from")
            .arg(pvc)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.success());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "restore-snapshot-from timed out",
            ));
        }
        thread::sleep(Duration::from_millis(15));
    }
}

fn read_lineage(root: &Path) -> (String, String, i64, i64) {
    let conn = rusqlite::Connection::open_with_flags(
        root.join("unleash-authority.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let (auth, stream, epoch): (String, String, i64) = conn
        .query_row(
            "SELECT authority_generation, stream_id, daemon_epoch FROM daemon_state WHERE singleton = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let seq: i64 = conn
        .query_row("SELECT COALESCE(MAX(sequence), 0) FROM events", [], |r| {
            r.get(0)
        })
        .unwrap();
    (auth, stream, epoch, seq)
}

#[test]
fn t_f002_snapshot_monotonic_rejects_stale_producer_and_preserves_newer_epoch() {
    let root_a = local_test_dir("mono-a").unwrap();
    let root_b = local_test_dir("mono-b").unwrap();
    let root_c = local_test_dir("mono-c").unwrap();
    let pvc = local_test_dir("mono-pvc").unwrap();
    let boot = unleash_platform::current_boot_identity().unwrap();

    // Producteur A : ouvre et termine une récupération -> (epoch=1, seq=2), publie sur PVC.
    let store_a =
        unleash_store::UnleashStore::open(unleash_store::StoreConfig::new(root_a.path())).unwrap();
    let (_, prev_a, ev_a) = store_a
        .enter_daemon_recovery(
            boot.as_str(),
            unleash_domain::DaemonInstanceId::from_uuid(uuid::Uuid::from_u128(0xA001)),
        )
        .unwrap();
    store_a
        .finish_daemon_recovery(prev_a, ev_a.event_id, Vec::new())
        .unwrap();
    store_a.shutdown().unwrap();
    let (_, _, epoch_a, seq_a) = read_lineage(root_a.path());
    assert_eq!((epoch_a, seq_a), (1, 2));
    unleash_store::backup::publish_snapshot(root_a.path(), pvc.path()).unwrap();

    // Producteur B : restaure (1, 2), ouvre une nouvelle époque -> (epoch=2, seq=4) et publie.
    unleash_store::backup::restore_snapshot(root_b.path(), pvc.path()).unwrap();
    let store_b =
        unleash_store::UnleashStore::open(unleash_store::StoreConfig::new(root_b.path())).unwrap();
    let (_, prev_b, ev_b) = store_b
        .enter_daemon_recovery(
            boot.as_str(),
            unleash_domain::DaemonInstanceId::from_uuid(uuid::Uuid::from_u128(0xB002)),
        )
        .unwrap();
    store_b
        .finish_daemon_recovery(prev_b, ev_b.event_id, Vec::new())
        .unwrap();
    store_b.shutdown().unwrap();
    let (_, _, epoch_b, seq_b) = read_lineage(root_b.path());
    assert_eq!((epoch_b, seq_b), (2, 4));
    unleash_store::backup::publish_snapshot(root_b.path(), pvc.path()).unwrap();

    // Ancien producteur A tente de republier (1, 2) -> DOIT être refusé (StaleFence) !
    let stale_err = unleash_store::backup::publish_snapshot(root_a.path(), pvc.path())
        .expect_err("stale producer (1, 2) must NEVER overwrite published (2, 4)");
    assert!(
        matches!(stale_err, unleash_store::StoreError::StaleFence { .. }),
        "expected StaleFence, got {stale_err:?}"
    );
    // Republier exactement (2, 4) sans progression -> refusé comme inchangé, distinct d'un recul.
    let equal_err = unleash_store::backup::publish_snapshot(root_b.path(), pvc.path())
        .expect_err("equal (2, 4) must not overwrite existing (2, 4)");
    assert!(matches!(
        equal_err,
        unleash_store::StoreError::SnapshotUnchanged
    ));

    // Restauration finale C -> retrouve intact (epoch=2, seq=4).
    unleash_store::backup::restore_snapshot(root_c.path(), pvc.path()).unwrap();
    let (_, _, final_epoch, final_seq) = read_lineage(root_c.path());
    assert_eq!((final_epoch, final_seq), (2, 4));
}

#[test]
fn t_f002_snapshot_survives_kill_and_refuses_incomplete_storage() {
    let rdv = local_test_dir("snap-r").unwrap();
    unleash_store::fs_sync::set_dir_permissions_0700(rdv.path()).unwrap();
    let local = local_test_dir("snap-d").unwrap();
    let pvc = local_test_dir("snap-p").unwrap();
    let next = local_test_dir("snap-n").unwrap();
    let timeout = Duration::from_secs(30);
    assert!(run_restore_bounded(local.path(), pvc.path(), timeout).unwrap());
    let store =
        unleash_store::UnleashStore::open(unleash_store::StoreConfig::new(local.path())).unwrap();
    let bytes = b"snapshot witness";
    let obj = store
        .prepare_object(unleash_store::PrepareObjectRequest {
            object_hash: unleash_domain::Sha256Digest::from_bytes(bytes),
            byte_length: bytes.len() as u64,
            media_type: "text/plain".into(),
            owner_kind: "snapshot_test".into(),
            owner_id: "one".into(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&obj, bytes).unwrap();
    store
        .publish_object_reference(unleash_store::PublishObjectReferenceRequest {
            pin_id: obj.pin_id,
            object_hash: obj.object_hash,
            object_generation: obj.object_generation,
            owner_kind: "snapshot_test".into(),
            owner_id: "one".into(),
            source_field: "evidence".into(),
        })
        .unwrap();
    store.shutdown().unwrap();
    let mut child = OwnedChild::new(
        Command::new(env!("CARGO_BIN_EXE_unleashd"))
            .arg("--data-root")
            .arg(local.path())
            .arg("--rendezvous-dir")
            .arg(rdv.path())
            .arg("--snapshot-dir")
            .arg(pvc.path())
            .arg("--foreground")
            .spawn()
            .unwrap(),
    );
    let published = pvc.path().join("data/db.sqlite");
    let deadline = Instant::now() + Duration::from_secs(15);
    while !published.exists() {
        assert!(child.try_wait().unwrap().is_none() && Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    fs::write(published.with_extension("next"), b"incomplete").unwrap();
    assert!(run_restore_bounded(next.path(), pvc.path(), timeout).unwrap());
    // Crash de l'init après le renommage du ledger et avant sa sortie -> reprise idempotente.
    assert!(run_restore_bounded(next.path(), pvc.path(), timeout).unwrap());
    let (auth_l, stream_l, _, _) = read_lineage(local.path());
    let (auth_n, stream_n, _, _) = read_lineage(next.path());
    assert_eq!((auth_l, stream_l), (auth_n, stream_n));
    assert_eq!(
        fs::read(next.path().join("artifacts").join(&obj.relative_path)).unwrap(),
        bytes
    );
    let copied = next.path().join("unleash-authority.db");
    fs::write(&copied, b"local changes").unwrap();
    assert!(!run_restore_bounded(next.path(), pvc.path(), timeout).unwrap());
    assert_eq!(fs::read(copied).unwrap(), b"local changes");
    let blank = local_test_dir("snap-b").unwrap();
    let original = fs::read(&published).unwrap();
    fs::remove_file(local.path().join("artifacts").join(&obj.relative_path)).unwrap();
    assert!(unleash_store::backup::publish_snapshot(local.path(), pvc.path()).is_err());
    assert_eq!(original, fs::read(&published).unwrap());
    fs::remove_file(pvc.path().join("data/objects").join(&obj.relative_path)).unwrap();
    assert!(!run_restore_bounded(blank.path(), pvc.path(), timeout).unwrap());
    for corrupt in [b"corrupt".as_slice(), b""] {
        fs::write(&published, corrupt).unwrap();
        assert!(!run_restore_bounded(blank.path(), pvc.path(), timeout).unwrap());
    }
    fs::remove_file(published).unwrap();
    assert!(!run_restore_bounded(blank.path(), pvc.path(), timeout).unwrap());
    assert!(!blank.path().join("unleash-authority.db").exists());
}

// OPUS-106 : seul un instantané inchangé est ignoré ; tout autre refus (ici une lignée
// divergente) fait échouer l'arrêt au lieu d'être avalé, et le volume publié reste intact.
#[test]
fn t_opus_106_snapshot_dir_refused_publication_fails_shutdown() {
    let foreign = local_test_dir("o106-f").unwrap();
    let local = local_test_dir("o106-d").unwrap();
    let pvc = local_test_dir("o106-p").unwrap();
    let rdv = local_test_dir("o106-r").unwrap();
    unleash_store::fs_sync::set_dir_permissions_0700(rdv.path()).unwrap();
    unleash_store::UnleashStore::open(unleash_store::StoreConfig::new(foreign.path()))
        .unwrap()
        .shutdown()
        .unwrap();
    unleash_store::backup::publish_snapshot(foreign.path(), pvc.path()).unwrap();
    let published = pvc.path().join("data/db.sqlite");
    let original = fs::read(&published).unwrap();

    let mut child = OwnedChild::new(
        Command::new(env!("CARGO_BIN_EXE_unleashd"))
            .arg("--data-root")
            .arg(local.path())
            .arg("--rendezvous-dir")
            .arg(rdv.path())
            .arg("--snapshot-dir")
            .arg(pvc.path())
            .args(["--foreground", "--ready-json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut ready = String::new();
    stdout.read_line(&mut ready).unwrap();
    assert!(
        ready.contains("\"ready\""),
        "ligne prête attendue : {ready:?}"
    );
    // Le gestionnaire SIGTERM s'arme au premier poll de l'arrêt, parfois après le premier tick.
    thread::sleep(Duration::from_secs(2));
    assert!(
        child.try_wait().unwrap().is_none(),
        "unleashd arrêté avant SIGTERM"
    );
    let signal = Command::new("/bin/kill")
        .arg("-TERM")
        .arg(child.id().to_string())
        .status()
        .unwrap();
    assert!(signal.success());
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "unleashd non arrêté après SIGTERM"
        );
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(
        status.code(),
        Some(1),
        "publication refusée (lignée divergente) masquée à l'arrêt : {status}"
    );
    assert_eq!(fs::read(&published).unwrap(), original);
}

// Darwin reports the child process's peak RSS in bytes with /usr/bin/time -l.
#[cfg(target_os = "macos")]
#[test]
fn t_f002_snapshot_large_object_fits_init_memory_limit() {
    use sha2::{Digest, Sha256};

    let local = local_test_dir("snap-l").unwrap();
    let pvc = local_test_dir("snap-p").unwrap();
    let next = local_test_dir("snap-n").unwrap();
    let store =
        unleash_store::UnleashStore::open(unleash_store::StoreConfig::new(local.path())).unwrap();
    let bytes = vec![0x5a; 160 * 1024 * 1024];
    let obj = store
        .prepare_object(unleash_store::PrepareObjectRequest {
            object_hash: unleash_domain::Sha256Digest::from_bytes(&bytes),
            byte_length: bytes.len() as u64,
            media_type: "application/octet-stream".into(),
            owner_kind: "snapshot_test".into(),
            owner_id: "large".into(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&obj, &bytes).unwrap();
    drop(bytes);
    store.shutdown().unwrap();
    unleash_store::backup::publish_snapshot(local.path(), pvc.path()).unwrap();
    let output = Command::new("/usr/bin/time")
        .args(["-l", env!("CARGO_BIN_EXE_unleashd"), "--data-root"])
        .arg(next.path())
        .arg("--restore-snapshot-from")
        .arg(pvc.path())
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rss = String::from_utf8_lossy(&output.stderr)
        .lines()
        .find_map(|line| line.trim().strip_suffix("maximum resident set size"))
        .unwrap()
        .trim()
        .parse::<u64>()
        .unwrap();
    assert!(rss < 128 * 1024 * 1024, "restore peak RSS: {rss} bytes");
    let mut hash = Sha256::new();
    let mut restored =
        fs::File::open(next.path().join("artifacts").join(obj.relative_path)).unwrap();
    std::io::copy(&mut restored, &mut hash).unwrap();
    assert_eq!(
        unleash_domain::Sha256Digest::from_raw_bytes(hash.finalize().into()),
        obj.object_hash
    );
}
