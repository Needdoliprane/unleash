// SPDX-License-Identifier: Apache-2.0
//! Tests de non-régression Track B pour le pont updater GUI (`UPD-001` & `UPD-002`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use unleash_gui::{
    GuiUpdateApplyRequest, GuiUpdaterPolicy, apply_release_update, current_platform_triple,
};
use unleash_testkit::local_test_dir;
use unleash_update::{
    DetachedSignature, MANIFEST_SCHEMA_VERSION, RELEASE_MANIFEST_SIGNATURE_DOMAIN, ReleaseChannel,
    ReleaseManifest, SignedReleaseManifest, TrustedPublicKey,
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
async fn t_audit_upd_001_002_gui_bridge_post_swap_exec_and_timeout_rollback() {
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let pub_bytes: [u8; 32] = pair.public_key().as_ref().try_into().unwrap();
    let trusted = TrustedPublicKey::from_bytes("gui-k", pub_bytes).unwrap();

    let invalid_format = b"Plain text not an executable binary\n".to_vec();
    let hanging_script = b"#!/bin/sh\nsleep 30\n".to_vec();

    let invalid_clone = invalid_format.clone();
    let hanging_clone = hanging_script.clone();
    let srv = FixtureServer::start(move |base| {
        let mut r = HashMap::new();
        r.insert(
            "/invalid.json".into(),
            (
                "application/json",
                sign_artifact(
                    &pair,
                    "gui-k",
                    "0.2.0",
                    &format!("{base}/invalid.bin"),
                    &invalid_clone,
                ),
            ),
        );
        r.insert(
            "/invalid.bin".into(),
            ("application/octet-stream", invalid_clone),
        );
        r.insert(
            "/hang.json".into(),
            (
                "application/json",
                sign_artifact(
                    &pair,
                    "gui-k",
                    "0.2.1",
                    &format!("{base}/hang.bin"),
                    &hanging_clone,
                ),
            ),
        );
        r.insert(
            "/hang.bin".into(),
            ("application/octet-stream", hanging_clone),
        );
        r
    })
    .await;

    let sandbox = local_test_dir("gui-upd-tdd").unwrap();
    let target_bin = sandbox.path().join("unleash-gui-target");
    let old_bytes = b"#!/bin/sh\necho gui-v0.1.0\nexit 0\n".to_vec();
    fs::write(&target_bin, &old_bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&target_bin, fs::Permissions::from_mode(0o755)).unwrap();
    }

    // UPD-001 GUI: signed non-executable text must auto-rollback and reject Applied
    let policy_enoexec =
        GuiUpdaterPolicy::new(srv.url("/invalid.json"), vec![trusted.clone()], &target_bin)
            .unwrap()
            .with_current_version(semver::Version::new(0, 1, 0))
            .with_loopback_http_for_tests(true)
            .with_timeout(Duration::from_secs(2));
    let res = apply_release_update(
        &policy_enoexec,
        &GuiUpdateApplyRequest {
            channel: Some("stable".into()),
            dry_run: false,
            expected_target_version: Some("0.2.0".into()),
        },
    )
    .await;
    assert!(
        res.is_err(),
        "UPD-001 GUI violated: apply_release_update must fail and rollback on ENOEXEC: {res:?}"
    );
    assert_eq!(fs::read(&target_bin).unwrap(), old_bytes);

    // UPD-002 GUI: hanging child must hit bounded timeout, be killed, and rollback
    let policy_hang = GuiUpdaterPolicy::new(srv.url("/hang.json"), vec![trusted], &target_bin)
        .unwrap()
        .with_current_version(semver::Version::new(0, 1, 0))
        .with_loopback_http_for_tests(true)
        .with_timeout(Duration::from_millis(500));
    let started = Instant::now();
    let res_hang = tokio::time::timeout(
        Duration::from_secs(5),
        apply_release_update(
            &policy_hang,
            &GuiUpdateApplyRequest {
                channel: Some("stable".into()),
                dry_run: false,
                expected_target_version: Some("0.2.1".into()),
            },
        ),
    )
    .await
    .expect("UPD-002 GUI violated: post-swap verification hung past 5s");
    assert!(started.elapsed() < Duration::from_secs(4));
    assert!(res_hang.is_err());
    assert_eq!(fs::read(&target_bin).unwrap(), old_bytes);
}
