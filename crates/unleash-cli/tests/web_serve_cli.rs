// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration CLI pour `unleash web serve` (`ADR-27`, `F015`).
//!
//! Vérifie le parsing des options `--config`, `--listen`, `--auth-mode`,
//! `--allow-unauthenticated-remote`, `--socket`, `--dist-dir` ainsi que le refus fail-closed
//! avec code de sortie normalisé `CliExit::Usage` (`2`, jamais `1`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::Read as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use clap::Parser as _;
use unleash_cli::web::WebCommand;
use unleash_cli::{Cli, CliError, Commands, run_cli};
use unleash_testkit::{OwnedChild, local_test_dir};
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

#[test]
fn t_adr27_cli_otp_output_file_never_leaks_code_to_stderr() {
    let dir = local_test_dir("web-cli-otp-file").expect("local temp dir");
    let otp_file = dir.path().join("operator-otp.txt");
    let cfg_path = dir.path().join("web.toml");
    let toml_body = format!(
        "[web]\nlisten_addr = \"127.0.0.1:0\"\nauth_mode = \"one_time_code\"\n\n[web.auth.one_time_code]\ncode_ttl_secs = 60\nsingle_use = true\noutput_file = {:?}\n",
        otp_file.to_string_lossy()
    );
    std::fs::write(&cfg_path, toml_body).expect("write web.toml");

    let bin = env!("CARGO_BIN_EXE_unleash");
    let mut child = OwnedChild::new(
        Command::new(bin)
            .args([
                "--socket",
                dir.path().join("unused.sock").to_str().expect("sock"),
                "web",
                "serve",
                "--config",
                cfg_path.to_str().expect("cfg"),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn unleash web serve"),
    );

    let mut stderr_pipe = child.stderr.take().expect("stderr pipe");
    let reader_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    while !otp_file.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        otp_file.is_file(),
        "le fichier OTP 0600 doit être écrit au démarrage"
    );
    // Laisser la ligne d'avis opérateur sur stderr être émise avant l'arrêt.
    std::thread::sleep(Duration::from_millis(150));

    let otp_code = std::fs::read_to_string(&otp_file)
        .expect("read otp file")
        .trim()
        .to_owned();
    assert!(otp_code.len() >= 32);

    let _ = child.kill();
    let _ = child.wait();
    drop(child);

    let stderr_str = reader_handle.join().expect("stderr reader thread");
    assert!(
        stderr_str.contains("0600") && stderr_str.contains("operator-otp.txt"),
        "stderr doit confirmer l'écriture 0600 dans le fichier : {stderr_str}"
    );
    assert!(
        !stderr_str.contains(&otp_code),
        "le code OTP ne doit JAMAIS figurer sur stderr lorsque output_file est configuré : {stderr_str}"
    );
}
