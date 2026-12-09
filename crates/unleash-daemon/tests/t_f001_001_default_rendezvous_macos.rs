// SPDX-License-Identifier: Apache-2.0
// T-F001-001 / AC-F001-001 / REQ-CORE-001
//! Témoin du démarrage réel de `unleashd` sans `--rendezvous-dir` sous macOS : le candidat canonique
//! par défaut (répertoire temporaire Darwin par utilisateur) est inchangé, le daemon y publie son
//! socket et le verrou d'autorité par défaut vise le même rendez-vous.
//!
//! Contrôle natif macOS, ignoré par défaut : il écrit dans le rendez-vous canonique réel de
//! l'utilisateur qui l'exécute et exige qu'aucun rendez-vous canonique ne préexiste (un démon peut
//! le tenir). Lancement explicite :
//!
//! ```text
//! cargo test -p unleash-daemon --test t_f001_001_default_rendezvous_macos -- --ignored --exact <nom>
//! ```
//!
//! Le corps est compilé sur tout OS, pour être vérifié par le banc Linux ; seul macOS l'exécute.

use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use unleash_platform::{AuthorityLock, SOCKET_FILENAME, canonical_rendezvous_dir, effective_uid};
use unleash_testkit::{OwnedChild, local_test_dir};

/// Attente bornée de la ligne prête et de la sortie : un runner partagé peut être lent.
const PROCESS_TIMEOUT: Duration = Duration::from_secs(120);

// Le corps est compilé sur tout OS, pour être vérifié par le banc Linux ; seul macOS l'exécute.
#[cfg_attr(
    not(target_os = "macos"),
    expect(
        dead_code,
        reason = "corps compilé sur tout OS, exécuté sous macOS seulement"
    )
)]
#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "Témoin du binaire réel : assertions et échec explicite sur une régression"
)]
fn macos_default_rendezvous_start() {
    let uid = effective_uid();
    let rendezvous = canonical_rendezvous_dir().unwrap();
    let socket = rendezvous.join(SOCKET_FILENAME);
    assert!(
        !rendezvous.exists(),
        "Précondition non satisfaite : un rendez-vous canonique existe déjà ({}) ; un démon peut le tenir",
        rendezvous.display()
    );

    let sandbox = local_test_dir("f001-mac-rdv").unwrap();
    let data_root = sandbox.path().join("data");
    let home = sandbox.path().join("home");
    let mut command = Command::new(env!("CARGO_BIN_EXE_unleashd"));
    command
        .arg("--data-root")
        .arg(&data_root)
        .args(["--foreground", "--ready-json"])
        .env("HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let mut daemon = OwnedChild::new(command.spawn().unwrap());
    let stdout = daemon.stdout.take().unwrap();
    let (ready_tx, ready) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
        let _ = ready_tx.send(result);
    });
    let line = match ready.recv_timeout(PROCESS_TIMEOUT) {
        Ok(result) => result.expect("lecture de la ligne prête d'unleashd"),
        Err(timeout) => panic!("pas de ligne prête dans {PROCESS_TIMEOUT:?} : {timeout}"),
    };
    let Ok(hello) = serde_json::from_str::<Value>(line.trim()) else {
        daemon.kill().unwrap();
        daemon.wait().unwrap();
        panic!("ligne prête illisible : {line:?}");
    };

    assert_eq!(
        hello.get("status").and_then(Value::as_str),
        Some("ready"),
        "démarrage réel par défaut attendu ; ligne prête : {hello}"
    );
    assert_eq!(
        hello.get("socket_path").and_then(Value::as_str),
        socket.to_str(),
        "le socket doit être celui du candidat canonique par défaut ; ligne prête : {hello}"
    );
    let rdv_meta = fs::symlink_metadata(&rendezvous).unwrap();
    assert!(rdv_meta.is_dir() && !rdv_meta.file_type().is_symlink());
    assert_eq!(rdv_meta.uid(), uid);
    assert_eq!(rdv_meta.mode() & 0o7777, 0o700);
    let socket_meta = fs::symlink_metadata(&socket).unwrap();
    assert!(socket_meta.file_type().is_socket());
    // Répertoire temporaire Darwin par utilisateur, donc privé : le parent du rendez-vous
    // appartient à l'utilisateur et n'est pas partagé.
    let runtime_root = fs::canonicalize(&rendezvous).unwrap();
    let parent_meta = fs::symlink_metadata(runtime_root.parent().unwrap()).unwrap();
    assert!(parent_meta.is_dir());
    assert_eq!(parent_meta.uid(), uid);
    assert_eq!(parent_meta.mode() & 0o7777, 0o700);

    // Arrêt net de la fixture ; le rendez-vous créé par ce témoin est ensuite retiré.
    let signal = Command::new("/bin/kill")
        .arg("-TERM")
        .arg(daemon.id().to_string())
        .status()
        .unwrap();
    assert!(signal.success(), "SIGTERM de la fixture possédée a échoué");
    let deadline = Instant::now() + PROCESS_TIMEOUT;
    let status = loop {
        if let Some(status) = daemon.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "le démon ne s'est pas arrêté après SIGTERM"
        );
        thread::yield_now();
    };
    assert!(status.success(), "arrêt du démon en échec : {status}");
    let lock = AuthorityLock::acquire(&data_root).unwrap();
    assert_eq!(lock.rendezvous_dir(), rendezvous.as_path());
    drop(lock);
    fs::remove_dir_all(&rendezvous).unwrap();
    assert!(!rendezvous.exists());
    assert!(runtime_root.parent().unwrap().is_dir());
}

// T-F001-001 / AC-F001-001 / REQ-CORE-001
#[cfg(target_os = "macos")]
#[test]
#[ignore = "contrôle natif macOS : écrit dans le rendez-vous canonique réel de l'utilisateur, à lancer explicitement (--ignored)"]
fn t_f001_001_macos_default_rendezvous_starts_the_real_daemon() {
    macos_default_rendezvous_start();
}
