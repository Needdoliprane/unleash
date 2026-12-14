// SPDX-License-Identifier: Apache-2.0
//! Suite adversaire M58 `unleash-update` (`Q-16`, `ADR-14`) :
//! vérification Ed25519 RFC 8785, rotation clés, anti-downgrade, anti-tamper binaire,
//! contrôle URL d'artefact, échange atomique avec rollback automatique et réconciliation orpheline.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::fs;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use sha2::{Digest as _, Sha256};
use unleash_update::{
    DetachedSignature, MANIFEST_SCHEMA_VERSION, OrphanReconciliation,
    RELEASE_MANIFEST_SIGNATURE_DOMAIN, ReleaseChannel, ReleaseManifest, SignedReleaseManifest,
    TrustedPublicKey, UpdateError, UpdatePolicy, apply_atomic_update,
    compute_file_sha256_streaming, enforce_update_policy, inspect_orphan_rollbacks,
    reconcile_orphan_rollbacks, validate_asset_url, verify_file_digest_and_size,
    verify_signed_manifest, verify_signed_manifest_for_policy,
};

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn generate_key(key_id: &str) -> (Ed25519KeyPair, TrustedPublicKey) {
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("pkcs8");
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("keypair");
    let pub_bytes: [u8; 32] = pair.public_key().as_ref().try_into().expect("32 bytes");
    let trusted = TrustedPublicKey::from_bytes(key_id, pub_bytes).expect("trusted key");
    (pair, trusted)
}

fn sign(manifest: &ReleaseManifest, key_id: &str, pair: &Ed25519KeyPair) -> SignedReleaseManifest {
    let canonical = serde_jcs::to_vec(manifest).expect("jcs");
    let mut msg = Vec::with_capacity(RELEASE_MANIFEST_SIGNATURE_DOMAIN.len() + canonical.len());
    msg.extend_from_slice(RELEASE_MANIFEST_SIGNATURE_DOMAIN);
    msg.extend_from_slice(&canonical);
    let sig = pair.sign(&msg);
    SignedReleaseManifest {
        manifest: manifest.clone(),
        signature: DetachedSignature {
            key_id: key_id.to_owned(),
            signature_base64: BASE64_STANDARD.encode(sig.as_ref()),
        },
    }
}

fn make_manifest(version: &str, channel: ReleaseChannel, payload: &[u8]) -> ReleaseManifest {
    ReleaseManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        version: semver::Version::parse(version).expect("semver"),
        channel,
        platform: String::from("aarch64-apple-darwin"),
        asset_url: String::from("https://releases.unleash.example/v1/unleash.tar.gz"),
        sha256: sha256_hex(payload),
        size_bytes: u64::try_from(payload.len()).expect("len"),
        min_compatible_version: Some(semver::Version::new(1, 0, 0)),
    }
}

fn stable_policy(current: &str) -> UpdatePolicy {
    UpdatePolicy {
        current_version: semver::Version::parse(current).expect("semver"),
        allowed_channel: ReleaseChannel::Stable,
        target_platform: String::from("aarch64-apple-darwin"),
        allow_reinstall: false,
    }
}

#[test]
fn m58_01_valid_ed25519_signature_passes_under_active_key() {
    let (pair, trusted) = generate_key("release-2026-q4");
    let manifest = make_manifest("1.2.0", ReleaseChannel::Stable, b"release-binary-v1.2.0");
    let signed = sign(&manifest, "release-2026-q4", &pair);
    assert!(
        verify_signed_manifest_for_policy(&signed, &[trusted], &stable_policy("1.1.0")).is_ok()
    );
}

#[test]
fn m58_02_key_rotation_accepts_previous_trusted_key_and_rejects_unknown_kid() {
    let (old_pair, old_trusted) = generate_key("release-2026-q3");
    let (_new_pair, new_trusted) = generate_key("release-2026-q4");
    let (rogue_pair, _) = generate_key("rogue-key");
    let manifest = make_manifest("1.2.0", ReleaseChannel::Stable, b"rotated-binary");

    let signed_old = sign(&manifest, "release-2026-q3", &old_pair);
    assert!(
        verify_signed_manifest(&signed_old, &[old_trusted.clone(), new_trusted.clone()]).is_ok()
    );

    let signed_rogue = sign(&manifest, "rogue-key", &rogue_pair);
    let err = verify_signed_manifest(&signed_rogue, &[old_trusted, new_trusted]).unwrap_err();
    assert!(matches!(err, UpdateError::UnknownKeyId { .. }));
}

#[test]
fn m58_03_single_bit_tamper_in_manifest_version_invalidates_signature() {
    let (pair, trusted) = generate_key("k1");
    let manifest = make_manifest("1.2.0", ReleaseChannel::Stable, b"clean");
    let mut signed = sign(&manifest, "k1", &pair);
    signed.manifest.version = semver::Version::new(1, 2, 1);
    let err = verify_signed_manifest(&signed, &[trusted]).unwrap_err();
    assert!(matches!(err, UpdateError::InvalidSignature));
}

#[test]
fn m58_04_single_bit_tamper_in_signature_bytes_rejected() {
    let (pair, trusted) = generate_key("k1");
    let manifest = make_manifest("1.2.0", ReleaseChannel::Stable, b"clean");
    let mut signed = sign(&manifest, "k1", &pair);
    let mut raw = BASE64_STANDARD
        .decode(&signed.signature.signature_base64)
        .expect("b64");
    raw[0] ^= 0x01;
    signed.signature.signature_base64 = BASE64_STANDARD.encode(raw);
    assert!(matches!(
        verify_signed_manifest(&signed, &[trusted]),
        Err(UpdateError::InvalidSignature)
    ));
}

#[test]
fn m58_05_anti_downgrade_blocks_older_and_equal_versions() {
    let policy = stable_policy("1.5.0");
    let older = make_manifest("1.4.9", ReleaseChannel::Stable, b"old");
    let equal = make_manifest("1.5.0", ReleaseChannel::Stable, b"same");
    assert!(matches!(
        enforce_update_policy(&older, &policy),
        Err(UpdateError::DowngradeRejected { .. })
    ));
    assert!(matches!(
        enforce_update_policy(&equal, &policy),
        Err(UpdateError::SameVersionRejected { .. })
    ));
}

#[test]
fn m58_06_channel_and_platform_mismatch_rejected_fail_closed() {
    let policy = stable_policy("1.0.0");
    let beta = make_manifest("1.1.0", ReleaseChannel::Beta, b"beta");
    assert!(matches!(
        enforce_update_policy(&beta, &policy),
        Err(UpdateError::ChannelMismatch { .. })
    ));

    let mut wrong_arch = make_manifest("1.1.0", ReleaseChannel::Stable, b"x86");
    wrong_arch.platform = String::from("x86_64-unknown-linux-gnu");
    assert!(matches!(
        enforce_update_policy(&wrong_arch, &policy),
        Err(UpdateError::PlatformMismatch { .. })
    ));
}

#[test]
fn m58_07_closed_manifest_schema_rejects_unknown_json_fields() {
    let (pair, _) = generate_key("k1");
    let manifest = make_manifest("1.2.0", ReleaseChannel::Stable, b"payload");
    let signed = sign(&manifest, "k1", &pair);
    let mut value = serde_json::to_value(&signed).expect("to_value");
    value["manifest"]["injected_backdoor"] = serde_json::json!(true);
    let parsed = serde_json::from_value::<SignedReleaseManifest>(value);
    assert!(parsed.is_err(), "deny_unknown_fields must reject extra key");
}

#[test]
fn m58_08_validate_asset_url_blocks_http_file_javascript_and_userinfo() {
    assert!(validate_asset_url("https://releases.unleash.example/v1/bin.tgz", false).is_ok());
    for bad in [
        "http://releases.unleash.example/v1/bin.tgz",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "https://user:secret@releases.unleash.example/v1/bin.tgz",
        "ftp://releases.unleash.example/bin.tgz",
        "not-a-url",
    ] {
        assert!(
            validate_asset_url(bad, false).is_err(),
            "asset url must be rejected: {bad}"
        );
    }
}

#[test]
fn m58_09_streaming_sha256_detects_single_byte_file_corruption() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("artifact.bin");
    let payload = b"unleash-release-artifact-content-v1.2.0";
    fs::write(&file, payload).expect("write");

    let (size, digest) = compute_file_sha256_streaming(&file).expect("digest");
    assert_eq!(size, u64::try_from(payload.len()).unwrap());
    assert_eq!(digest, sha256_hex(payload));
    assert!(verify_file_digest_and_size(&file, size, &digest).is_ok());

    let mut tampered = payload.to_vec();
    tampered[5] ^= 0xff;
    fs::write(&file, &tampered).expect("write tampered");
    assert!(matches!(
        verify_file_digest_and_size(&file, size, &digest),
        Err(UpdateError::ChecksumMismatch { .. })
    ));
    assert!(matches!(
        verify_file_digest_and_size(&file, size + 1, &digest),
        Err(UpdateError::SizeMismatch { .. })
    ));
}

#[test]
fn m58_10_atomic_swap_rolls_back_cleanly_when_post_swap_health_check_fails() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("unleashd");
    let staged = dir.path().join("unleashd.staged");
    let original_bytes = b"ORIGINAL-HEALTHY-BINARY-V1.0.0";
    let broken_bytes = b"BROKEN-NEW-BINARY-V1.1.0";
    fs::write(&target, original_bytes).expect("write original");
    fs::write(&staged, broken_bytes).expect("write staged");

    let expected_sha = sha256_hex(broken_bytes);
    let err = apply_atomic_update(&target, &staged, &expected_sha, |_| {
        Err(String::from("post-swap health check failed"))
    })
    .unwrap_err();
    assert!(err.is_rolled_back(), "unexpected error: {err:?}");
    assert_eq!(
        fs::read(&target).expect("read restored"),
        original_bytes,
        "target binary must be atomically restored after failed health check"
    );
}

#[test]
fn m58_11_atomic_swap_rejects_digest_mismatch_before_touching_target() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("unleash");
    let staged = dir.path().join("unleash.staged");
    fs::write(&target, b"STABLE-BINARY").expect("write target");
    fs::write(&staged, b"CORRUPTED-STAGED").expect("write staged");

    let wrong_sha = sha256_hex(b"EXPECTED-DIFFERENT-BYTES");
    let err = apply_atomic_update(&target, &staged, &wrong_sha, |_| Ok(())).unwrap_err();
    assert!(matches!(err, UpdateError::ChecksumMismatch { .. }));
    assert_eq!(fs::read(&target).expect("read target"), b"STABLE-BINARY");
}

#[test]
fn m58_12_orphan_rollback_inspection_and_reconciliation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("unleashd");
    let orphan = dir.path().join("unleashd.rollback.1700000000");
    let live_bytes = b"LIVE-BIN";
    fs::write(&target, live_bytes).expect("write live");
    fs::write(&orphan, b"OLD-BACKUP").expect("write orphan");

    let found = inspect_orphan_rollbacks(&target).expect("inspect");
    assert_eq!(found.len(), 1);

    let live_sha = sha256_hex(live_bytes);
    let report = reconcile_orphan_rollbacks(&target, Some(&live_sha)).expect("reconcile");
    assert!(!matches!(report, OrphanReconciliation::NoneFound));
    assert!(!orphan.exists());
    assert_eq!(fs::read(&target).expect("live intact"), live_bytes);
}
