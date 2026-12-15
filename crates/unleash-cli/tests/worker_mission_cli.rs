// SPDX-License-Identifier: Apache-2.0
//! OPUS-027 : `unleash worker mission` (Pod worker-v2* lancé par AI-Guard) refuse un contrat
//! d'environnement incomplet avec le code 2, avant de démarrer unleashd ou de créer l'état.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::process::Command;

fn scratch() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "opus027-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn opus_027_worker_mission_refuses_incomplete_launch_contract_before_side_effects() {
    for (env, missing) in [
        (vec![], "AIGUARD_EXECUTION_MODE"),
        (
            vec![("AIGUARD_EXECUTION_MODE", "bogus")],
            "AIGUARD_EXECUTION_MODE",
        ),
        (
            vec![("AIGUARD_EXECUTION_MODE", "initial")],
            "AIGUARD_MISSION_ID",
        ),
    ] {
        let dir = scratch();
        let state = dir.join("state");
        let out = Command::new(env!("CARGO_BIN_EXE_unleash"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &dir)
            .env("TMPDIR", &dir)
            .env("UNLEASH_DAEMON_BIN", "/nonexistent/unleashd-must-not-start")
            .envs(env)
            .args(["worker", "mission", "--state-dir"])
            .arg(&state)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{stderr}");
        assert!(stderr.contains(missing), "attendu {missing} : {stderr}");
        assert!(!state.exists(), "aucun état créé avant validation complète");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
