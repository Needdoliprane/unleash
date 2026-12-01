// SPDX-License-Identifier: Apache-2.0
//! Tests bout-en-bout CLI `unleash update check` et `unleash update apply`
//! (`ADR-14`, `Q-16`, `EXT-DIST`, `F015`).
//!
//! Exécute le vrai binaire `unleash` contre un serveur HTTP/1.1 local (`127.0.0.1:0`) servant un
//! manifeste signé par une vraie paire Ed25519 (RFC 8785 + séparation de domaine) et un artefact
//! binaire vérifié par SHA-256 en streaming.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::process::Stdio;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use serde_json::Value;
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

struct FixtureHttpResponse {
    status_line: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl FixtureHttpResponse {
    fn ok(content_type: &str, body: Vec<u8>) -> Self {
        Self {
            status_line: "200 OK",
            headers: vec![
                (String::from("Content-Type"), content_type.to_owned()),
                (String::from("Content-Length"), body.len().to_string()),
                (String::from("Connection"), String::from("close")),
            ],
            body,
        }
    }

    fn redirect(location: &str) -> Self {
        Self {
            status_line: "302 Found",
            headers: vec![
                (String::from("Location"), location.to_owned()),
                (String::from("Content-Length"), String::from("0")),
                (String::from("Connection"), String::from("close")),
            ],
            body: Vec::new(),
        }
    }
}

struct FixtureHttpServer {
    base_url: String,
    task: JoinHandle<()>,
}

impl FixtureHttpServer {
    async fn start_with<F>(build_routes: F) -> Self
    where
        F: FnOnce(&str) -> HashMap<String, FixtureHttpResponse>,
    {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind 127.0.0.1:0");
        let addr = listener.local_addr().expect("local_addr");
        let base_url = format!("http://{addr}");
        let routes = Arc::new(build_routes(&base_url));
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let routes = Arc::clone(&routes);
                tokio::spawn(async move {
                    let mut buf = vec![0_u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/");
                    if let Some(resp) = routes.get(path) {
                        let mut head = format!("HTTP/1.1 {}\r\n", resp.status_line);
                        for (k, v) in &resp.headers {
                            let _ = write!(head, "{k}: {v}\r\n");
                        }
                        head.push_str("\r\n");
                        let _ = stream.write_all(head.as_bytes()).await;
                        let _ = stream.write_all(&resp.body).await;
                    } else {
                        let _ = stream
                            .write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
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

impl Drop for FixtureHttpServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn generate_ed25519_keypair() -> (Ed25519KeyPair, String) {
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("Ed25519 PKCS#8");
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("Ed25519 keypair");
    let pub_hex = hex::encode(pair.public_key().as_ref());
    (pair, pub_hex)
}

fn sign_manifest(
    manifest: &ReleaseManifest,
    key_id: &str,
    pair: &Ed25519KeyPair,
) -> SignedReleaseManifest {
    let canonical = serde_jcs::to_vec(manifest).expect("RFC 8785 canonical JSON");
    let mut payload = Vec::with_capacity(RELEASE_MANIFEST_SIGNATURE_DOMAIN.len() + canonical.len());
    payload.extend_from_slice(RELEASE_MANIFEST_SIGNATURE_DOMAIN);
    payload.extend_from_slice(&canonical);
    let sig = pair.sign(&payload);
    SignedReleaseManifest {
        manifest: manifest.clone(),
        signature: DetachedSignature {
            key_id: key_id.to_owned(),
            signature_base64: BASE64_STANDARD.encode(sig.as_ref()),
        },
    }
}

fn make_manifest(version: &str, asset_url: &str, artifact: &[u8]) -> ReleaseManifest {
    ReleaseManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        version: semver::Version::parse(version).expect("semver"),
        channel: ReleaseChannel::Stable,
        platform: current_platform_triple(),
        asset_url: asset_url.to_owned(),
        sha256: hex::encode(Sha256::digest(artifact)),
        size_bytes: u64::try_from(artifact.len()).expect("len u64"),
        min_compatible_version: Some(semver::Version::new(0, 1, 0)),
    }
}

async fn run_cli(args: &[&str]) -> (Option<i32>, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_unleash"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .await
        .expect("spawn unleash binary");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_m7_update_cli_check_dry_run_apply_rollback_and_security_rejections() {
    let (pair, pub_hex) = generate_ed25519_keypair();
    let (_other_pair, wrong_pub_hex) = generate_ed25519_keypair();
    let healthy_artifact = b"#!/bin/sh\necho unleash-v0.2.0-verified\nexit 0\n".to_vec();
    let broken_artifact = b"#!/bin/sh\necho unleash-v0.2.1-broken >&2\nexit 1\n".to_vec();
    let expected_sha = hex::encode(Sha256::digest(&healthy_artifact));

    let healthy_clone = healthy_artifact.clone();
    let broken_clone = broken_artifact.clone();
    let server = FixtureHttpServer::start_with(move |base_url| {
        let artifact_url = format!("{base_url}/artifact-0.2.0.bin");
        let broken_url = format!("{base_url}/artifact-0.2.1-broken.bin");
        let redirect_artifact_url = format!("{base_url}/redirect-artifact");

        let valid_manifest = make_manifest("0.2.0", &artifact_url, &healthy_clone);
        let signed_valid = sign_manifest(&valid_manifest, "release-2026-12", &pair);
        let valid_manifest_json = serde_json::to_vec(&signed_valid).expect("json valid");

        let broken_manifest = make_manifest("0.2.1", &broken_url, &broken_clone);
        let signed_broken = sign_manifest(&broken_manifest, "release-2026-12", &pair);
        let broken_manifest_json = serde_json::to_vec(&signed_broken).expect("json broken");

        let mut bad_sig_manifest = signed_valid.clone();
        let mut raw_sig = BASE64_STANDARD
            .decode(&bad_sig_manifest.signature.signature_base64)
            .expect("decode sig");
        raw_sig[0] ^= 0xff;
        bad_sig_manifest.signature.signature_base64 = BASE64_STANDARD.encode(&raw_sig);
        let bad_sig_json = serde_json::to_vec(&bad_sig_manifest).expect("json bad sig");

        let redirect_manifest = make_manifest("0.2.0", &redirect_artifact_url, &healthy_clone);
        let signed_redirect = sign_manifest(&redirect_manifest, "release-2026-12", &pair);
        let redirect_manifest_json = serde_json::to_vec(&signed_redirect).expect("json redirect");

        let mut routes = HashMap::new();
        routes.insert(
            String::from("/manifest.json"),
            FixtureHttpResponse::ok("application/json", valid_manifest_json),
        );
        routes.insert(
            String::from("/broken-manifest.json"),
            FixtureHttpResponse::ok("application/json", broken_manifest_json),
        );
        routes.insert(
            String::from("/bad-sig.json"),
            FixtureHttpResponse::ok("application/json", bad_sig_json),
        );
        routes.insert(
            String::from("/redirect-manifest.json"),
            FixtureHttpResponse::ok("application/json", redirect_manifest_json),
        );
        routes.insert(
            String::from("/artifact-0.2.0.bin"),
            FixtureHttpResponse::ok("application/octet-stream", healthy_clone),
        );
        routes.insert(
            String::from("/artifact-0.2.1-broken.bin"),
            FixtureHttpResponse::ok("application/octet-stream", broken_clone),
        );
        routes.insert(
            String::from("/redirect-artifact"),
            FixtureHttpResponse::redirect(&artifact_url),
        );
        routes
    })
    .await;

    let manifest_url = server.url("/manifest.json");
    let broken_manifest_url = server.url("/broken-manifest.json");
    let bad_sig_url = server.url("/bad-sig.json");
    let redirect_manifest_url = server.url("/redirect-manifest.json");
    let artifact_url = server.url("/artifact-0.2.0.bin");

    // 0. `http://127.0.0.1` refusé PAR DÉFAUT sans `--allow-insecure-loopback-http` (code 2, M3)
    let (code, _, _) = run_cli(&[
        "update",
        "check",
        "--manifest-url",
        &manifest_url,
        "--public-key-hex",
        &pub_hex,
        "--json",
    ])
    .await;
    assert_eq!(
        code,
        Some(2),
        "loopback HTTP doit être refusé sans --allow-insecure-loopback-http"
    );

    // URLs malformées ou vides -> code 2 (E4, JAMAIS 6 ni 1)
    for bad_url in ["", "not-a-url", "http://releases.untrusted.example/m.json"] {
        let (code, _, _) = run_cli(&[
            "update",
            "check",
            "--manifest-url",
            bad_url,
            "--public-key-hex",
            &pub_hex,
            "--allow-insecure-loopback-http",
            "--json",
        ])
        .await;
        assert_eq!(code, Some(2), "--manifest-url={bad_url:?} doit sortir 2");
    }

    // 1. `unleash update check` avec `--allow-insecure-loopback-http` -> update_available (code 0)
    let (code, stdout, stderr) = run_cli(&[
        "update",
        "check",
        "--manifest-url",
        &manifest_url,
        "--public-key-hex",
        &pub_hex,
        "--key-id",
        "release-2026-12",
        "--channel",
        "stable",
        "--current-version",
        "0.1.0",
        "--allow-insecure-loopback-http",
        "--json",
    ])
    .await;
    assert_eq!(code, Some(0), "stderr={stderr}");
    assert!(stderr.is_empty(), "stderr={stderr}");
    let doc: Value = serde_json::from_str(&stdout).expect("JSON check");
    assert_eq!(doc["status"], "update_available");
    assert_eq!(doc["current_version"], "0.1.0");
    assert_eq!(doc["target_version"], "0.2.0");
    assert_eq!(doc["key_id"], "release-2026-12");
    assert_eq!(doc["artifact_url"], artifact_url);
    assert_eq!(doc["artifact_sha256"], expected_sha);

    // 2. `unleash update check` sur même version -> up_to_date (code 0)
    let (code, stdout, stderr) = run_cli(&[
        "update",
        "check",
        "--manifest-url",
        &manifest_url,
        "--public-key-hex",
        &pub_hex,
        "--current-version",
        "0.2.0",
        "--allow-insecure-loopback-http",
        "--json",
    ])
    .await;
    assert_eq!(code, Some(0), "stderr={stderr}");
    let doc: Value = serde_json::from_str(&stdout).expect("JSON up_to_date");
    assert_eq!(doc["status"], "up_to_date");
    assert_eq!(doc["current_version"], "0.2.0");
    assert_eq!(doc["target_version"], "0.2.0");

    // 3. Rejet signature Ed25519 invalide (code 6, JAMAIS 1)
    let (code, stdout, stderr) = run_cli(&[
        "update",
        "check",
        "--manifest-url",
        &bad_sig_url,
        "--public-key-hex",
        &pub_hex,
        "--current-version",
        "0.1.0",
        "--allow-insecure-loopback-http",
        "--json",
    ])
    .await;
    assert_eq!(code, Some(6), "bad sig exit != 6: stderr={stderr}");
    assert!(stdout.is_empty());
    let err_doc: Value = serde_json::from_str(&stderr).expect("JSON err");
    assert!(err_doc["error"].as_str().unwrap().contains("Ed25519"));

    // Mauvaise clé publique -> code 6
    let (code, _, _) = run_cli(&[
        "update",
        "check",
        "--manifest-url",
        &manifest_url,
        "--public-key-hex",
        &wrong_pub_hex,
        "--current-version",
        "0.1.0",
        "--allow-insecure-loopback-http",
        "--json",
    ])
    .await;
    assert_eq!(code, Some(6));

    // 4. Rejet downgrade SemVer (0.3.0 -> 0.2.0) -> code 6 (JAMAIS 1)
    let (code, _, stderr) = run_cli(&[
        "update",
        "check",
        "--manifest-url",
        &manifest_url,
        "--public-key-hex",
        &pub_hex,
        "--current-version",
        "0.3.0",
        "--allow-insecure-loopback-http",
        "--json",
    ])
    .await;
    assert_eq!(code, Some(6), "downgrade must fail with 6: stderr={stderr}");

    // 5. Rejet clé publique malformée -> code 2
    let (code, _, _) = run_cli(&[
        "update",
        "check",
        "--manifest-url",
        &manifest_url,
        "--public-key-hex",
        "deadbeef",
        "--allow-insecure-loopback-http",
        "--json",
    ])
    .await;
    assert_eq!(code, Some(2));

    // Préparer un binaire cible exécutable (0o755 sur Unix) sur disque local temporaire
    let sandbox = local_test_dir("cli-update-apply").expect("local temp dir");
    let target_bin = sandbox.path().join("unleash");
    let original_bytes = b"#!/bin/sh\necho unleash-v0.1.0-old\nexit 0\n".to_vec();
    fs::write(&target_bin, &original_bytes).expect("write old target");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&target_bin, fs::Permissions::from_mode(0o755))
            .expect("chmod 0755 target");
    }
    let target_str = target_bin.display().to_string();

    // 6. `--dry-run` détecte un `.rollback.*` orphelin existant -> code 4 (Conflict, M4)
    let orphan_rollback = sandbox.path().join("unleash.rollback.123456");
    fs::write(&orphan_rollback, b"stale-backup").expect("write orphan rollback");
    let (code, _, _) = run_cli(&[
        "update",
        "apply",
        "--manifest-url",
        &manifest_url,
        "--public-key-hex",
        &pub_hex,
        "--target-bin",
        &target_str,
        "--current-version",
        "0.1.0",
        "--allow-insecure-loopback-http",
        "--dry-run",
        "--json",
    ])
    .await;
    assert_eq!(code, Some(4), "dry-run doit détecter rollback orphelin");
    fs::remove_file(&orphan_rollback).expect("cleanup orphan rollback");

    // 7. `unleash update apply --dry-run` : vérifie + télécharge + SHA-256 sans muter la cible
    let (code, stdout, stderr) = run_cli(&[
        "update",
        "apply",
        "--manifest-url",
        &manifest_url,
        "--public-key-hex",
        &pub_hex,
        "--key-id",
        "release-2026-12",
        "--target-bin",
        &target_str,
        "--current-version",
        "0.1.0",
        "--allow-insecure-loopback-http",
        "--dry-run",
        "--json",
    ])
    .await;
    assert_eq!(code, Some(0), "dry-run failed: stderr={stderr}");
    let dry_doc: Value = serde_json::from_str(&stdout).expect("JSON dry-run");
    assert_eq!(dry_doc["status"], "dry_run");
    assert_eq!(dry_doc["dry_run"], true);
    assert_eq!(dry_doc["backup_cleaned"], false);
    assert_eq!(dry_doc["artifact_sha256"], expected_sha);
    assert_eq!(
        fs::read(&target_bin).expect("read after dry-run"),
        original_bytes,
        "--dry-run ne doit jamais muter --target-bin"
    );

    // 8. Rejet redirection HTTP 302 pendant `apply` -> code 6, cible intacte
    let (code, _, stderr) = run_cli(&[
        "update",
        "apply",
        "--manifest-url",
        &redirect_manifest_url,
        "--public-key-hex",
        &pub_hex,
        "--target-bin",
        &target_str,
        "--current-version",
        "0.1.0",
        "--allow-insecure-loopback-http",
        "--json",
    ])
    .await;
    assert_eq!(
        code,
        Some(6),
        "302 redirect must be rejected: stderr={stderr}"
    );
    assert_eq!(
        fs::read(&target_bin).expect("read after redirect"),
        original_bytes
    );

    // 9. Rejet réinstallation même version sur `apply` -> code 4 (Conflict), cible intacte
    let (code, _, stderr) = run_cli(&[
        "update",
        "apply",
        "--manifest-url",
        &manifest_url,
        "--public-key-hex",
        &pub_hex,
        "--target-bin",
        &target_str,
        "--current-version",
        "0.2.0",
        "--allow-insecure-loopback-http",
        "--json",
    ])
    .await;
    assert_eq!(code, Some(4), "same version conflict: stderr={stderr}");
    assert_eq!(
        fs::read(&target_bin).expect("read after same-version"),
        original_bytes
    );

    // 10. Échec du contrôle post-swap (`--verify-exec-arg --self-check`) -> rollback atomique réel (code 6, M2)
    let (code, _, stderr) = run_cli(&[
        "update",
        "apply",
        "--manifest-url",
        &broken_manifest_url,
        "--public-key-hex",
        &pub_hex,
        "--key-id",
        "release-2026-12",
        "--target-bin",
        &target_str,
        "--current-version",
        "0.1.0",
        "--allow-insecure-loopback-http",
        "--verify-exec-arg",
        "--self-check",
        "--json",
    ])
    .await;
    assert_eq!(
        code,
        Some(6),
        "échec post-swap doit déclencher rollback et sortir 6 : stderr={stderr}"
    );
    assert!(
        stderr.contains("retour arrière"),
        "diagnostic de rollback attendu : {stderr}"
    );
    assert_eq!(
        fs::read(&target_bin).expect("read after rollback"),
        original_bytes,
        "le binaire v0.1.0 original doit être intégralement restauré après échec post-swap"
    );

    // 11. `unleash update apply` réel avec contrôle post-swap réussi -> remplacement atomique + mode 0o755 préservé
    let (code, stdout, stderr) = run_cli(&[
        "update",
        "apply",
        "--manifest-url",
        &manifest_url,
        "--public-key-hex",
        &pub_hex,
        "--key-id",
        "release-2026-12",
        "--target-bin",
        &target_str,
        "--current-version",
        "0.1.0",
        "--allow-insecure-loopback-http",
        "--verify-exec-arg",
        "--self-check",
        "--json",
    ])
    .await;
    assert_eq!(code, Some(0), "apply failed: stderr={stderr}");
    assert!(stderr.is_empty());
    let apply_doc: Value = serde_json::from_str(&stdout).expect("JSON apply");
    assert_eq!(apply_doc["status"], "applied");
    assert_eq!(apply_doc["dry_run"], false);
    assert_eq!(apply_doc["backup_cleaned"], true);
    assert_eq!(apply_doc["target_version"], "0.2.0");
    assert_eq!(apply_doc["artifact_sha256"], expected_sha);
    assert_eq!(
        fs::read(&target_bin).expect("read replaced binary"),
        healthy_artifact,
        "le binaire cible doit être atomiquement remplacé par l'artefact vérifié"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&target_bin)
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o755, "le bit exécutable 0o755 doit être préservé");
    }

    // Aucune sauvegarde orpheline laissée dans le répertoire cible
    let leftovers: Vec<_> = fs::read_dir(sandbox.path())
        .expect("read_dir")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains(".rollback."))
        .collect();
    assert!(
        leftovers.is_empty(),
        "aucun fichier .rollback.* ne doit subsister après succès : {leftovers:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_m7_update_cli_rejects_missing_target_and_http_404_with_f015_codes() {
    let (_pair, pub_hex) = generate_ed25519_keypair();
    let server = FixtureHttpServer::start_with(|_| HashMap::new()).await;

    // 404 sur le manifeste -> code 2 (Usage), jamais 1
    let missing_url = server.url("/missing.json");
    let (code, _, _) = run_cli(&[
        "update",
        "check",
        "--manifest-url",
        &missing_url,
        "--public-key-hex",
        &pub_hex,
        "--allow-insecure-loopback-http",
        "--json",
    ])
    .await;
    assert_eq!(code, Some(2));

    // --target-bin absent -> code 2 (Usage), jamais 1
    let sandbox = local_test_dir("cli-update-missing-target").expect("temp dir");
    let missing_bin = sandbox.path().join("absent-binary");
    let missing_bin_str = missing_bin.display().to_string();
    let (code, _, _) = run_cli(&[
        "update",
        "apply",
        "--manifest-url",
        &missing_url,
        "--public-key-hex",
        &pub_hex,
        "--target-bin",
        &missing_bin_str,
        "--allow-insecure-loopback-http",
        "--json",
    ])
    .await;
    assert_eq!(code, Some(2));
}
