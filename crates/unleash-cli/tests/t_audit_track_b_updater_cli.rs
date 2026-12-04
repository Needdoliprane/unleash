// SPDX-License-Identifier: Apache-2.0
//! Tests de non-régression Track B pour `unleash update apply` (`UPD-001` & `UPD-002`) :
//! - Par défaut (sans `--verify-exec-arg`), un binaire signé/hashé non exécutable (`ENOEXEC`) est
//!   refusé avec rollback automatique et sans jamais confirmer `applied` ni supprimer la sauvegarde.
//! - Tout contrôle post-swap bloquant (`sleep 30`) atteint un timeout produit explicite, tue et
//!   récolte le sous-processus, et restaure la version antérieure atomiquement.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::task::JoinHandle;
use unleash_cli::update::current_platform_triple;
use unleash_testkit::local_test_dir;
use unleash_update::{
    DetachedSignature, MANIFEST_SCHEMA_VERSION, RELEASE_MANIFEST_SIGNATURE_DOMAIN, ReleaseChannel,
    ReleaseManifest, SignedReleaseManifest,
};

struct FixtureServer {
    base_url: String,
    task: JoinHandle<()>,
}

impl FixtureServer {
    async fn start<F>(build: F) -> Self
    where
        F: FnOnce(&str) -> HashMap<String, (&'static str, Vec<u8>)>,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let base_url = format!("http://{addr}");
        let routes = Arc::new(build(&base_url));
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let routes = Arc::clone(&routes);
                tokio::spawn(async move {
                    let mut buf = vec![0_u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(buf.get(..n).unwrap_or(&[]));
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    if let Some((ct, body)) = routes.get(path) {
                        let mut head = String::new();
                        let _ = write!(
                            head,
                            "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(head.as_bytes()).await;
                        let _ = stream.write_all(body).await;
                    } else {
                        let _ = stream
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                            .await;
                    }
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self { base_url, task }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn sign_artifact(
    pair: &Ed25519KeyPair,
    key_id: &str,
    version: &str,
    asset_url: &str,
    artifact: &[u8],
) -> Vec<u8> {
    let manifest = ReleaseManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        version: semver::Version::parse(version).unwrap(),
        channel: ReleaseChannel::Stable,
        platform: current_platform_triple(),
        asset_url: asset_url.to_owned(),
        sha256: hex::encode(Sha256::digest(artifact)),
        size_bytes: u64::try_from(artifact.len()).unwrap(),
        min_compatible_version: Some(semver::Version::new(0, 1, 0)),
    };
    let canonical = serde_jcs::to_vec(&manifest).unwrap();
    let mut payload = Vec::with_capacity(RELEASE_MANIFEST_SIGNATURE_DOMAIN.len() + canonical.len());
    payload.extend_from_slice(RELEASE_MANIFEST_SIGNATURE_DOMAIN);
    payload.extend_from_slice(&canonical);
    let sig = pair.sign(&payload);
    let signed = SignedReleaseManifest {
        manifest,
        signature: DetachedSignature {
            key_id: key_id.to_owned(),
            signature_base64: BASE64_STANDARD.encode(sig.as_ref()),
        },
    };
    serde_json::to_vec(&signed).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_audit_upd_001_002_cli_default_exec_check_and_timeout_auto_rollback() {
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let pub_hex = hex::encode(pair.public_key().as_ref());

    let invalid_format_artifact =
        b"Benign updater qualification text; not an executable format.\n".to_vec();
    let hanging_artifact = b"#!/bin/sh\nsleep 30\n".to_vec();

    let invalid_clone = invalid_format_artifact.clone();
    let hanging_clone = hanging_artifact.clone();
    let srv = FixtureServer::start(move |base| {
        let invalid_json = sign_artifact(
            &pair,
            "k-upd",
            "0.2.0",
            &format!("{base}/invalid.bin"),
            &invalid_clone,
        );
        let hanging_json = sign_artifact(
            &pair,
            "k-upd",
            "0.2.1",
            &format!("{base}/hanging.bin"),
            &hanging_clone,
        );
        let mut r = HashMap::new();
        r.insert("/invalid.json".into(), ("application/json", invalid_json));
        r.insert(
            "/invalid.bin".into(),
            ("application/octet-stream", invalid_clone),
        );
        r.insert("/hanging.json".into(), ("application/json", hanging_json));
        r.insert(
            "/hanging.bin".into(),
            ("application/octet-stream", hanging_clone),
        );
        r
    })
    .await;

    let sandbox = local_test_dir("cli-upd-tdd").unwrap();
    let target_bin = sandbox.path().join("unleash-target");
    let original_bytes = b"#!/bin/sh\necho healthy-v0.1.0\nexit 0\n".to_vec();
    fs::write(&target_bin, &original_bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&target_bin, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let target_str = target_bin.display().to_string();

    // UPD-001: WITHOUT `--verify-exec-arg`, signed non-executable payload MUST auto-rollback!
    let out_enoexec = Command::new(env!("CARGO_BIN_EXE_unleash"))
        .args([
            "update",
            "apply",
            "--manifest-url",
            &srv.url("/invalid.json"),
            "--public-key-hex",
            &pub_hex,
            "--key-id",
            "k-upd",
            "--target-bin",
            &target_str,
            "--current-version",
            "0.1.0",
            "--allow-insecure-loopback-http",
            "--json",
        ])
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    assert_eq!(
        out_enoexec.status.code(),
        Some(6),
        "UPD-001 violated: non-executable default update must rollback cleanly! stdout={} stderr={}",
        String::from_utf8_lossy(&out_enoexec.stdout),
        String::from_utf8_lossy(&out_enoexec.stderr),
    );
    assert_eq!(
        fs::read(&target_bin).unwrap(),
        original_bytes,
        "original target binary must be restored after ENOEXEC"
    );

    // UPD-002: WITH `--verify-exec-arg`, hanging child MUST hit bounded timeout, be killed, and rollback!
    let started = Instant::now();
    let out_hang = tokio::time::timeout(
        Duration::from_secs(6),
        Command::new(env!("CARGO_BIN_EXE_unleash"))
            .args([
                "--timeout-ms",
                "500",
                "update",
                "apply",
                "--manifest-url",
                &srv.url("/hanging.json"),
                "--public-key-hex",
                &pub_hex,
                "--key-id",
                "k-upd",
                "--target-bin",
                &target_str,
                "--current-version",
                "0.1.0",
                "--allow-insecure-loopback-http",
                "--verify-exec-arg",
                "--self-check",
                "--json",
            ])
            .stdin(Stdio::null())
            .output(),
    )
    .await
    .expect("UPD-002 violated: CLI hung past 6s waiting on sleeping child process")
    .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "UPD-002 took {:?} instead of respecting bounded post-swap timeout",
        started.elapsed()
    );
    assert_eq!(out_hang.status.code(), Some(6));
    assert_eq!(fs::read(&target_bin).unwrap(), original_bytes);
}
