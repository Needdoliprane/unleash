// SPDX-License-Identifier: Apache-2.0
// T-F001-001 / AC-F001-001 / REQ-CORE-001
//! Rendez-vous canonique par défaut du daemon sous Linux, sans `rendezvous_dir` explicite.
//!
//! Un seul candidat, `<racine runtime>/unleash` ; une racine runtime absente ou non privée est une
//! issue de démarrage `failed_start` qui nomme le chemin refusé et sa remédiation, avant toute
//! création. La racine runtime est injectée par `DaemonConfig::runtime_root` : le contrôle ne dépend
//! pas de l'état réel de `/run/user/<uid>` sur l'hôte et ne touche jamais au rendez-vous canonique
//! d'un utilisateur réel. La composition `/run/user/<uid>` est observée par `unleash-platform` et
//! sur le binaire réel d'un hôte sans racine runtime.

#![cfg(target_os = "linux")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use unleash_daemon::{DaemonConfig, DaemonError, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::DaemonStartupIssue;
use unleash_platform::{PlatformError, effective_uid};
use unleash_testkit::local_test_dir;

/// Configuration d'un démarrage sans `rendezvous_dir` explicite, sur la racine runtime donnée.
fn default_rendezvous_config(data_root: &Path, runtime_root: Option<PathBuf>) -> DaemonConfig {
    DaemonConfig {
        data_root: Some(data_root.to_path_buf()),
        rendezvous_dir: None,
        runtime_root,
        ..DaemonConfig::default()
    }
}

/// Noms triés des entrées de `dir`.
fn sorted_entries(dir: &Path) -> std::io::Result<Vec<OsString>> {
    let mut names: Vec<OsString> = fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<Result<_, _>>()?;
    names.sort();
    Ok(names)
}

/// Démarre le daemon sans `rendezvous_dir` explicite sur `runtime_root`, exige l'issue de démarrage
/// `failed_start` avec le refus de racine runtime, et rend le message du refus.
async fn start_refused(data_root: &Path, runtime_root: &Path) -> String {
    let cfg = default_rendezvous_config(data_root, Some(runtime_root.to_path_buf()));
    let err = UnleashDaemon::start(cfg).await.unwrap_err();
    let reported = err.to_string();
    assert_eq!(
        err.startup_issue(),
        Some(DaemonStartupIssue::FailedStart),
        "issue de démarrage attendue : failed_start ; obtenu : {reported}"
    );
    let DaemonError::Platform(PlatformError::RuntimeRootUnavailable { .. }) = err else {
        panic!("attendu le refus de la racine runtime, obtenu : {reported}");
    };
    let root_text = runtime_root.display().to_string();
    let rendezvous_text = runtime_root.join("unleash").display().to_string();
    for expected in [
        root_text.as_str(),
        rendezvous_text.as_str(),
        "logind",
        "0700",
        "--rendezvous-dir",
    ] {
        assert!(
            reported.contains(expected),
            "le refus doit nommer {expected:?} : {reported}"
        );
    }
    reported
}

// T-F001-001 / AC-F001-001 / REQ-CORE-001
// Sans `rendezvous_dir` explicite, une racine runtime absente est une issue de démarrage
// `failed_start` : elle nomme le chemin refusé et sa remédiation, et rien n'est créé.
#[tokio::test]
async fn t_f001_001_missing_runtime_root_fails_start_before_any_creation() {
    let sandbox = local_test_dir("f001-rr-absent").unwrap();
    let data_root = sandbox.path().join("data");
    let runtime_root = sandbox.path().join("run-user");

    let reported = start_refused(&data_root, &runtime_root).await;
    assert!(
        reported.contains("absente"),
        "le motif du refus doit nommer l'absence : {reported}"
    );

    // Rien n'a été créé : ni racine runtime, ni rendez-vous, ni racine de données.
    assert!(
        !runtime_root.exists(),
        "la racine runtime ne doit jamais être créée"
    );
    assert!(
        !data_root.exists(),
        "aucune base ne doit être ouverte ni créée avant le refus"
    );
    assert!(
        sorted_entries(sandbox.path()).unwrap().is_empty(),
        "le refus ne doit rien créer"
    );
}

// T-F001-001 / AC-F001-001 / REQ-CORE-001
// Une racine runtime qui n'est pas privée (mode 0755) est refusée avant toute création : le
// rendez-vous n'y est pas créé et la racine de données n'est pas ouverte.
#[tokio::test]
async fn t_f001_001_non_private_runtime_root_fails_start_before_any_creation() {
    let sandbox = local_test_dir("f001-rr-shared").unwrap();
    let data_root = sandbox.path().join("data");
    let runtime_root = sandbox.path().join("run-user");
    fs::create_dir(&runtime_root).unwrap();
    fs::set_permissions(&runtime_root, PermissionsExt::from_mode(0o755)).unwrap();

    let reported = start_refused(&data_root, &runtime_root).await;
    assert!(
        reported.contains("0o755"),
        "le motif du refus doit nommer le mode observé : {reported}"
    );

    assert!(
        sorted_entries(&runtime_root).unwrap().is_empty(),
        "aucun rendez-vous ne doit être créé dans une racine non privée"
    );
    assert!(
        !data_root.exists(),
        "aucune base ne doit être ouverte ni créée avant le refus"
    );
}

// T-F001-001 / AC-F001-001 / REQ-CORE-001
// Une racine runtime qualifiée reçoit le seul rendez-vous canonique `<racine>/unleash`, privé :
// le daemon y publie son socket et ne crée rien d'autre dans la racine.
#[tokio::test]
async fn t_f001_001_qualified_runtime_root_hosts_the_single_canonical_rendezvous() {
    let sandbox = local_test_dir("f001-rr-ok").unwrap();
    let data_root = sandbox.path().join("data");
    let runtime_root = sandbox.path().join("run-user");
    fs::create_dir(&runtime_root).unwrap();
    fs::set_permissions(&runtime_root, PermissionsExt::from_mode(0o700)).unwrap();

    let cfg = default_rendezvous_config(&data_root, Some(runtime_root.clone()));
    let started = UnleashDaemon::start(cfg).await.unwrap();
    let DaemonStartOutcome::Started(handle) = started else {
        panic!("Le démarrage sur une racine runtime qualifiée doit réussir");
    };

    let rendezvous = runtime_root.join("unleash");
    let socket = rendezvous.join("daemon.sock");
    assert_eq!(
        handle.socket_path(),
        socket.as_path(),
        "le socket doit être celui du candidat unique"
    );
    let socket_meta = fs::symlink_metadata(handle.socket_path()).unwrap();
    assert!(socket_meta.file_type().is_socket());
    let meta = fs::symlink_metadata(&rendezvous).unwrap();
    assert!(meta.is_dir() && !meta.file_type().is_symlink());
    assert_eq!(meta.uid(), effective_uid());
    assert_eq!(meta.mode() & 0o7777, 0o700);
    assert_eq!(
        sorted_entries(&runtime_root).unwrap(),
        vec![OsString::from("unleash")],
        "la racine runtime ne doit recevoir que le rendez-vous"
    );

    handle.shutdown_graceful("test done").await.unwrap();
    assert_eq!(
        sorted_entries(&runtime_root).unwrap(),
        vec![OsString::from("unleash")],
        "la racine runtime ne doit toujours contenir que le rendez-vous"
    );
}
