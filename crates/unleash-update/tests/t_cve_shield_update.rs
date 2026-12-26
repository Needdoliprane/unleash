// SPDX-License-Identifier: Apache-2.0
//! CVE Shield backend tests for `unleash-update` (`M296 Phase 1`).
//!
//! Exercises atomic swap/rollback, executable verification, orphan rollback reconciliation,
//! cross-directory staging, URL SSRF/TLS guards, and streaming download size/checksum rejection.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::fs;
use std::path::Path;
use std::time::Duration;

use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use unleash_update::{
    DownloadConfig, OrphanReconciliation, ReleaseChannel, ReleaseManifest, UpdateError,
    apply_atomic_update_with_timestamp, download_verified_artifact, inspect_orphan_rollbacks,
    parse_calver_tag, parse_release_version, reconcile_orphan_rollbacks, validate_asset_url,
    verify_executable_post_swap,
};

#[test]
fn cve_shield_download_config_and_url_validation_fail_closed() {
    let dir = tempfile::tempdir().expect("tempdir");

    // Zero bounds rejected
    let zero_bytes = DownloadConfig::new(dir.path(), 0);
    assert!(matches!(
        zero_bytes.validate(),
        Err(UpdateError::InvalidDownloadConfig(_))
    ));
    let mut zero_conn = DownloadConfig::new(dir.path(), 1024);
    zero_conn.connect_timeout = Duration::ZERO;
    assert!(matches!(
        zero_conn.validate(),
        Err(UpdateError::InvalidDownloadConfig(_))
    ));
    let mut zero_req = DownloadConfig::new(dir.path(), 1024);
    zero_req.request_timeout = Duration::ZERO;
    assert!(matches!(
        zero_req.validate(),
        Err(UpdateError::InvalidDownloadConfig(_))
    ));
    assert!(DownloadConfig::new(dir.path(), 1024).validate().is_ok());

    // URL scheme, loopback, userinfo, fragment, non-HTTPS guards
    assert!(validate_asset_url("https://releases.example.com/unleash.tar.gz", false).is_ok());
    assert!(validate_asset_url("http://127.0.0.1:8080/unleash.bin", true).is_ok());
    assert!(validate_asset_url("http://localhost:8080/unleash.bin", true).is_ok());
    assert!(validate_asset_url("http://[::1]:8080/unleash.bin", true).is_ok());

    for bad_url in [
        "http://releases.example.com/unleash.bin",
        "http://127.0.0.1:8080/unleash.bin", // allow_loopback=false
        "ftp://releases.example.com/unleash.bin",
        "file:///etc/passwd",
        "https://user:pass@releases.example.com/unleash.bin",
        "https://releases.example.com/unleash.bin#frag",
        "not-a-url",
    ] {
        assert!(
            validate_asset_url(bad_url, false).is_err(),
            "must reject hostile asset URL: {bad_url}"
        );
    }
    assert!(validate_asset_url("http://10.0.0.5/unleash.bin", true).is_err());

    // Version & CalVer parsing edge cases
    assert!(parse_release_version("1.2.3").is_ok());
    assert!(parse_release_version("not-semver").is_err());
    assert!(parse_calver_tag("v26.12.26.0").is_ok());
    assert!(parse_calver_tag("v26.12.26.1-rc.1").is_ok());
    assert!(parse_calver_tag("v24.02.29.0").is_ok());
    assert!(parse_calver_tag("v26.02.29.0").is_err());
    assert!(parse_calver_tag("v26.12.26.1000").is_err());
    assert!(parse_calver_tag("v26.12.26.01").is_err());
    assert!(parse_calver_tag("v26.12.26.0-latest").is_err());
    assert!(parse_calver_tag("2026.13.99").is_err());
    assert!(parse_calver_tag("bad-tag").is_err());
    assert_eq!(ReleaseChannel::Stable.to_string(), "stable");
    assert_eq!(ReleaseChannel::Beta.to_string(), "beta");
}

#[test]
fn cve_shield_atomic_swap_cross_dir_orphan_reconciliation_and_symlink_refusal() {
    let target_dir = tempfile::tempdir().expect("target_dir");
    let other_dir = tempfile::tempdir().expect("other_dir");

    let target = target_dir.path().join("unleash-bin");
    let old_bytes = b"old-release-v1";
    let new_bytes = b"new-release-v2-payload-longer";
    let new_sha = hex::encode(Sha256::digest(new_bytes));
    let wrong_sha = hex::encode(Sha256::digest(b"wrong"));

    // Missing target -> TargetNotFound
    let staged_other = other_dir.path().join("staged.bin");
    fs::write(&staged_other, new_bytes).expect("write staged");
    assert!(matches!(
        apply_atomic_update_with_timestamp(&target, &staged_other, &new_sha, 100, |_| Ok(())),
        Err(UpdateError::TargetNotFound(_))
    ));

    // Invalid target path (no parent or directory)
    assert!(matches!(
        apply_atomic_update_with_timestamp(
            Path::new("bare_name"),
            &staged_other,
            &new_sha,
            1,
            |_| Ok(())
        ),
        Err(UpdateError::InvalidTargetPath(_))
    ));
    assert!(matches!(
        apply_atomic_update_with_timestamp(target_dir.path(), &staged_other, &new_sha, 1, |_| Ok(
            ()
        )),
        Err(UpdateError::InvalidTargetPath(_))
    ));

    // Create target and test checksum mismatch before swap
    fs::write(&target, old_bytes).expect("write target");
    assert!(matches!(
        apply_atomic_update_with_timestamp(&target, &staged_other, &wrong_sha, 100, |_| Ok(())),
        Err(UpdateError::ChecksumMismatch { .. })
    ));
    assert_eq!(fs::read(&target).expect("read target"), old_bytes);

    // Successful cross-directory swap (exercises copy loop in prepare_same_dir_source)
    let receipt =
        apply_atomic_update_with_timestamp(&target, &staged_other, &new_sha, 200, |_| Ok(()))
            .expect("cross-dir swap ok");
    assert_eq!(receipt.installed_sha256, new_sha);
    assert!(receipt.backup_cleaned);
    assert_eq!(fs::read(&target).expect("read swapped"), new_bytes);

    // Health check failure rolls back atomically to previous content
    let v3_bytes = b"bad-v3-payload";
    let v3_sha = hex::encode(Sha256::digest(v3_bytes));
    let staged_same = target_dir.path().join("staged-v3.bin");
    fs::write(&staged_same, v3_bytes).expect("write v3");
    let err = apply_atomic_update_with_timestamp(&target, &staged_same, &v3_sha, 300, |_| {
        Err(String::from("simulated post-swap health check failure"))
    })
    .expect_err("must roll back");
    assert!(matches!(
        err,
        UpdateError::PostSwapVerificationFailedRolledBack { .. }
    ));
    assert_eq!(fs::read(&target).expect("rolled back"), new_bytes);

    // Orphan reconciliation: NoneFound, checksum mismatch, and RestoredInterruptedTarget
    assert_eq!(
        reconcile_orphan_rollbacks(&target, Some(&new_sha)).expect("none found"),
        OrphanReconciliation::NoneFound
    );
    let b1 = target_dir.path().join("unleash-bin.rollback.1000");
    let b2 = target_dir.path().join("unleash-bin.rollback.2000");
    fs::write(&b1, b"older-backup").expect("b1");
    fs::write(&b2, b"latest-backup").expect("b2");
    assert_eq!(inspect_orphan_rollbacks(&target).expect("inspect").len(), 2);

    // Mismatched expected active sha refuses cleaning
    assert!(matches!(
        reconcile_orphan_rollbacks(&target, Some(&wrong_sha)),
        Err(UpdateError::ChecksumMismatch { .. })
    ));

    // Interrupted swap: target missing -> restores latest backup and removes older backup
    fs::remove_file(&target).expect("remove target");
    let restored = reconcile_orphan_rollbacks(&target, None).expect("restore interrupted");
    assert_eq!(
        restored,
        OrphanReconciliation::RestoredInterruptedTarget {
            restored_from: b2.clone(),
        }
    );
    assert_eq!(fs::read(&target).expect("restored bytes"), b"latest-backup");
    assert!(!b1.exists());

    // verify_executable_post_swap negative paths (empty file, missing exec bit, non-zero exit)
    let empty_file = target_dir.path().join("empty");
    fs::write(&empty_file, b"").expect("write empty");
    assert!(
        verify_executable_post_swap(&empty_file, false, &[], Duration::from_millis(200)).is_err()
    );
    assert!(
        verify_executable_post_swap(target_dir.path(), false, &[], Duration::from_millis(200))
            .is_err()
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        let no_exec = target_dir.path().join("no_exec");
        fs::write(&no_exec, b"#!/bin/sh\nexit 0\n").expect("write no_exec");
        fs::set_permissions(&no_exec, fs::Permissions::from_mode(0o644)).expect("chmod 644");
        assert!(
            verify_executable_post_swap(&no_exec, true, &[], Duration::from_millis(200)).is_err()
        );

        let fail_script = target_dir.path().join("fail_script");
        fs::write(&fail_script, b"#!/bin/sh\nexit 42\n").expect("write fail");
        fs::set_permissions(&fail_script, fs::Permissions::from_mode(0o755)).expect("chmod 755");
        assert!(
            verify_executable_post_swap(&fail_script, true, &[], Duration::from_secs(1)).is_err()
        );

        let ok_script = target_dir.path().join("ok_script");
        fs::write(&ok_script, b"#!/bin/sh\nexit 0\n").expect("write ok");
        fs::set_permissions(&ok_script, fs::Permissions::from_mode(0o755)).expect("chmod 755");
        assert!(verify_executable_post_swap(&ok_script, true, &[], Duration::from_secs(1)).is_ok());

        // Symlink target refused
        let sym = target_dir.path().join("sym-target");
        std::os::unix::fs::symlink(&target, &sym).expect("symlink");
        assert!(matches!(
            apply_atomic_update_with_timestamp(&sym, &staged_other, &new_sha, 400, |_| Ok(())),
            Err(UpdateError::InvalidTargetPath(_))
        ));
    }
}

async fn spawn_one_shot_http_server(status: &str, body: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let status = status.to_owned();
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut req_buf = [0u8; 1024];
            let _ = stream.read(&mut req_buf).await;
            let header = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes()).await;
            let _ = stream.write_all(&body).await;
            let _ = stream.shutdown().await;
        }
    });
    format!("http://{addr}/artifact.bin")
}

fn make_manifest(url: String, size_bytes: u64, sha256: String) -> ReleaseManifest {
    ReleaseManifest {
        schema_version: unleash_update::MANIFEST_SCHEMA_VERSION,
        version: parse_release_version("1.2.3").expect("semver"),
        channel: ReleaseChannel::Stable,
        platform: String::from("x86_64-unknown-linux-gnu"),
        asset_url: url,
        sha256,
        size_bytes,
        min_compatible_version: None,
    }
}

#[tokio::test]
async fn cve_shield_streaming_download_verifies_size_bounds_and_checksum() {
    let dir = tempfile::tempdir().expect("tempdir");
    let payload = b"verified-release-binary-bytes-123456".to_vec();
    let sha = hex::encode(Sha256::digest(&payload));

    // 1. Valid download + persist
    let ok_url = spawn_one_shot_http_server("200 OK", payload.clone()).await;
    let cfg = DownloadConfig::new(dir.path(), 1024).with_loopback_http_for_tests(true);
    let manifest = make_manifest(
        ok_url,
        u64::try_from(payload.len()).expect("u64"),
        sha.clone(),
    );
    let staged = download_verified_artifact(&manifest, &cfg)
        .await
        .expect("download ok");
    assert_eq!(
        staged.size_bytes(),
        u64::try_from(payload.len()).expect("u64")
    );
    assert_eq!(staged.sha256(), sha);
    let persisted = dir.path().join("persisted.bin");
    staged.persist(&persisted).expect("persist");
    assert_eq!(fs::read(&persisted).expect("read"), payload);

    // 2. Download exceeds max_bytes -> DownloadTooLarge
    let big_body = vec![b'A'; 128];
    let big_url = spawn_one_shot_http_server("200 OK", big_body.clone()).await;
    let tight_cfg = DownloadConfig::new(dir.path(), 32).with_loopback_http_for_tests(true);
    let big_manifest = make_manifest(big_url, 128, hex::encode(Sha256::digest(&big_body)));
    assert!(matches!(
        download_verified_artifact(&big_manifest, &tight_cfg).await,
        Err(UpdateError::DownloadTooLarge { .. })
    ));

    // 3. Body larger than manifest.size_bytes -> SizeMismatch
    let over_url = spawn_one_shot_http_server("200 OK", b"0123456789".to_vec()).await;
    let over_manifest = make_manifest(over_url, 4, sha.clone());
    assert!(matches!(
        download_verified_artifact(&over_manifest, &cfg).await,
        Err(UpdateError::SizeMismatch { .. })
    ));

    // 4. Body shorter than manifest.size_bytes -> SizeMismatch
    let under_url = spawn_one_shot_http_server("200 OK", b"123".to_vec()).await;
    let under_manifest = make_manifest(under_url, 10, sha.clone());
    assert!(matches!(
        download_verified_artifact(&under_manifest, &cfg).await,
        Err(UpdateError::SizeMismatch { .. })
    ));

    // 5. Checksum mismatch -> ChecksumMismatch
    let tamper_url = spawn_one_shot_http_server("200 OK", b"tampered-bytes!".to_vec()).await;
    let tamper_manifest = make_manifest(tamper_url, 15, sha);
    assert!(matches!(
        download_verified_artifact(&tamper_manifest, &cfg).await,
        Err(UpdateError::ChecksumMismatch { .. })
    ));
}
