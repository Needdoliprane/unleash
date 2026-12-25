// SPDX-License-Identifier: Apache-2.0
//! Tests M189 Phase 1 — Garde de démarrage `unleashd` Airgap `ARB-2` (`0` clé API LLM Cloud,
//! refus fail-closed au démarrage sans fuite de secret sur stdout/stderr).

#![allow(clippy::expect_used)]

use std::process::Command;

#[test]
fn t_m189_unleashd_airgap_refuses_boot_with_cloud_llm_api_key_and_zero_leak() {
    let bin = env!("CARGO_BIN_EXE_unleashd");
    let tmp = tempfile::tempdir().expect("tempdir");
    let canary = "test-canary-daemon-airgap-987654";

    let out = Command::new(bin)
        .arg("--data-root")
        .arg(tmp.path().join("data"))
        .arg("--rendezvous-dir")
        .arg(tmp.path().join("rdv"))
        .arg("--foreground")
        .env("OVPT_STACK", "airgap")
        .env("OPENAI_API_KEY", canary)
        .env("UNLEASH_LOG_FORMAT", "json")
        .output()
        .expect("spawn unleashd");

    assert!(
        !out.status.success(),
        "unleashd MUST fail closed on startup when OVPT_STACK=airgap and OPENAI_API_KEY is set"
    );
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains("AIRGAP_CLOUD_LLM_KEY_FORBIDDEN") || combined.contains("ARB-2"),
        "diagnostic ARB-2 attendu dans la sortie : {combined}"
    );
    assert!(
        !combined.contains(canary),
        "le canari secret ne doit JAMAIS fuiter dans stdout/stderr : {combined}"
    );
}
