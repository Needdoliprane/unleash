// SPDX-License-Identifier: Apache-2.0
//! Régression `F-FUNC-04b` : la CLI `unleash` initialise le subscriber `tracing` sur `stderr`
//! au niveau `warn` par défaut (honorant `RUST_LOG`) et garde `stdout` 100 % JSON pur.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::Command;

use serde_json::Value;

#[test]
fn t_f_func_04b_cli_json_stdout_stays_clean_with_default_and_rust_log() {
    let cli = env!("CARGO_BIN_EXE_unleash");

    // 1. Par défaut (sans RUST_LOG) : `unleash --json provider presets` retourne du JSON pur sur stdout
    //    et zéro bruit INFO/DEBUG sur stderr.
    let default_out = Command::new(cli)
        .args(["--json", "provider", "presets"])
        .env_remove("RUST_LOG")
        .output()
        .expect("exécution unleash --json provider presets");
    assert!(
        default_out.status.success(),
        "échec CLI par défaut : stderr={}",
        String::from_utf8_lossy(&default_out.stderr)
    );
    let parsed_default: Value = serde_json::from_slice(&default_out.stdout)
        .expect("stdout CLI --json doit être un JSON valide pur");
    assert!(
        parsed_default.is_array() || parsed_default.is_object(),
        "JSON presets attendu"
    );
    assert!(
        default_out.stderr.is_empty(),
        "la CLI normale sans RUST_LOG doit rester silencieuse sur stderr : {}",
        String::from_utf8_lossy(&default_out.stderr)
    );

    // 2. Avec `RUST_LOG=debug` explicite : `stdout` reste 100 % JSON pur (zéro log sur stdout).
    let verbose_out = Command::new(cli)
        .args(["--json", "provider", "presets"])
        .env("RUST_LOG", "debug")
        .output()
        .expect("exécution unleash --json provider presets avec RUST_LOG=debug");
    assert!(
        verbose_out.status.success(),
        "échec CLI RUST_LOG=debug : stderr={}",
        String::from_utf8_lossy(&verbose_out.stderr)
    );
    let parsed_verbose: Value = serde_json::from_slice(&verbose_out.stdout)
        .expect("stdout CLI --json doit rester un JSON valide pur même sous RUST_LOG=debug");
    assert_eq!(parsed_default, parsed_verbose);
}
