// SPDX-License-Identifier: Apache-2.0
//! Tests de régression `AUD-UNL-003` (≡ `AUD-X-016`, arbitrage `A11 = A`) :
//! synchronisation périodique atomique `SQLite` WAL → volume persistant et hydratation fail-closed.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::match_wildcard_for_single_variants
)]

use std::fs;
use std::path::Path;

use rusqlite::Connection;
use tempfile::tempdir;
use unleash_store::persist_sync::{
    AUTHORITY_DB_FILENAME, COMPLETE_MARKER_NAME, CURRENT_LINK_NAME, HydrationOutcome,
    HydrationSourceKind, hydrate_from_persist_root, local_data_fingerprint, sync_live_snapshot,
};

fn create_wal_ledger(dir: &Path, rows: &[&str]) {
    fs::create_dir_all(dir.join("artifacts")).expect("create artifacts");
    fs::create_dir_all(dir.join("backups")).expect("create backups");
    let db_path = dir.join(AUTHORITY_DB_FILENAME);
    let conn = Connection::open(&db_path).expect("open wal db");
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = FULL;
         PRAGMA user_version = 42;
         CREATE TABLE IF NOT EXISTS ledger_items (id INTEGER PRIMARY KEY, label TEXT NOT NULL);",
    )
    .expect("init wal schema");
    for label in rows {
        conn.execute("INSERT INTO ledger_items(label) VALUES (?1)", [label])
            .expect("insert row");
    }
    // Ne pas fermer avant appel si on teste à chaud ; ici la fonction ferme proprement.
}

fn read_ledger_rows(dir: &Path) -> Vec<String> {
    let conn = Connection::open(dir.join(AUTHORITY_DB_FILENAME)).expect("open hydrated db");
    let mut stmt = conn
        .prepare("SELECT label FROM ledger_items ORDER BY id ASC")
        .expect("prepare");
    stmt.query_map([], |row| row.get::<_, String>(0))
        .expect("query")
        .map(|r| r.expect("row"))
        .collect()
}

#[test]
fn t_aud_unl_003_hot_online_backup_during_active_wal_writes_and_excludes_backups_dir() {
    let tmp = tempdir().expect("tempdir");
    let local = tmp.path().join("local");
    let persist = tmp.path().join("persist");
    let restored = tmp.path().join("restored");

    fs::create_dir_all(local.join("artifacts/sub")).expect("artifacts");
    fs::create_dir_all(local.join("backups/heavy")).expect("backups");
    fs::write(local.join("artifacts/sub/blob.txt"), b"artifact-payload").expect("write artifact");
    fs::write(local.join("backups/heavy/huge.bin"), b"never-copied").expect("write backup");

    // Garde une connexion WAL active ouverte pendant le snapshot à chaud (simule unleashd vivant).
    let live_conn = Connection::open(local.join(AUTHORITY_DB_FILENAME)).expect("open live wal");
    live_conn
        .execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             PRAGMA user_version = 7;
             CREATE TABLE ledger_items (id INTEGER PRIMARY KEY, label TEXT NOT NULL);
             INSERT INTO ledger_items(label) VALUES ('write-1'), ('write-2'), ('write-3');",
        )
        .expect("seed live wal");

    let fp1 = local_data_fingerprint(&local)
        .expect("fp1")
        .expect("some fp1");
    let out1 = sync_live_snapshot(&local, &persist, 2).expect("hot sync 1");
    assert!(out1.generation_dir.join(COMPLETE_MARKER_NAME).is_file());
    assert!(persist.join(CURRENT_LINK_NAME).exists());
    // backups/ ne doit jamais être dupliqué dans la génération.
    assert!(!out1.generation_dir.join("backups").exists());

    // Nouvelle écriture dans le WAL sans checkpoint puis 2e snapshot.
    live_conn
        .execute("INSERT INTO ledger_items(label) VALUES ('write-4')", [])
        .expect("insert write-4");
    let fp2 = local_data_fingerprint(&local)
        .expect("fp2")
        .expect("some fp2");
    assert_ne!(fp1, fp2, "WAL mutation must change local fingerprint");

    let out2 = sync_live_snapshot(&local, &persist, 2).expect("hot sync 2");
    assert_ne!(out1.generation_name, out2.generation_name);

    // Simule un SIGKILL brutal : on lâche `live_conn` sans checkpoint, puis on hydrate un emptyDir vierge.
    drop(live_conn);
    let outcome = hydrate_from_persist_root(&persist, &restored).expect("hydrate");
    match outcome {
        HydrationOutcome::Restored {
            source_kind,
            db_sha256,
            ..
        } => {
            assert_eq!(source_kind, HydrationSourceKind::CurrentSymlink);
            assert_eq!(db_sha256, out2.db_sha256);
        }
        other => panic!("expected Restored from CurrentSymlink, got {other:?}"),
    }
    assert_eq!(
        read_ledger_rows(&restored),
        vec!["write-1", "write-2", "write-3", "write-4"]
    );
    assert_eq!(
        fs::read(restored.join("artifacts/sub/blob.txt")).expect("read restored artifact"),
        b"artifact-payload"
    );
}

#[test]
fn t_aud_unl_003_corrupt_current_falls_back_to_previous_verified_generation() {
    let tmp = tempdir().expect("tempdir");
    let local = tmp.path().join("local");
    let persist = tmp.path().join("persist");
    let restored = tmp.path().join("restored");

    create_wal_ledger(&local, &["gen1-a", "gen1-b"]);
    let g1 = sync_live_snapshot(&local, &persist, 2).expect("sync g1");

    {
        let conn = Connection::open(local.join(AUTHORITY_DB_FILENAME)).expect("open");
        conn.execute("INSERT INTO ledger_items(label) VALUES ('gen2-c')", [])
            .expect("insert");
    }
    let g2 = sync_live_snapshot(&local, &persist, 2).expect("sync g2");

    // Corrompt la génération pointée par `current` (g2) : le démarrage doit basculer sur g1 intègre.
    fs::write(g2.generation_dir.join(AUTHORITY_DB_FILENAME), b"corrupted").expect("corrupt g2");

    let outcome = hydrate_from_persist_root(&persist, &restored).expect("fallback to g1");
    match outcome {
        HydrationOutcome::Restored {
            source_kind,
            db_sha256,
            ..
        } => {
            assert_eq!(source_kind, HydrationSourceKind::CompleteGenerationFallback);
            assert_eq!(db_sha256, g1.db_sha256);
        }
        other => panic!("expected CompleteGenerationFallback, got {other:?}"),
    }
    assert_eq!(read_ledger_rows(&restored), vec!["gen1-a", "gen1-b"]);
}

#[test]
#[cfg(unix)]
fn astra_136_rotation_keeps_a_verified_fallback_after_two_corrupt_generations() {
    use std::os::unix::fs::symlink;
    use unleash_domain::DaemonInstanceId;
    use unleash_store::{StoreConfig, UnleashStore};

    let tmp = unleash_testkit::local_test_dir("astra-136").unwrap();
    let local = tmp.path().join("local");
    let persist = tmp.path().join("persist");
    let restored = tmp.path().join("restored");
    let store = UnleashStore::open(StoreConfig::new(&local)).unwrap();
    let advance = |epoch: u128| {
        let (_, previous, entered) = store
            .enter_daemon_recovery(
                &format!("boot-astra-136-{epoch}"),
                DaemonInstanceId::from_u128(epoch),
            )
            .unwrap();
        store
            .finish_daemon_recovery(previous, entered.event_id, Vec::new())
            .unwrap();
    };

    advance(1);
    let g1 = sync_live_snapshot(&local, &persist, 2).unwrap();
    advance(2);
    let g2 = sync_live_snapshot(&local, &persist, 2).unwrap();
    let g1_path = persist.join("gen-000000000000001-1-000001");
    let g2_path = persist.join("gen-999999999999999-1-000001");
    fs::rename(&g1.generation_dir, &g1_path).unwrap();
    fs::rename(&g2.generation_dir, &g2_path).unwrap();
    let current = persist.join(CURRENT_LINK_NAME);
    fs::remove_file(&current).unwrap();
    symlink(g2_path.file_name().unwrap(), current).unwrap();
    fs::write(g2_path.join(AUTHORITY_DB_FILENAME), b"corrupt snapshot g2").unwrap();
    assert!(g2_path.join(COMPLETE_MARKER_NAME).is_file());

    advance(3);
    let g3 = sync_live_snapshot(&local, &persist, 2).unwrap();
    fs::write(
        g3.generation_dir.join(AUTHORITY_DB_FILENAME),
        b"corrupt snapshot g3",
    )
    .unwrap();
    let actual = hydrate_from_persist_root(&persist, &restored);
    let HydrationOutcome::Restored {
        source_dir,
        source_kind,
        db_sha256,
    } = actual.expect("rotation must retain a recoverable generation")
    else {
        panic!("expected a restored generation");
    };
    assert_eq!(source_dir, g1_path);
    assert_eq!(source_kind, HydrationSourceKind::CompleteGenerationFallback);
    assert_eq!(db_sha256, g1.db_sha256);
}

#[test]
fn t_aud_unl_003_orphan_data_old_recovered_after_legacy_mv_crash() {
    let tmp = tempdir().expect("tempdir");
    let persist = tmp.path().join("persist");
    let restored = tmp.path().join("restored");

    // Simule exactement le PoC AUD-UNL-003 : kill -KILL entre `mv data data.old` et `mv data.next data`.
    let orphan_old = persist.join("data.old.39710");
    let orphan_next = persist.join("data.next.39710");
    create_wal_ledger(&orphan_old, &["legacy-row-1", "legacy-row-2"]);
    fs::create_dir_all(&orphan_next).expect("incomplete next");
    fs::write(orphan_next.join(AUTHORITY_DB_FILENAME), b"truncated").expect("truncated next");

    let outcome = hydrate_from_persist_root(&persist, &restored).expect("recover orphan_old");
    match outcome {
        HydrationOutcome::Restored {
            source_dir,
            source_kind,
            ..
        } => {
            assert_eq!(source_kind, HydrationSourceKind::LegacyOrphanDir);
            assert_eq!(source_dir, orphan_old);
        }
        other => panic!("expected LegacyOrphanDir, got {other:?}"),
    }
    assert_eq!(
        read_ledger_rows(&restored),
        vec!["legacy-row-1", "legacy-row-2"]
    );
}

#[test]
fn t_aud_unl_003_fail_closed_never_hydrates_empty_when_all_persist_candidates_corrupt() {
    let tmp = tempdir().expect("tempdir");
    let persist = tmp.path().join("persist");
    let restored = tmp.path().join("restored");

    let corrupt_gen = persist.join("gen-000000000000001-1-000001");
    fs::create_dir_all(&corrupt_gen).expect("mkdir");
    fs::write(corrupt_gen.join(AUTHORITY_DB_FILENAME), b"not-a-sqlite-db").expect("write");

    let err = hydrate_from_persist_root(&persist, &restored)
        .expect_err("must fail closed instead of booting empty ledger");
    assert!(
        err.to_string().contains("fail-closed"),
        "unexpected error: {err}"
    );
}

#[test]
fn t_aud_unl_003_fresh_empty_persist_root_allows_clean_bootstrap() {
    let tmp = tempdir().expect("tempdir");
    let persist = tmp.path().join("persist");
    let restored = tmp.path().join("restored");
    fs::create_dir_all(persist.join("backups")).expect("backups dir only");

    let outcome = hydrate_from_persist_root(&persist, &restored).expect("fresh empty");
    assert_eq!(outcome, HydrationOutcome::FreshEmpty);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario complet ASTRA-135 (publication, suppression, altération même taille, hydratation interrompue)"
)]
fn t_astra_135_persist_sync_verifies_catalog_objects_on_publish_fallback_and_interrupted_hydration()
{
    use unleash_domain::{DaemonInstanceId, Sha256Digest};
    use unleash_store::{
        PrepareObjectRequest, PublishObjectReferenceRequest, StoreConfig, UnleashStore,
    };

    let tmp = unleash_testkit::local_test_dir("astra-135").unwrap();
    let local = tmp.path().join("local");
    let persist = tmp.path().join("persist");
    let store = UnleashStore::open(StoreConfig::new(&local)).unwrap();

    let payload_a = b"astra-135-live-object-alpha-payload-0001";
    let payload_b = b"astra-135-live-object-beta-payload-00002";
    let publish_obj = |bytes: &[u8], owner: &str| -> (Sha256Digest, String) {
        let hash = Sha256Digest::from_bytes(bytes);
        let handle = store
            .prepare_object(PrepareObjectRequest {
                object_hash: hash,
                byte_length: bytes.len() as u64,
                media_type: "text/plain".to_owned(),
                owner_kind: "evidence".to_owned(),
                owner_id: owner.to_owned(),
            })
            .unwrap();
        store.write_prepared_object_bytes(&handle, bytes).unwrap();
        store
            .publish_object_reference(PublishObjectReferenceRequest {
                object_hash: hash,
                pin_id: handle.pin_id,
                object_generation: handle.object_generation,
                owner_kind: "evidence".to_owned(),
                owner_id: owner.to_owned(),
                source_field: "body".to_owned(),
            })
            .unwrap();
        (hash, handle.relative_path)
    };
    let (hash_a, rel_a) = publish_obj(payload_a, "astra-135-a");
    let (_hash_b, rel_b) = publish_obj(payload_b, "astra-135-b");

    // 1) Génération 1 intègre, puis génération 2 (époque avancée) contenant les mêmes objets.
    let g1 = sync_live_snapshot(&local, &persist, 3).expect("sync g1 intègre");
    let (_, prev, ev) = store
        .enter_daemon_recovery("boot-astra-135-2", DaemonInstanceId::from_u128(0x1352))
        .unwrap();
    store
        .finish_daemon_recovery(prev, ev.event_id, Vec::new())
        .unwrap();
    let g2 = sync_live_snapshot(&local, &persist, 3).expect("sync g2 intègre");

    // 2) Hydratation nominale depuis g2 intègre -> lit les octets exacts des deux objets.
    let restored_ok = tmp.path().join("restored-ok");
    let out_ok = hydrate_from_persist_root(&persist, &restored_ok).unwrap();
    assert!(matches!(
        out_ok,
        HydrationOutcome::Restored {
            source_kind: HydrationSourceKind::CurrentSymlink,
            ref db_sha256,
            ..
        } if db_sha256 == &g2.db_sha256
    ));
    assert_eq!(
        fs::read(restored_ok.join("artifacts").join(&rel_a)).unwrap(),
        payload_a
    );
    assert_eq!(
        fs::read(restored_ok.join("artifacts").join(&rel_b)).unwrap(),
        payload_b
    );

    // 3) Sur g2 (base SQLite + COMPLETE.json intacts), supprimer l'objet A -> repli sur g1.
    let g2_obj_a = g2.generation_dir.join("artifacts").join(&rel_a);
    let saved_a = fs::read(&g2_obj_a).unwrap();
    fs::remove_file(&g2_obj_a).unwrap();
    let restored_missing = tmp.path().join("restored-missing");
    let out_missing = hydrate_from_persist_root(&persist, &restored_missing).unwrap();
    assert!(matches!(
        out_missing,
        HydrationOutcome::Restored {
            source_kind: HydrationSourceKind::CompleteGenerationFallback,
            ref db_sha256,
            ..
        } if db_sha256 == &g1.db_sha256
    ));
    assert_eq!(
        fs::read(restored_missing.join("artifacts").join(&rel_a)).unwrap(),
        payload_a
    );

    // 4) Sur g2, remplacer l'objet A par un contenu corrompu de MÊME TAILLE -> repli sur g1.
    let mut tampered = saved_a.clone();
    if let Some(first) = tampered.first_mut() {
        *first ^= 0xFF;
    }
    assert_eq!(tampered.len(), saved_a.len());
    fs::write(&g2_obj_a, &tampered).unwrap();
    let restored_corrupt = tmp.path().join("restored-corrupt");
    let out_corrupt = hydrate_from_persist_root(&persist, &restored_corrupt).unwrap();
    assert!(matches!(
        out_corrupt,
        HydrationOutcome::Restored {
            source_kind: HydrationSourceKind::CompleteGenerationFallback,
            ref db_sha256,
            ..
        } if db_sha256 == &g1.db_sha256
    ));
    assert_eq!(
        fs::read(restored_corrupt.join("artifacts").join(&rel_a)).unwrap(),
        payload_a
    );

    // 5) Si g1 est également corrompue -> refus fail-closed, aucune base installée sur le disque local.
    let g1_obj_a = g1.generation_dir.join("artifacts").join(&rel_a);
    fs::write(&g1_obj_a, &tampered).unwrap();
    let restored_none = tmp.path().join("restored-none");
    assert!(hydrate_from_persist_root(&persist, &restored_none).is_err());
    assert!(
        !restored_none.join(AUTHORITY_DB_FILENAME).exists(),
        "une hydratation refusée ne doit jamais installer unleash-authority.db"
    );

    // 6) Restaurer g2 intacte et simuler une coupure entre deux objets (seul objet A déjà présent
    //    sans unleash-authority.db) -> la reprise termine proprement avec les deux objets vérifiés.
    fs::write(&g2_obj_a, &saved_a).unwrap();
    let restored_interrupted = tmp.path().join("restored-interrupted");
    let partial_a = restored_interrupted.join("artifacts").join(&rel_a);
    fs::create_dir_all(partial_a.parent().unwrap()).unwrap();
    fs::write(&partial_a, payload_a).unwrap();
    let out_resume = hydrate_from_persist_root(&persist, &restored_interrupted).unwrap();
    assert!(matches!(out_resume, HydrationOutcome::Restored { .. }));
    assert_eq!(
        fs::read(restored_interrupted.join("artifacts").join(&rel_b)).unwrap(),
        payload_b
    );

    // 7) Si un objet local est corrompu avant publication -> sync_live_snapshot refuse avant COMPLETE.json/current.
    let local_obj_a = local.join("artifacts").join(&rel_a);
    fs::write(&local_obj_a, &tampered).unwrap();
    let pub_err = sync_live_snapshot(&local, &persist, 3)
        .expect_err("la publication doit refuser un objet corrompu avant d'avancer current");
    assert!(
        pub_err.to_string().contains("SHA-256")
            || pub_err.to_string().contains(&hash_a.as_prefixed_str()),
        "erreur inattendue: {pub_err}"
    );
}

#[test]
#[cfg(unix)]
fn t_m193_forked_local_ledger_precheck_fails_fast_before_copying_artifacts() {
    use std::os::unix::fs::PermissionsExt;
    use unleash_domain::DaemonInstanceId;
    use unleash_store::{StoreConfig, StoreError, UnleashStore};

    let tmp = unleash_testkit::local_test_dir("m193-fork-fast").unwrap();
    let local_a = tmp.path().join("local-a");
    let local_b = tmp.path().join("local-b");
    let persist = tmp.path().join("persist");

    let store_a = UnleashStore::open(StoreConfig::new(&local_a)).unwrap();
    let advance = |store: &UnleashStore, label: &str, inst: u128| {
        let (_, prev, entered) = store
            .enter_daemon_recovery(label, DaemonInstanceId::from_u128(inst))
            .unwrap();
        store
            .finish_daemon_recovery(prev, entered.event_id, Vec::new())
            .unwrap();
    };
    advance(&store_a, "m193-boot-0", 10);
    let _g1 = sync_live_snapshot(&local_a, &persist, 2).unwrap();

    // Pod B hydrate gen1 avant l'arrêt final de Pod A.
    let _ = hydrate_from_persist_root(&persist, &local_b).unwrap();

    // Pod A avance et publie gen2 sur persist.
    advance(&store_a, "m193-pod-a-final", 11);
    let _g2 = sync_live_snapshot(&local_a, &persist, 2).unwrap();
    drop(store_a);

    // Pod B ouvre local_b et avance indépendamment -> fork de ledger au même rang.
    let store_b = UnleashStore::open(StoreConfig::new(&local_b)).unwrap();
    advance(&store_b, "m193-pod-b-diverge", 22);
    drop(store_b);

    // Place un fichier non lisible (0000) dans local_b/artifacts : si sync_live_snapshot copie
    // la base + artifacts avant de vérifier la lignée/filiation, il échoue en StoreError::Io
    // au lieu de rejeter immédiatement en StoreError::StaleFence sans I/O NFS.
    let sentinel = local_b.join("artifacts/m193-unreadable.bin");
    fs::create_dir_all(sentinel.parent().unwrap()).unwrap();
    fs::write(&sentinel, b"must-not-be-read-on-fork").unwrap();
    fs::set_permissions(&sentinel, fs::Permissions::from_mode(0o000)).unwrap();

    let err = sync_live_snapshot(&local_b, &persist, 2);
    let _ = fs::set_permissions(&sentinel, fs::Permissions::from_mode(0o600));

    match err {
        Err(StoreError::StaleFence { message, .. }) => {
            assert!(
                message.contains("fork"),
                "attendu un message de fork de ledger, reçu : {message}"
            );
        }
        other => panic!(
            "attendu StoreError::StaleFence en pré-contrôle avant copie artifacts, reçu : {other:?}"
        ),
    }
}

#[test]
fn t_m193_writer_lock_serializes_pod_handoff_and_prevents_hydration_fork() {
    use std::time::Duration;
    use unleash_domain::DaemonInstanceId;
    use unleash_store::persist_sync::{
        acquire_persist_writer_lock, hydrate_from_persist_root_with_timeout,
    };
    use unleash_store::{StoreConfig, StoreError, UnleashStore};

    let tmp = unleash_testkit::local_test_dir("m193-writer-lock").unwrap();
    let local_a = tmp.path().join("local-a");
    let local_b = tmp.path().join("local-b");
    let persist = tmp.path().join("persist");

    let store_a = UnleashStore::open(StoreConfig::new(&local_a)).unwrap();
    let (_, prev0, entered0) = store_a
        .enter_daemon_recovery("m193-lock-0", DaemonInstanceId::from_u128(1))
        .unwrap();
    store_a
        .finish_daemon_recovery(prev0, entered0.event_id, Vec::new())
        .unwrap();

    // Pod A détient `.writer.lock` pendant toute sa vie (y compris `final_sync`).
    let writer_lock_a = acquire_persist_writer_lock(&persist, Duration::from_secs(2)).unwrap();
    let _g1 = sync_live_snapshot(&local_a, &persist, 2).unwrap();

    // Tant que Pod A détient `.writer.lock`, une hydratation à court délai refuse fail-closed (StorageBusy).
    let busy_err =
        hydrate_from_persist_root_with_timeout(&persist, &local_b, Duration::from_millis(120))
            .expect_err(
                "hydrate doit attendre ou échouer StorageBusy tant que Pod A détient .writer.lock",
            );
    assert!(
        matches!(busy_err, StoreError::StorageBusy(_)),
        "attendu StoreError::StorageBusy, reçu : {busy_err:?}"
    );

    // Simule la bascule Pod A -> Pod B : Pod B démarre son hydratation pendant que Pod A effectue
    // sa dernière écriture + final_sync puis relâche `.writer.lock`.
    let persist_for_b = persist.clone();
    let local_b_thread = local_b.clone();
    let pod_b_handle = std::thread::spawn(move || {
        hydrate_from_persist_root_with_timeout(
            &persist_for_b,
            &local_b_thread,
            Duration::from_secs(5),
        )
    });

    std::thread::sleep(Duration::from_millis(150));
    let (_, prev1, entered1) = store_a
        .enter_daemon_recovery("m193-lock-final", DaemonInstanceId::from_u128(2))
        .unwrap();
    store_a
        .finish_daemon_recovery(prev1, entered1.event_id, Vec::new())
        .unwrap();
    let g2 = sync_live_snapshot(&local_a, &persist, 2).unwrap();
    drop(store_a);
    drop(writer_lock_a);

    let outcome = pod_b_handle
        .join()
        .expect("join pod B")
        .expect("pod B hydrate after pod A releases lock");
    match outcome {
        HydrationOutcome::Restored { db_sha256, .. } => {
            assert_eq!(
                db_sha256, g2.db_sha256,
                "Pod B doit hydrater la génération finale g2 de Pod A (zéro fork)"
            );
        }
        other => panic!("attendu Restored(g2), reçu : {other:?}"),
    }

    // Pod B peut maintenant ouvrir local_b, avancer et synchroniser sur `persist` sans aucun fork !
    let store_b = UnleashStore::open(StoreConfig::new(&local_b)).unwrap();
    let (_, prev2, entered2) = store_b
        .enter_daemon_recovery("m193-pod-b-boot", DaemonInstanceId::from_u128(3))
        .unwrap();
    store_b
        .finish_daemon_recovery(prev2, entered2.event_id, Vec::new())
        .unwrap();
    let _g3 = sync_live_snapshot(&local_b, &persist, 2).expect("Pod B sync sans fork");
}
