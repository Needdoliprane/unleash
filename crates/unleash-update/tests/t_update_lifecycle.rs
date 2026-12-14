// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration du cycle de vie de mise à jour `unleash-update` (`Q-16`, `ADR-14`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::Path;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use unleash_update::{
    DetachedSignature, DownloadConfig, MANIFEST_SCHEMA_VERSION, OrphanReconciliation,
    RELEASE_MANIFEST_SIGNATURE_DOMAIN, ReleaseChannel, ReleaseManifest, SignedReleaseManifest,
    TrustedPublicKey, UpdateError, UpdatePolicy, apply_atomic_update_with_timestamp,
    download_verified_artifact, enforce_update_policy, execute_signed_update,
    inspect_orphan_rollbacks, reconcile_orphan_rollbacks, validate_asset_url,
    verify_manifest_signature, verify_signed_manifest, verify_signed_manifest_for_policy,
};

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn generate_signing_key(key_id: &str) -> (Ed25519KeyPair, TrustedPublicKey) {
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("Ed25519 PKCS#8");
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("Ed25519 keypair");
    let pub_bytes: [u8; 32] = pair
        .public_key()
        .as_ref()
        .try_into()
        .expect("Ed25519 public key is 32 bytes");
    let trusted = TrustedPublicKey::from_bytes(key_id, pub_bytes).expect("trusted key");
    (pair, trusted)
}

fn sign_manifest(
    manifest: &ReleaseManifest,
    key_id: &str,
    pair: &Ed25519KeyPair,
) -> SignedReleaseManifest {
    let canonical = serde_jcs::to_vec(manifest).expect("RFC 8785 canonicalization");
    let mut payload = Vec::with_capacity(
        RELEASE_MANIFEST_SIGNATURE_DOMAIN
            .len()
            .saturating_add(canonical.len()),
    );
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

fn sample_manifest(
    version: &str,
    channel: ReleaseChannel,
    asset_url: &str,
    payload: &[u8],
) -> ReleaseManifest {
    ReleaseManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        version: semver::Version::parse(version).expect("valid semver"),
        channel,
        platform: String::from("aarch64-apple-darwin"),
        asset_url: asset_url.to_owned(),
        sha256: sha256_hex(payload),
        size_bytes: u64::try_from(payload.len()).expect("payload size fits u64"),
        min_compatible_version: Some(semver::Version::new(0, 1, 0)),
    }
}

#[test]
fn t_q16_001_manifest_ed25519_verification_and_rotation() {
    let payload = b"unleash-release-binary-v0.2.0";
    let (key_v1, trusted_v1) = generate_signing_key("release-key-2026-01");
    let (key_v2, trusted_v2) = generate_signing_key("release-key-2026-02");
    let keyring = [trusted_v1, trusted_v2];

    let manifest = sample_manifest(
        "0.2.0",
        ReleaseChannel::Stable,
        "https://releases.ovpt.example/unleash-0.2.0.tar.gz",
        payload,
    );
    let signed_v2 = sign_manifest(&manifest, "release-key-2026-02", &key_v2);

    // 1. Valid signature with key rotation (signed by key v2 among [v1, v2])
    verify_signed_manifest(&signed_v2, &keyring).expect("valid manifest with key rotation");

    // 2. JSON with reordered keys & arbitrary whitespace verifies against same RFC 8785 signature
    let reordered_raw = format!(
        r#"{{
            "signature": {{
                "signature_base64": "{}",
                "key_id": "release-key-2026-02"
            }},
            "manifest": {{
                "size_bytes": {},
                "sha256": "{}",
                "asset_url": "{}",
                "platform": "aarch64-apple-darwin",
                "channel": "stable",
                "version": "0.2.0",
                "schema_version": 1,
                "min_compatible_version": "0.1.0"
            }}
        }}"#,
        signed_v2.signature.signature_base64,
        manifest.size_bytes,
        manifest.sha256,
        manifest.asset_url
    );
    let reparsed =
        SignedReleaseManifest::parse_strict_json(&reordered_raw).expect("strict parse succeeds");
    verify_signed_manifest(&reparsed, &keyring)
        .expect("RFC 8785 canonical signature remains valid regardless of JSON key ordering");

    // 3. Unknown key_id must fail even if signed with a different trusted private key
    let unknown_signed = sign_manifest(&manifest, "unknown-key-id", &key_v1);
    let err = verify_manifest_signature(
        &unknown_signed.manifest,
        &unknown_signed.signature,
        &keyring,
    )
    .expect_err("unknown key_id rejected");
    assert!(
        matches!(err, UpdateError::UnknownKeyId { .. }),
        "got: {err:?}"
    );
}

#[test]
fn t_q16_001b_manifest_rejects_tampering_and_unknown_fields() {
    let payload = b"unleash-release-binary-v0.2.0";
    let (key_v2, trusted_v2) = generate_signing_key("release-key-2026-02");
    let keyring = [trusted_v2];

    let manifest = sample_manifest(
        "0.2.0",
        ReleaseChannel::Stable,
        "https://releases.ovpt.example/unleash-0.2.0.tar.gz",
        payload,
    );
    let signed_v2 = sign_manifest(&manifest, "release-key-2026-02", &key_v2);

    let mut tampered = signed_v2.clone();
    tampered.manifest.size_bytes += 1;
    let err = verify_signed_manifest(&tampered, &keyring).expect_err("tampered manifest rejected");
    assert!(matches!(err, UpdateError::InvalidSignature), "got: {err:?}");

    let mut bad_sig = signed_v2.clone();
    let mut raw_sig = BASE64_STANDARD
        .decode(&bad_sig.signature.signature_base64)
        .expect("decode sig");
    if let Some(first) = raw_sig.first_mut() {
        *first ^= 0xff;
    }
    bad_sig.signature.signature_base64 = BASE64_STANDARD.encode(&raw_sig);
    let err = verify_signed_manifest(&bad_sig, &keyring).expect_err("altered signature rejected");
    assert!(matches!(err, UpdateError::InvalidSignature), "got: {err:?}");

    let unknown_field_json = format!(
        r#"{{
            "manifest": {{
                "schema_version": 1,
                "version": "0.2.0",
                "channel": "stable",
                "platform": "aarch64-apple-darwin",
                "asset_url": "https://releases.ovpt.example/unleash.tar.gz",
                "sha256": "{}",
                "size_bytes": {},
                "unexpected_extra": true
            }},
            "signature": {{
                "key_id": "release-key-2026-02",
                "signature_base64": "{}"
            }}
        }}"#,
        manifest.sha256, manifest.size_bytes, signed_v2.signature.signature_base64
    );
    let err = SignedReleaseManifest::parse_strict_json(&unknown_field_json)
        .expect_err("unknown field must be rejected");
    assert!(
        matches!(err, UpdateError::InvalidManifest(_)),
        "got: {err:?}"
    );
}

#[test]
fn t_q16_002_version_and_channel_anti_downgrade_policy() {
    let payload = b"binary-bytes";
    let (pair, trusted) = generate_signing_key("k1");
    let keyring = [trusted];

    let policy_stable = UpdatePolicy::new(
        semver::Version::new(0, 2, 0),
        "aarch64-apple-darwin",
        ReleaseChannel::Stable,
    );

    // 1. Nominal upgrade accepted
    let upgrade = sample_manifest(
        "0.3.0",
        ReleaseChannel::Stable,
        "https://releases.ovpt.example/unleash-0.3.0.tar.gz",
        payload,
    );
    let signed_upgrade = sign_manifest(&upgrade, "k1", &pair);
    verify_signed_manifest_for_policy(&signed_upgrade, &keyring, &policy_stable)
        .expect("nominal upgrade accepted");

    // 2. Downgrade rejected
    let downgrade = sample_manifest(
        "0.1.9",
        ReleaseChannel::Stable,
        "https://releases.ovpt.example/unleash-0.1.9.tar.gz",
        payload,
    );
    let err = enforce_update_policy(&downgrade, &policy_stable).expect_err("downgrade rejected");
    assert!(
        matches!(err, UpdateError::DowngradeRejected { .. }),
        "got: {err:?}"
    );

    // 3. Same version rejected by default, accepted only with allow_reinstall
    let same = sample_manifest(
        "0.2.0",
        ReleaseChannel::Stable,
        "https://releases.ovpt.example/unleash-0.2.0.tar.gz",
        payload,
    );
    let err = enforce_update_policy(&same, &policy_stable).expect_err("same version rejected");
    assert!(
        matches!(err, UpdateError::SameVersionRejected { .. }),
        "got: {err:?}"
    );
    let policy_reinstall = policy_stable.clone().with_allow_reinstall(true);
    enforce_update_policy(&same, &policy_reinstall).expect("explicit reinstall accepted");

    // 4. Pre-release rejected on stable channel (even if manifest claims channel=stable)
    let prerelease_on_stable = sample_manifest(
        "0.3.0-rc.1",
        ReleaseChannel::Stable,
        "https://releases.ovpt.example/unleash-0.3.0-rc.1.tar.gz",
        payload,
    );
    let err = enforce_update_policy(&prerelease_on_stable, &policy_stable)
        .expect_err("pre-release rejected on stable");
    assert!(
        matches!(err, UpdateError::PrereleaseRejectedOnStable { .. }),
        "got: {err:?}"
    );

    // Beta manifest on stable policy rejected
    let beta_manifest = sample_manifest(
        "0.3.0-beta.1",
        ReleaseChannel::Beta,
        "https://releases.ovpt.example/unleash-0.3.0-beta.1.tar.gz",
        payload,
    );
    let err = enforce_update_policy(&beta_manifest, &policy_stable)
        .expect_err("beta channel rejected on stable policy");
    assert!(
        matches!(
            err,
            UpdateError::ChannelMismatch { .. } | UpdateError::PrereleaseRejectedOnStable { .. }
        ),
        "got: {err:?}"
    );

    // Beta policy accepts beta pre-release
    let policy_beta = UpdatePolicy::new(
        semver::Version::new(0, 2, 0),
        "aarch64-apple-darwin",
        ReleaseChannel::Beta,
    );
    enforce_update_policy(&beta_manifest, &policy_beta).expect("beta pre-release accepted on beta");

    // Below min_compatible_version rejected
    let mut incompat = upgrade;
    incompat.min_compatible_version = Some(semver::Version::new(0, 2, 1));
    let err = enforce_update_policy(&incompat, &policy_stable)
        .expect_err("below min_compatible_version rejected");
    assert!(
        matches!(err, UpdateError::BelowMinCompatibleVersion { .. }),
        "got: {err:?}"
    );
}

async fn spawn_http_fixture_server(
    responses: Vec<(String, Vec<u8>)>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback TcpListener");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        for (headers, body) in responses {
            let (mut socket, _) = listener.accept().await.expect("accept connection");
            let mut req_buf = [0_u8; 2048];
            let _ = socket.read(&mut req_buf).await;
            let _ = socket.write_all(headers.as_bytes()).await;
            let _ = socket.write_all(&body).await;
            let _ = socket.shutdown().await;
        }
    });
    (format!("http://{addr}"), handle)
}

fn build_download_fixture_responses(valid_payload: &[u8]) -> Vec<(String, Vec<u8>)> {
    let bad_hash_payload = b"corrupted-binary-payload-with-different-bytes!!".to_vec();
    let oversized_payload = vec![b'A'; 4096];

    let resp_ok = (
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            valid_payload.len()
        ),
        valid_payload.to_vec(),
    );
    let resp_bad_hash = (
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            bad_hash_payload.len()
        ),
        bad_hash_payload,
    );
    let chunk_hex = format!("{:x}", oversized_payload.len());
    let mut chunked_body = Vec::new();
    chunked_body.extend_from_slice(chunk_hex.as_bytes());
    chunked_body.extend_from_slice(b"\r\n");
    chunked_body.extend_from_slice(&oversized_payload);
    chunked_body.extend_from_slice(b"\r\n0\r\n\r\n");
    let resp_stream_oversize = (
        String::from("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"),
        chunked_body,
    );
    let resp_header_oversize = (
        String::from("HTTP/1.1 200 OK\r\nContent-Length: 999999\r\nConnection: close\r\n\r\n"),
        b"tiny".to_vec(),
    );
    vec![
        resp_ok,
        resp_bad_hash,
        resp_stream_oversize,
        resp_header_oversize,
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_q16_003_bounded_download_loopback_and_rejections() {
    let valid_payload = b"valid-unleash-binary-payload-for-streaming-sha256".to_vec();
    let (base_url, server) =
        spawn_http_fixture_server(build_download_fixture_responses(&valid_payload)).await;

    let staging = tempfile::tempdir().expect("staging tempdir");
    let config = DownloadConfig::new(staging.path(), 512).with_loopback_http_for_tests(true);

    // 1. Nominal bounded download
    let manifest_ok = sample_manifest(
        "0.2.0",
        ReleaseChannel::Stable,
        &format!("{base_url}/unleash-ok.bin"),
        &valid_payload,
    );
    let staged = download_verified_artifact(&manifest_ok, &config)
        .await
        .expect("nominal loopback download succeeds");
    assert_eq!(staged.size_bytes(), valid_payload.len() as u64);
    assert_eq!(staged.sha256(), manifest_ok.sha256);
    assert_eq!(fs::read(staged.path()).expect("read staged"), valid_payload);
    drop(staged);

    // 2. Invalid SHA-256 rejected and staging temp file cleaned up
    let mut manifest_bad_hash = sample_manifest(
        "0.2.0",
        ReleaseChannel::Stable,
        &format!("{base_url}/unleash-badhash.bin"),
        b"corrupted-binary-payload-with-different-bytes!!",
    );
    manifest_bad_hash.sha256 = sha256_hex(b"completely-different-expected-digest");
    let err = download_verified_artifact(&manifest_bad_hash, &config)
        .await
        .expect_err("invalid SHA-256 rejected");
    assert!(
        matches!(err, UpdateError::ChecksumMismatch { .. }),
        "got: {err:?}"
    );

    // 3. Stream exceeding max_bytes cut immediately before OOM
    let mut manifest_stream_over = sample_manifest(
        "0.2.0",
        ReleaseChannel::Stable,
        &format!("{base_url}/unleash-stream-over.bin"),
        &valid_payload,
    );
    manifest_stream_over.size_bytes = 512;
    let err = download_verified_artifact(&manifest_stream_over, &config)
        .await
        .expect_err("stream exceeding max_bytes rejected");
    assert!(
        matches!(
            err,
            UpdateError::DownloadTooLarge { .. } | UpdateError::SizeMismatch { .. }
        ),
        "got: {err:?}"
    );

    // 4. Content-Length exceeding max_bytes rejected before body read
    let mut manifest_header_over = manifest_stream_over;
    manifest_header_over.asset_url = format!("{base_url}/unleash-header-over.bin");
    let err = download_verified_artifact(&manifest_header_over, &config)
        .await
        .expect_err("Content-Length exceeding max_bytes rejected");
    assert!(
        matches!(
            err,
            UpdateError::DownloadTooLarge { .. } | UpdateError::SizeMismatch { .. }
        ),
        "got: {err:?}"
    );

    // 5. Non-loopback HTTP URL strictly refused even when allow_insecure_loopback_http = true
    let manifest_non_loopback = sample_manifest(
        "0.2.0",
        ReleaseChannel::Stable,
        "http://releases.example.com/unleash.bin",
        &valid_payload,
    );
    let err = download_verified_artifact(&manifest_non_loopback, &config)
        .await
        .expect_err("non-loopback http:// must be rejected");
    assert!(
        matches!(err, UpdateError::InsecureUrlRejected(_)),
        "got: {err:?}"
    );

    // 6. Loopback HTTP URL refused by default when allow_insecure_loopback_http = false
    let strict_config = DownloadConfig::new(staging.path(), 512);
    let err = download_verified_artifact(&manifest_ok, &strict_config)
        .await
        .expect_err("loopback http:// must be rejected when HTTPS-only is active");
    assert!(
        matches!(err, UpdateError::InsecureUrlRejected(_)),
        "got: {err:?}"
    );

    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
    let leftovers: Vec<_> = fs::read_dir(staging.path())
        .expect("read staging dir")
        .collect();
    assert!(
        leftovers.is_empty(),
        "staging dir should be clean, found {leftovers:?}"
    );
}

#[test]
fn t_q16_004_atomic_swap_nominal_preserves_permissions_and_cleans_backup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target_path = dir.path().join("unleash");
    let staged_path = dir.path().join("unleash.staged");

    let old_bytes = b"old-binary-v0.1.0";
    let new_bytes = b"new-binary-v0.2.0";
    fs::write(&target_path, old_bytes).expect("write old binary");
    fs::write(&staged_path, new_bytes).expect("write staged binary");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = fs::metadata(&target_path).expect("meta").permissions();
        perms.set_mode(0o750);
        fs::set_permissions(&target_path, perms).expect("chmod 0o750");

        let mut staged_perms = fs::metadata(&staged_path).expect("meta").permissions();
        staged_perms.set_mode(0o600);
        fs::set_permissions(&staged_path, staged_perms).expect("chmod 0o600");
    }

    let expected_hash = sha256_hex(new_bytes);
    let receipt = apply_atomic_update_with_timestamp(
        &target_path,
        &staged_path,
        &expected_hash,
        1_700_000_000,
        |installed| {
            let observed = fs::read(installed).map_err(|e| e.to_string())?;
            if observed != new_bytes {
                return Err(String::from("observed bytes mismatch"));
            }
            Ok(())
        },
    )
    .expect("atomic swap succeeds");

    assert!(receipt.backup_cleaned);
    assert_eq!(receipt.installed_sha256, expected_hash);
    assert_eq!(fs::read(&target_path).expect("read new"), new_bytes);
    assert!(
        !receipt.backup_path.exists(),
        "backup must be removed after confirmation"
    );
    assert!(
        inspect_orphan_rollbacks(&target_path)
            .expect("inspect rollbacks")
            .is_empty()
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&target_path)
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o750, "executable permissions must be preserved");
    }
}

#[test]
fn t_q16_005_post_swap_rollback_and_critical_failure() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target_path = dir.path().join("unleash");
    let staged_path = dir.path().join("unleash.staged");

    let old_bytes = b"old-healthy-binary-v0.1.0";
    let old_hash = sha256_hex(old_bytes);
    let new_bytes = b"broken-binary-v0.2.0";
    let new_hash = sha256_hex(new_bytes);

    fs::write(&target_path, old_bytes).expect("write old");
    fs::write(&staged_path, new_bytes).expect("write staged");

    // 1. Healthcheck fails -> automatic atomic rollback restores exact old bytes & hash
    let err = apply_atomic_update_with_timestamp(
        &target_path,
        &staged_path,
        &new_hash,
        1_700_000_001,
        |_installed| Err(String::from("self-test exited with code 42")),
    )
    .expect_err("failed healthcheck must return error");

    assert!(
        err.is_rolled_back(),
        "must report rollback succeeded: {err:?}"
    );
    assert!(!err.is_critical_rollback_failure());
    assert!(
        matches!(
            err,
            UpdateError::PostSwapVerificationFailedRolledBack { .. }
        ),
        "got: {err:?}"
    );
    let restored_bytes = fs::read(&target_path).expect("read restored target");
    assert_eq!(restored_bytes, old_bytes);
    assert_eq!(sha256_hex(&restored_bytes), old_hash);
    assert!(
        inspect_orphan_rollbacks(&target_path)
            .expect("no orphan after successful rollback")
            .is_empty()
    );

    // 2. Critical failure: healthcheck corrupts target into a non-empty directory so POSIX rename fails even as root
    let staged_path_2 = dir.path().join("unleash.staged2");
    fs::write(&staged_path_2, new_bytes).expect("write staged 2");
    let err = apply_atomic_update_with_timestamp(
        &target_path,
        &staged_path_2,
        &new_hash,
        1_700_000_002,
        |installed| {
            fs::remove_file(installed).map_err(|e| e.to_string())?;
            fs::create_dir_all(installed).map_err(|e| e.to_string())?;
            fs::write(installed.join("blocker"), b"cannot-overwrite-dir")
                .map_err(|e| e.to_string())?;
            Err(String::from("simulated catastrophic target replacement"))
        },
    )
    .expect_err("critical rollback failure must be reported");

    assert!(
        err.is_critical_rollback_failure(),
        "must distinguish critical rollback failure: {err:?}"
    );
    assert!(!err.is_rolled_back());
    match &err {
        UpdateError::PostSwapRollbackFailed { backup_path, .. } => {
            assert!(backup_path.exists(), "backup must remain preserved on disk");
            assert_eq!(fs::read(backup_path).expect("read backup"), old_bytes);
        }
        other => panic!("expected PostSwapRollbackFailed, got {other:?}"),
    }

    // 3. Orphan reconciliation: interrupted swap with missing target restores from backup
    let orphan_dir = tempfile::tempdir().expect("orphan tempdir");
    let orphan_target = orphan_dir.path().join("unleash");
    let orphan_backup = orphan_dir.path().join("unleash.rollback.1700000003");
    fs::write(&orphan_backup, old_bytes).expect("write orphan backup");
    let recon = reconcile_orphan_rollbacks(&orphan_target, None)
        .expect("reconcile restores missing target from orphan");
    assert_eq!(
        recon,
        OrphanReconciliation::RestoredInterruptedTarget {
            restored_from: orphan_backup
        }
    );
    assert_eq!(fs::read(&orphan_target).expect("restored"), old_bytes);
}

#[test]
fn t_q16_006_static_no_daemon_or_sqlite_dependencies() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
        .unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned());
    let manifest_path = Path::new(&manifest_dir).join("Cargo.toml");
    let cargo_toml = fs::read_to_string(&manifest_path).expect("read unleash-update Cargo.toml");

    let forbidden = [
        "rusqlite",
        "sqlx",
        "unleash-store",
        "unleash-daemon",
        "unleash-client",
    ];
    for line in cargo_toml.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
            continue;
        }
        let key = trimmed.split(&['=', '.'][..]).next().map_or("", str::trim);
        assert!(
            !forbidden.contains(&key),
            "forbidden dependency '{key}' found in {}",
            manifest_path.display()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_q16_007_end_to_end_signed_update_pipeline() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target_path = dir.path().join("unleash");
    let old_bytes = b"old-v0.1.0";
    let new_bytes = b"signed-v0.2.0-release-binary";
    fs::write(&target_path, old_bytes).expect("write old target");

    let resp = (
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            new_bytes.len()
        ),
        new_bytes.to_vec(),
    );
    let (base_url, server) = spawn_http_fixture_server(vec![resp]).await;

    let (pair, trusted) = generate_signing_key("release-key-e2e");
    let manifest = sample_manifest(
        "0.2.0",
        ReleaseChannel::Stable,
        &format!("{base_url}/unleash-0.2.0.bin"),
        new_bytes,
    );
    let signed = sign_manifest(&manifest, "release-key-e2e", &pair);
    let policy = UpdatePolicy::new(
        semver::Version::new(0, 1, 0),
        "aarch64-apple-darwin",
        ReleaseChannel::Stable,
    );
    let download_config = DownloadConfig::new(dir.path(), 1024).with_loopback_http_for_tests(true);

    let receipt = execute_signed_update(
        &signed,
        &[trusted],
        &policy,
        &download_config,
        &target_path,
        |installed| {
            let content = fs::read(installed).map_err(|e| e.to_string())?;
            if content == b"signed-v0.2.0-release-binary" {
                Ok(())
            } else {
                Err(String::from("unexpected bytes"))
            }
        },
    )
    .await
    .expect("end-to-end signed update succeeds");

    assert!(receipt.backup_cleaned);
    assert_eq!(fs::read(&target_path).expect("read updated"), new_bytes);
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[test]
fn t_q16_008_domain_separation_keyring_uniqueness_and_key_id_trim() {
    let payload = b"domain-separation-test";
    let (key_1, trusted_1) = generate_signing_key("k1");
    let (_, unused_dup_first) = generate_signing_key("k2");
    let (_, unused_dup_second) = generate_signing_key("k2");

    let manifest = sample_manifest(
        "0.2.0",
        ReleaseChannel::Stable,
        "https://releases.ovpt.example/unleash-0.2.0.tar.gz",
        payload,
    );

    // 1. Signature without domain prefix must be rejected
    let raw_canonical = serde_jcs::to_vec(&manifest).expect("canonical");
    let raw_sig = key_1.sign(&raw_canonical);
    let unsigned_domain = SignedReleaseManifest {
        manifest: manifest.clone(),
        signature: DetachedSignature {
            key_id: String::from("k1"),
            signature_base64: BASE64_STANDARD.encode(raw_sig.as_ref()),
        },
    };
    let err = verify_signed_manifest(&unsigned_domain, std::slice::from_ref(&trusted_1))
        .expect_err("signature missing domain prefix must be rejected");
    assert!(matches!(err, UpdateError::InvalidSignature), "got: {err:?}");

    // 2. Duplicate key_id on an UNUSED key in keyring must fail validation
    let valid_signed = sign_manifest(&manifest, "k1", &key_1);
    let err = verify_signed_manifest(
        &valid_signed,
        &[trusted_1.clone(), unused_dup_first, unused_dup_second],
    )
    .expect_err("duplicate key_id anywhere in keyring must fail");
    assert!(
        matches!(err, UpdateError::InvalidPublicKey(_)),
        "got: {err:?}"
    );

    // 3. Empty or whitespace-padded key_id rejected in TrustedPublicKey, DetachedSignature, and JSON parse
    assert!(matches!(
        TrustedPublicKey::from_bytes("", [1_u8; 32]),
        Err(UpdateError::InvalidPublicKey(_))
    ));
    assert!(matches!(
        TrustedPublicKey::from_bytes(" k1", [1_u8; 32]),
        Err(UpdateError::InvalidPublicKey(_))
    ));
    assert!(matches!(
        TrustedPublicKey::from_bytes("k1 ", [1_u8; 32]),
        Err(UpdateError::InvalidPublicKey(_))
    ));
    let mut padded_sig = valid_signed.clone();
    padded_sig.signature.key_id = String::from(" k1 ");
    let err = verify_signed_manifest(&padded_sig, &[trusted_1])
        .expect_err("padded signature key_id rejected");
    assert!(
        matches!(err, UpdateError::InvalidSignatureEncoding(_)),
        "got: {err:?}"
    );
    let padded_json = serde_json::to_string(&padded_sig).expect("json");
    assert!(matches!(
        SignedReleaseManifest::parse_strict_json(&padded_json),
        Err(UpdateError::InvalidManifest(_))
    ));
}

#[test]
fn t_q16_009_url_rejects_fragments_empty_userinfo_and_disallowed_schemes() {
    let bad_urls = [
        "https://releases.ovpt.example/unleash.bin#frag",
        "https://releases.ovpt.example/unleash.bin#",
        "https://@evil.example/unleash.bin",
        "https:/@evil.example/unleash.bin",
        "https:\t//@evil.example/unleash.bin",
        "https://:@evil.example/unleash.bin",
        "https://user:pass@evil.example/unleash.bin",
        "ftp://releases.ovpt.example/unleash.bin",
        "file:///tmp/unleash.bin",
    ];
    for url in bad_urls {
        let m = sample_manifest("0.2.0", ReleaseChannel::Stable, url, b"payload");
        assert!(
            m.validate().is_err(),
            "ReleaseManifest::validate must reject {url}"
        );
        assert!(
            matches!(
                validate_asset_url(url, true),
                Err(UpdateError::InsecureUrlRejected(_))
            ),
            "validate_asset_url must reject {url}"
        );
    }
    // '@' inside query parameter is not part of authority and remains allowed
    let ok_query = "https://releases.ovpt.example/download?tag=v0.2.0@stable";
    sample_manifest("0.2.0", ReleaseChannel::Stable, ok_query, b"payload")
        .validate()
        .expect("query '@' is not authority userinfo");
    validate_asset_url(ok_query, false).expect("valid HTTPS URL with query '@'");
}

#[test]
fn t_q16_010_semver_build_metadata_and_platform_mismatch() {
    let payload = b"semver-build-test";
    let policy = UpdatePolicy::new(
        semver::Version::new(0, 2, 0),
        "aarch64-apple-darwin",
        ReleaseChannel::Stable,
    );

    // 0.2.0+meta must be treated as equal to 0.2.0 and rejected unless allow_reinstall=true
    let build_meta = sample_manifest(
        "0.2.0+build.42",
        ReleaseChannel::Stable,
        "https://releases.ovpt.example/unleash.bin",
        payload,
    );
    let err = enforce_update_policy(&build_meta, &policy)
        .expect_err("0.2.0+build.42 must not bypass SameVersionRejected");
    assert!(
        matches!(err, UpdateError::SameVersionRejected { .. }),
        "got: {err:?}"
    );

    let mut policy_with_build = UpdatePolicy::new(
        semver::Version::parse("0.2.0+old").expect("semver"),
        "aarch64-apple-darwin",
        ReleaseChannel::Stable,
    );
    let err = enforce_update_policy(&build_meta, &policy_with_build)
        .expect_err("0.2.0+old vs 0.2.0+build.42 must be rejected");
    assert!(
        matches!(err, UpdateError::SameVersionRejected { .. }),
        "got: {err:?}"
    );
    policy_with_build = policy_with_build.with_allow_reinstall(true);
    enforce_update_policy(&build_meta, &policy_with_build)
        .expect("explicit allow_reinstall permits build metadata reinstall");

    // 0.2.0-rc.1+meta is still a prerelease lower than 0.2.0 even on Beta channel
    let beta_policy = UpdatePolicy::new(
        semver::Version::new(0, 2, 0),
        "aarch64-apple-darwin",
        ReleaseChannel::Beta,
    );
    let prerelease_with_build = sample_manifest(
        "0.2.0-rc.1+build.99",
        ReleaseChannel::Beta,
        "https://releases.ovpt.example/unleash.bin",
        payload,
    );
    let err = enforce_update_policy(&prerelease_with_build, &beta_policy)
        .expect_err("0.2.0-rc.1+build.99 must still be < 0.2.0");
    assert!(
        matches!(err, UpdateError::DowngradeRejected { .. }),
        "got: {err:?}"
    );

    // PlatformMismatch rejected
    let mut wrong_platform = sample_manifest(
        "0.3.0",
        ReleaseChannel::Stable,
        "https://releases.ovpt.example/unleash.bin",
        payload,
    );
    wrong_platform.platform = String::from("x86_64-unknown-linux-gnu");
    let err = enforce_update_policy(&wrong_platform, &policy).expect_err("wrong platform rejected");
    assert!(
        matches!(err, UpdateError::PlatformMismatch { .. }),
        "got: {err:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_q16_011_download_config_bounds_and_http_redirect_rejection() {
    let staging = tempfile::tempdir().expect("staging tempdir");
    let payload = b"redirect-check";

    let mut zero_max = DownloadConfig::new(staging.path(), 0).with_loopback_http_for_tests(true);
    zero_max.max_bytes = 0;
    let m_valid = sample_manifest(
        "0.2.0",
        ReleaseChannel::Stable,
        "http://127.0.0.1:1/unleash.bin",
        payload,
    );
    assert!(matches!(
        download_verified_artifact(&m_valid, &zero_max).await,
        Err(UpdateError::InvalidDownloadConfig(_))
    ));

    let mut zero_timeout =
        DownloadConfig::new(staging.path(), 1024).with_loopback_http_for_tests(true);
    zero_timeout.request_timeout = Duration::ZERO;
    assert!(matches!(
        download_verified_artifact(&m_valid, &zero_timeout).await,
        Err(UpdateError::InvalidDownloadConfig(_))
    ));

    // HTTP 302 redirect must NOT be followed and must fail with HttpStatus { status: 302 }
    let redirect_resp = (
        String::from(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/evil.bin\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        ),
        Vec::new(),
    );
    let (base_url, server) = spawn_http_fixture_server(vec![redirect_resp]).await;
    let m_redirect = sample_manifest(
        "0.2.0",
        ReleaseChannel::Stable,
        &format!("{base_url}/start"),
        payload,
    );
    let cfg = DownloadConfig::new(staging.path(), 1024).with_loopback_http_for_tests(true);
    let err = download_verified_artifact(&m_redirect, &cfg)
        .await
        .expect_err("HTTP 302 redirect must be rejected");
    assert!(
        matches!(err, UpdateError::HttpStatus { status: 302 }),
        "got: {err:?}"
    );
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[cfg(unix)]
#[test]
fn t_q16_012_anti_symlink_and_broken_symlink_protections() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().expect("tempdir");
    let real_old = dir.path().join("real_old");
    let real_new = dir.path().join("real_new");
    let new_bytes = b"new-binary-content";
    let new_hash = sha256_hex(new_bytes);
    fs::write(&real_old, b"old-binary-content").expect("write real_old");
    fs::write(&real_new, new_bytes).expect("write real_new");

    // 1. Symlink as target_path rejected
    let sym_target = dir.path().join("sym_target");
    symlink(&real_old, &sym_target).expect("symlink target");
    let err = apply_atomic_update_with_timestamp(&sym_target, &real_new, &new_hash, 1, |_| Ok(()))
        .expect_err("symlink target must be rejected");
    assert!(
        matches!(err, UpdateError::InvalidTargetPath(_)),
        "got: {err:?}"
    );

    // 2. Symlink as staged_path rejected
    let sym_staged = dir.path().join("sym_staged");
    symlink(&real_new, &sym_staged).expect("symlink staged");
    let err = apply_atomic_update_with_timestamp(&real_old, &sym_staged, &new_hash, 2, |_| Ok(()))
        .expect_err("symlink staged must be rejected");
    assert!(
        matches!(err, UpdateError::InvalidTargetPath(_)),
        "got: {err:?}"
    );

    // 3. Broken symlink at <target>.rollback.<ts> caught by inspect, apply, and reconcile
    let broken_backup = dir.path().join("real_old.rollback.999");
    symlink(dir.path().join("does_not_exist"), &broken_backup).expect("broken backup symlink");
    assert!(inspect_orphan_rollbacks(&real_old).is_err());
    assert!(
        apply_atomic_update_with_timestamp(&real_old, &real_new, &new_hash, 999, |_| Ok(()))
            .is_err()
    );
    assert!(reconcile_orphan_rollbacks(&real_old, None).is_err());
    fs::remove_file(&broken_backup).expect("cleanup broken backup symlink");

    // 4. Broken symlink at target_path caught by reconcile_orphan_rollbacks even with valid backup
    let broken_target = dir.path().join("broken_target");
    symlink(dir.path().join("missing_target"), &broken_target).expect("broken target symlink");
    let valid_backup = dir.path().join("broken_target.rollback.1000");
    fs::write(&valid_backup, b"backup-bytes").expect("write backup");
    assert!(
        reconcile_orphan_rollbacks(&broken_target, None).is_err(),
        "broken symlink target must not be treated as missing"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_q16_013_execute_signed_update_rollback_and_cleanup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target_path = dir.path().join("unleash");
    let old_bytes = b"old-working-v0.1.0";
    let new_bytes = b"bad-new-v0.2.0";
    fs::write(&target_path, old_bytes).expect("write old target");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = fs::metadata(&target_path).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&target_path, perms).expect("chmod 0o755");
    }

    let resp = (
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            new_bytes.len()
        ),
        new_bytes.to_vec(),
    );
    let (base_url, server) = spawn_http_fixture_server(vec![resp]).await;

    let (pair, trusted) = generate_signing_key("release-key-e2e-rb");
    let manifest = sample_manifest(
        "0.2.0",
        ReleaseChannel::Stable,
        &format!("{base_url}/unleash-0.2.0.bin"),
        new_bytes,
    );
    let signed = sign_manifest(&manifest, "release-key-e2e-rb", &pair);
    let policy = UpdatePolicy::new(
        semver::Version::new(0, 1, 0),
        "aarch64-apple-darwin",
        ReleaseChannel::Stable,
    );
    let download_config = DownloadConfig::new(dir.path(), 1024).with_loopback_http_for_tests(true);

    let err = execute_signed_update(
        &signed,
        &[trusted],
        &policy,
        &download_config,
        &target_path,
        |_installed| Err(String::from("post-swap smoke check failed")),
    )
    .await
    .expect_err("failed healthcheck through execute_signed_update must roll back");

    assert!(err.is_rolled_back(), "got: {err:?}");
    assert_eq!(fs::read(&target_path).expect("read restored"), old_bytes);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&target_path)
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o755, "original permissions preserved after rollback");
    }
    let entries: Vec<_> = fs::read_dir(dir.path())
        .expect("read dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, [String::from("unleash")]);
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}
