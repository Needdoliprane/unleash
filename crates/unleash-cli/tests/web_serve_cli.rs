// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration CLI pour `unleash web serve` (`ADR-27`, `F015`).
//!
//! Vérifie le parsing des options `--config`, `--listen`, `--auth-mode`,
//! `--allow-unauthenticated-remote`, `--socket`, `--dist-dir` ainsi que le refus fail-closed
//! avec code de sortie normalisé `CliExit::Usage` (`2`, jamais `1`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::process::Command;

use clap::Parser as _;
use unleash_cli::web::WebCommand;
use unleash_cli::{Cli, CliError, Commands, run_cli};
use unleash_web::{AuthMode, WebError};

#[test]
fn t_adr27_cli_parses_web_serve_flags_and_global_socket() {
    let parsed = Cli::try_parse_from([
        "unleash",
        "--socket",
        "/tmp/unleash-test.sock",
        "web",
        "serve",
        "--config",
        "/tmp/web.toml",
        "--listen",
        "127.0.0.1:7444",
        "--auth-mode",
        "one_time_code",
        "--allow-unauthenticated-remote",
        "--dist-dir",
        "/tmp/dist",
    ])
    .expect("parsing unleash web serve");

    assert_eq!(parsed.socket, Some(PathBuf::from("/tmp/unleash-test.sock")));
    match parsed.command {
        Commands::Web {
            action: WebCommand::Serve(args),
        } => {
            assert_eq!(args.config, Some(PathBuf::from("/tmp/web.toml")));
            assert_eq!(args.listen, Some("127.0.0.1:7444".parse().unwrap()));
            assert_eq!(args.auth_mode, Some(AuthMode::OneTimeCode));
            assert!(args.allow_unauthenticated_remote);
            assert_eq!(args.dist_dir, Some(PathBuf::from("/tmp/dist")));
        }
        other => panic!("attendu Commands::Web::Serve, reçu {other:?}"),
    }

    // Valeur auth-mode invalide refusée au parsing
    assert!(
        Cli::try_parse_from(["unleash", "web", "serve", "--auth-mode", "basic_plain"]).is_err()
    );
}

#[tokio::test]
async fn t_adr27_cli_web_serve_fail_closed_returns_config_error() {
    let parsed = Cli::try_parse_from([
        "unleash",
        "--socket",
        "/tmp/nonexistent-daemon.sock",
        "web",
        "serve",
        "--listen",
        "0.0.0.0:7432",
        "--auth-mode",
        "none",
    ])
    .expect("parse");

    let err = run_cli(&parsed)
        .await
        .expect_err("auth_mode=none sur 0.0.0.0 sans opt-in doit échouer");
    assert!(matches!(err, CliError::Web(WebError::Config(_))));
}

#[test]
fn t_adr27_cli_binary_exits_with_usage_code_2_on_fail_closed_refusal() {
    let bin = env!("CARGO_BIN_EXE_unleash");
    let output = Command::new(bin)
        .args([
            "--socket",
            "/tmp/nonexistent-daemon.sock",
            "web",
            "serve",
            "--listen",
            "0.0.0.0:7432",
            "--auth-mode",
            "none",
        ])
        .output()
        .expect("exécution binaire unleash");

    assert_eq!(
        output.status.code(),
        Some(2),
        "refus fail-closed doit sortir avec CliExit::Usage (2), jamais 1 ; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
}
