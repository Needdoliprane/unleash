// SPDX-License-Identifier: Apache-2.0
//! Tests bout-en-bout CLI `unleash update check` et `unleash update apply` (`REQ-DIST-003`, `F015`).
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
    async fn start(routes: HashMap<String, FixtureHttpResponse>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind 127.0.0.1:0");
        let addr = listener.local_addr().expect("local_addr");
        let routes = Arc::new(routes);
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
        Self {
            base_url: format!("http://{addr}"),
            task,
        }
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
async fn t_m7_update_cli_check_dry_run_apply_and_security_rejections() {
    let (pair, pub_hex) = generate_ed25519_keypair();
    let (_other_pair, wrong_pub_hex) = generate_ed25519_keypair();
    let artifact_bytes = b"#!/bin/sh\necho unleash-v0.2.0-verified\n".to_vec();
    let expected_sha = hex::encode(Sha256::digest(&artifact_bytes));

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fixture server");
    let addr = listener.local_addr().expect("local_addr");
    let base_url = format!("http://{addr}");
    let artifact_url = format!("{base_url}/artifact-0.2.0.bin");
    let redirect_artifact_url = format!("{base_url}/redirect-artifact");

    let valid_manifest = make_manifest("0.2.0", &artifact_url, &artifact_bytes);
    let signed_valid = sign_manifest(&valid_manifest, "release-2026-12", &pair);
    let valid_manifest_json = serde_json::to_vec(&signed_valid).expect("json valid");

    let mut bad_sig_manifest = signed_valid.clone();
    let mut raw_sig = BASE64_STANDARD
        .decode(&bad_sig_manifest.signature.signature_base64)
        .expect("decode sig");
    raw_sig[0] ^= 0xff;
    bad_sig_manifest.signature.signature_base64 = BASE64_STANDARD.encode(&raw_sig);
    let bad_sig_json = serde_json::to_vec(&bad_sig_manifest).expect("json bad sig");

    let redirect_manifest = make_manifest("0.2.0", &redirect_artifact_url, &artifact_bytes);
    let signed_redirect = sign_manifest(&redirect_manifest, "release-2026-12", &pair);
    let redirect_manifest_json = serde_json::to_vec(&signed_redirect).expect("json redirect");

    let mut routes = HashMap::new();
    routes.insert(
        String::from("/manifest.json"),
        FixtureHttpResponse::ok("application/json", valid_manifest_json),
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
        FixtureHttpResponse::ok("application/octet-stream", artifact_bytes.clone()),
    );
    routes.insert(
        String::from("/redirect-artifact"),
        FixtureHttpResponse::redirect(&artifact_url),
    );

    let routes = Arc::new(routes);
    let server_task = tokio::spawn(async move {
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

    let manifest_url = format!("{base_url}/manifest.json");
    let bad_sig_url = format!("{base_url}/bad-sig.json");
    let redirect_manifest_url = format!("{base_url}/redirect-manifest.json");

    // 1. `unleash update check` -> update_available (code 0)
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
        "--json",
    ])
    .await;
    assert_eq!(code, Some(6), "downgrade must fail with 6: stderr={stderr}");

    // 5. Rejet usage invalide (`--public-key-hex` malformé, URL HTTP non-loopback) -> code 2
    let (code, _, _) = run_cli(&[
        "update",
        "check",
        "--manifest-url",
        &manifest_url,
        "--public-key-hex",
        "deadbeef",
        "--json",
    ])
    .await;
    assert_eq!(code, Some(2));

    let (code, _, _) = run_cli(&[
        "update",
        "check",
        "--manifest-url",
        "http://releases.untrusted.example/manifest.json",
        "--public-key-hex",
        &pub_hex,
        "--json",
    ])
    .await;
    assert_eq!(code, Some(2));

    // Préparer un binaire cible sur disque local temporaire
    let sandbox = local_test_dir("cli-update-apply").expect("local temp dir");
    let target_bin = sandbox.path().join("unleash");
    let original_bytes = b"#!/bin/sh\necho unleash-v0.1.0-old\n".to_vec();
    fs::write(&target_bin, &original_bytes).expect("write old target");
    let target_str = target_bin.display().to_string();

    // 6. `unleash update apply --dry-run` : vérifie + télécharge + SHA-256 sans muter la cible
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

    // 7. Rejet redirection HTTP 302 pendant `apply` -> code 6, cible intacte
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

    // 8. Rejet réinstallation même version sur `apply` -> code 4 (Conflict), cible intacte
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
        "--json",
    ])
    .await;
    assert_eq!(code, Some(4), "same version conflict: stderr={stderr}");
    assert_eq!(
        fs::read(&target_bin).expect("read after same-version"),
        original_bytes
    );

    // 9. `unleash update apply` réel -> remplacement atomique vérifié (code 0)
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
        artifact_bytes,
        "le binaire cible doit être atomiquement remplacé par l'artefact vérifié"
    );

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

    server_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_m7_update_cli_rejects_missing_target_and_http_404_with_f015_codes() {
    let (_pair, pub_hex) = generate_ed25519_keypair();
    let server = FixtureHttpServer::start(HashMap::new()).await;

    // 404 sur le manifeste -> code 2 (Usage), jamais 1
    let missing_url = server.url("/missing.json");
    let (code, _, _) = run_cli(&[
        "update",
        "check",
        "--manifest-url",
        &missing_url,
        "--public-key-hex",
        &pub_hex,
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
        "--json",
    ])
    .await;
    assert_eq!(code, Some(2));
}
