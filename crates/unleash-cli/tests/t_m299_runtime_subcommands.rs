// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration des sous-commandes natives `unleash runtime` et `--wait-for-socket-ms`
//! (`M299` Lot B2 : élimination de 100 % des `/bin/sh` dans l'image distroless).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
#[cfg(unix)]
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::time::Duration;

use clap::Parser as _;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use unleash_cli::k8s_init::wait_for_unix_socket;
use unleash_cli::{Cli, CliError, run_cli};

async fn run_init_dirs_case(
    local_root: &Path,
    data_root: &Path,
    persist_dir: &Path,
    rdv_dir: &Path,
    ca_bundle: &Path,
    extra_args: &[&str],
) -> Result<Value, CliError> {
    let mut argv = vec![
        "unleash",
        "runtime",
        "init-dirs",
        "--local-root",
        local_root.to_str().unwrap(),
        "--data-root",
        data_root.to_str().unwrap(),
        "--persist-sync-dir",
        persist_dir.to_str().unwrap(),
        "--rendezvous-dir",
        rdv_dir.to_str().unwrap(),
        "--skip-hydrate",
        "--ca-bundle-out",
        ca_bundle.to_str().unwrap(),
    ];
    argv.extend_from_slice(extra_args);
    let cli = Cli::try_parse_from(argv).unwrap();
    run_cli(&cli).await
}

#[tokio::test]
async fn t_m299_b2_init_dirs_merges_ca_strips_sgid_and_enforces_airgap_ca() {
    let tmp = tempfile::tempdir().unwrap();
    let local_root = tmp.path().join("local");
    let data_root = local_root.join("data");
    let persist_dir = tmp.path().join("persist");
    let rdv_dir = tmp.path().join("rdv/rdv");
    let pki_dir = tmp.path().join("pki");
    fs::create_dir_all(&pki_dir).unwrap();

    let sys_ca = pki_dir.join("system-ca.crt");
    let ovtp_ca = pki_dir.join("ovtp-ca.crt");
    fs::write(&sys_ca, b"---SYS-CA---").unwrap();
    fs::write(&ovtp_ca, b"---OVPT-CA---\n").unwrap();

    // Simuler un sous-répertoire avec bit S_ISGID (0o2775) sous data_root (BUG-M91-01).
    let pre_sub = data_root.join("artifacts/nested");
    fs::create_dir_all(&pre_sub).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&pre_sub, fs::Permissions::from_mode(0o2775)).unwrap();

    let ca_bundle = local_root.join("config/ca-bundle.crt");

    // 1. Mode Cloud : fusion CA système + CA OVPT, retrait S_ISGID (0700 exact).
    let out = run_init_dirs_case(
        &local_root,
        &data_root,
        &persist_dir,
        &rdv_dir,
        &ca_bundle,
        &[
            "--system-ca",
            sys_ca.to_str().unwrap(),
            "--ovtp-ca",
            ovtp_ca.to_str().unwrap(),
        ],
    )
    .await
    .unwrap();
    assert_eq!(out.get("status"), Some(&json!("ok")));
    assert_eq!(out.get("ca_mode"), Some(&json!("merged_system_and_ovtp")));

    let merged = fs::read_to_string(&ca_bundle).unwrap();
    assert_eq!(merged, "---SYS-CA---\n---OVPT-CA---\n");
    assert!(persist_dir.join("backups").is_dir());
    assert!(data_root.join("maintenance").is_dir());
    #[cfg(unix)]
    {
        for dir in [
            &data_root,
            &pre_sub,
            &rdv_dir,
            &local_root.join("home"),
            &local_root.join("config"),
            &local_root.join("state"),
        ] {
            let mode = fs::metadata(dir).unwrap().permissions().mode() & 0o7777;
            assert_eq!(
                mode,
                0o700,
                "mode exact 0700 attendu pour {}",
                dir.display()
            );
        }
    }

    // 2. Mode Airgap strict : CA OVPT seule (aucune racine système fusionnée).
    let airgap_out = run_init_dirs_case(
        &local_root,
        &data_root,
        &persist_dir,
        &rdv_dir,
        &ca_bundle,
        &["--ovtp-ca", ovtp_ca.to_str().unwrap(), "--require-ovtp-ca"],
    )
    .await
    .unwrap();
    assert_eq!(airgap_out.get("ca_mode"), Some(&json!("ovtp_only")));
    let airgap_bundle = fs::read_to_string(&ca_bundle).unwrap();
    assert_eq!(airgap_bundle, "---OVPT-CA---\n");
    assert!(!airgap_bundle.contains("SYS-CA"));

    // 3. Mode Airgap fail-closed : CA OVPT manquante -> erreur obligatoire.
    let missing_ca = pki_dir.join("missing.crt");
    let bad_res = run_init_dirs_case(
        &local_root,
        &data_root,
        &persist_dir,
        &rdv_dir,
        &ca_bundle,
        &[
            "--ovtp-ca",
            missing_ca.to_str().unwrap(),
            "--require-ovtp-ca",
        ],
    )
    .await;
    assert!(bad_res.is_err());
}

#[tokio::test]
async fn t_m299_b2_stage_secrets_modes_optional_sentinel_and_traversal_refusal() {
    let tmp = tempfile::tempdir().unwrap();
    let src_dir = tmp.path().join("src");
    let dst_dir = tmp.path().join("dst");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&dst_dir).unwrap();

    fs::write(src_dir.join("OIDC_CLIENT_SECRET"), b"secret-value-1").unwrap();
    fs::write(src_dir.join("SESSION_SIGNING_KEY_HEX"), b"deadbeef").unwrap();

    // 1. Copie multi-fichiers (--copy) en mode 0400, puis réécriture idempotente par-dessus 0400.
    let dst1 = dst_dir.join("unleash_oidc_client_secret");
    let dst2 = dst_dir.join("session_signing_key.hex");
    let copy1 = format!(
        "{}:{}",
        src_dir.join("OIDC_CLIENT_SECRET").display(),
        dst1.display()
    );
    let copy2 = format!(
        "{}:{}",
        src_dir.join("SESSION_SIGNING_KEY_HEX").display(),
        dst2.display()
    );
    for expected in [b"secret-value-1".as_slice(), b"secret-value-2".as_slice()] {
        fs::write(src_dir.join("OIDC_CLIENT_SECRET"), expected).unwrap();
        let cli = Cli::try_parse_from([
            "unleash",
            "runtime",
            "stage-secrets",
            "--copy",
            &copy1,
            "--copy",
            &copy2,
        ])
        .unwrap();
        let out = run_cli(&cli).await.unwrap();
        assert_eq!(out.get("status"), Some(&json!("staged")));
        assert_eq!(out.get("staged_count"), Some(&json!(2)));
        assert_eq!(fs::read(&dst1).unwrap(), expected);
        assert_eq!(fs::read(&dst2).unwrap(), b"deadbeef");
        #[cfg(unix)]
        {
            assert_eq!(
                fs::metadata(&dst1).unwrap().permissions().mode() & 0o777,
                0o400
            );
            assert_eq!(
                fs::metadata(&dst2).unwrap().permissions().mode() & 0o777,
                0o400
            );
        }
    }

    // 2. Sentinelle optionnelle absente : purge les cibles résiduelles et retourne Ok(0).
    let dam_src = tmp.path().join("dam-empty");
    let dam_dst = tmp.path().join("dam-dst");
    fs::create_dir_all(&dam_src).unwrap();
    fs::create_dir_all(&dam_dst).unwrap();
    fs::write(dam_dst.join("client.key"), b"stale").unwrap();

    let opt_cli = Cli::try_parse_from([
        "unleash",
        "runtime",
        "stage-secrets",
        "--src-dir",
        dam_src.to_str().unwrap(),
        "--dst-dir",
        dam_dst.to_str().unwrap(),
        "--optional-sentinel",
        "client.key",
        "--file",
        "client.key",
        "--file",
        "dam-ca.crt",
    ])
    .unwrap();
    let opt_out = run_cli(&opt_cli).await.unwrap();
    assert_eq!(opt_out.get("status"), Some(&json!("skipped_optional")));
    assert!(!dam_dst.join("client.key").exists());

    // 3. Refus fail-closed : permission world-readable (0444) et traversée `..`.
    let world_cli = Cli::try_parse_from([
        "unleash",
        "runtime",
        "stage-secrets",
        "--copy",
        &copy1,
        "--mode",
        "0444",
    ])
    .unwrap();
    assert!(run_cli(&world_cli).await.is_err());

    let traversal_cli = Cli::try_parse_from([
        "unleash",
        "runtime",
        "stage-secrets",
        "--src-dir",
        src_dir.to_str().unwrap(),
        "--dst-dir",
        dst_dir.to_str().unwrap(),
        "--file",
        "../escape",
    ])
    .unwrap();
    assert!(run_cli(&traversal_cli).await.is_err());
}

#[tokio::test]
async fn t_m299_b2_probe_http_loopback_host_header_and_remote_refusal() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut chunk = [0_u8; 1024];
            while !raw.windows(4).any(|w| w == b"\r\n\r\n") && raw.len() < 8192 {
                let n = sock.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(chunk.get(..n).unwrap_or_default());
            }
            let req = String::from_utf8_lossy(&raw).to_ascii_lowercase();
            let resp = if req.contains("\r\nhost: unleash.ovpt.localhost:17432\r\n") {
                "HTTP/1.1 200 OK\r\nContent-Length: 21\r\nConnection: close\r\n\r\n{\"auth_mode\":\"oidc\"}\n"
            } else {
                "HTTP/1.1 403 Forbidden\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndeny"
            };
            sock.write_all(resp.as_bytes()).await.unwrap();
        }
    });

    let url = format!("http://{addr}/api/v1/auth/status");
    let ok_cli = Cli::try_parse_from([
        "unleash",
        "runtime",
        "probe-http",
        "--url",
        &url,
        "--host",
        "unleash.ovpt.localhost:17432",
        "--contains",
        "\"auth_mode\":\"oidc\"",
    ])
    .unwrap();
    let out = run_cli(&ok_cli).await.unwrap();
    assert_eq!(out.get("http_status"), Some(&json!(200)));

    // Mauvais Host -> 403 != 200 -> échec.
    let bad_host_cli = Cli::try_parse_from([
        "unleash",
        "runtime",
        "probe-http",
        "--url",
        &url,
        "--host",
        "wrong.example",
    ])
    .unwrap();
    assert!(run_cli(&bad_host_cli).await.is_err());
    server.await.unwrap();

    // Hôte non-loopback refusé avant tout appel réseau.
    let remote_cli = Cli::try_parse_from([
        "unleash",
        "runtime",
        "probe-http",
        "--url",
        "http://example.com/api/v1/healthz",
    ])
    .unwrap();
    assert!(run_cli(&remote_cli).await.is_err());
}

#[tokio::test]
async fn t_m299_b2_init_compose_local_generates_toml_and_private_dirs() {
    let tmp = tempfile::tempdir().unwrap();
    let data_base = tmp.path().join("data-base");
    let rdv_dir = tmp.path().join("rdv");
    let cfg_dir = tmp.path().join("cfg");

    let cli = Cli::try_parse_from([
        "unleash",
        "runtime",
        "init-compose-local",
        "--web-port",
        "17499",
        "--data-base",
        data_base.to_str().unwrap(),
        "--rdv-dir",
        rdv_dir.to_str().unwrap(),
        "--config-dir",
        cfg_dir.to_str().unwrap(),
        "--skip-chown",
    ])
    .unwrap();
    let out = run_cli(&cli).await.unwrap();
    assert_eq!(out.get("status"), Some(&json!("ok")));
    assert_eq!(out.get("web_port"), Some(&json!(17499)));

    let toml_text = fs::read_to_string(cfg_dir.join("unleash-web.toml")).unwrap();
    assert!(toml_text.contains("public_origin = \"http://127.0.0.1:17499\""));
    assert!(toml_text.contains("allow_insecure_http_remote = true"));
    assert!(data_base.join("data").is_dir());
    assert!(rdv_dir.is_dir());
    #[cfg(unix)]
    {
        assert_eq!(
            fs::metadata(&rdv_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(cfg_dir.join("unleash-web.toml"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o444
        );
    }
}

#[tokio::test]
async fn t_m299_b2_wait_for_unix_socket_times_out_and_accepts_live_socket() {
    let tmp = tempfile::tempdir().unwrap();
    let missing_sock = tmp.path().join("missing.sock");
    assert!(
        wait_for_unix_socket(&missing_sock, Duration::from_millis(80))
            .await
            .is_err()
    );

    #[cfg(unix)]
    {
        let live_sock = tmp.path().join("daemon.sock");
        let spawn_path = live_sock.clone();
        let binder = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            UnixListener::bind(&spawn_path).unwrap()
        });
        wait_for_unix_socket(&live_sock, Duration::from_secs(2))
            .await
            .unwrap();
        let _listener = binder.await.unwrap();
    }

    // Parsing CLI de `unleash web serve --wait-for-socket-ms 50000`.
    let parsed = Cli::try_parse_from([
        "unleash",
        "--socket",
        "/run/unleash-rdv/rdv/daemon.sock",
        "web",
        "serve",
        "--config",
        "/etc/unleash-web/unleash-web.toml",
        "--wait-for-socket-ms",
        "50000",
    ])
    .unwrap();
    match parsed.command {
        unleash_cli::Commands::Web {
            action: unleash_cli::web::WebCommand::Serve(args),
        } => assert_eq!(args.wait_for_socket_ms, 50_000),
        other => panic!("unexpected command: {other:?}"),
    }
}

#[test]
fn t_m299_b2_bootstrap_airgap_provider_cli_parsing() {
    let cli = Cli::try_parse_from([
        "unleash",
        "--socket",
        "/run/unleash-rdv/rdv/daemon.sock",
        "runtime",
        "bootstrap-airgap-provider",
        "--profile-id",
        "a17a8800-0000-4000-8000-000000000001",
        "--provider-file",
        "/etc/unleash-airgap/provider-nemotron.json",
        "--settings-file",
        "/etc/unleash-airgap/settings-airgap.json",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        unleash_cli::Commands::Runtime {
            action: unleash_cli::k8s_init::RuntimeCommand::BootstrapAirgapProvider(_)
        }
    ));
}
