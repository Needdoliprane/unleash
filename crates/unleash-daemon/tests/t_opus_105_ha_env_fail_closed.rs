// SPDX-License-Identifier: Apache-2.0
//! OPUS-105 : `unleashd` refuse de démarrer avec un réglage `HA-Active` qu'il ne lit pas, au lieu
//! de devenir sans bruit un écrivain `SQLite` local (overlay `prod-ha` privé de `UNLEASH_HA_MODE`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use unleash_testkit::{OwnedChild, local_test_dir};

/// Lance `unleashd` avec une variable ajoutée. Renvoie la ligne `--ready-json` (vide si le
/// processus s'arrête avant d'être prêt), puis le statut et `stderr` en cas d'arrêt.
fn run_unleashd(name: &str, value: &str) -> (String, Option<(ExitStatus, String)>) {
    let rdv = local_test_dir("opus105-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("opus105-data").unwrap();
    let mut child = OwnedChild::new(
        Command::new(env!("CARGO_BIN_EXE_unleashd"))
            .arg("--data-root")
            .arg(data.path())
            .arg("--rendezvous-dir")
            .arg(rdv.path())
            .args(["--foreground", "--ready-json"])
            .env(name, value)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send(line);
    });
    let ready = rx
        .recv_timeout(Duration::from_secs(15))
        .expect("ni readiness ni arrêt de unleashd en 15 s");
    if !ready.is_empty() {
        return (ready, None);
    }
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    (ready, Some((child.wait().unwrap(), stderr)))
}

#[test]
fn opus_105_unleashd_refuses_unwired_ha_active_settings() {
    let (ready, _) = run_unleashd("UNLEASH_STORAGE_BACKEND", "sqlite");
    assert!(
        ready.contains("\"status\":\"ready\""),
        "témoin sqlite : readiness attendue, reçu `{ready}`"
    );

    for (name, value) in [
        ("UNLEASH_STORAGE_BACKEND", "mysql"),
        ("UNLEASH_NATS_URL", "tls://nats.invalid:4222"),
        ("UNLEASH_HA_LEASE_NAME", "unleash-scheduler-leader"),
        ("UNLEASH_HA_MODE", "active_lease"),
    ] {
        let (ready, exited) = run_unleashd(name, value);
        assert!(
            ready.is_empty(),
            "{name}={value} : refus attendu avant readiness, reçu `{ready}`"
        );
        let (status, stderr) = exited.unwrap();
        assert!(
            !status.success(),
            "{name}={value} : sortie non nulle attendue"
        );
        assert!(
            stderr.contains(name) || name == "UNLEASH_HA_MODE",
            "{name}={value} : refus sans la variable : `{stderr}`"
        );
    }
}
