// SPDX-License-Identifier: Apache-2.0
//! Extension M57 — Durcissement connecteurs `unleash-connectors` : traversée d'identifiants,
//! rédaction d'URLs `INV-052`, redirections RFC 8252 et isolement des portées lecture seule.

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;

use unleash_connectors::{
    ConnectorCapability, ConnectorError, ConnectorGrant, ConnectorProvider, ConnectorSecret,
    authorize_grant_operation, redact_url, validate_loopback_redirect_uri, validate_remote_id,
};
use unleash_domain::TimestampMs;
use url::Url;

#[test]
fn m57_ext_connectors_reject_path_traversal_null_bytes_and_redact_all_query_secrets() {
    for bad_id in [
        "",
        "..",
        "../etc/passwd",
        "dir/../../secret",
        "a\\b",
        "id\0null",
        "id\r\ninjected",
        "id?key=secret",
        "id#frag",
    ] {
        assert!(
            validate_remote_id(bad_id).is_err(),
            "remote_id `{bad_id:?}` MUST be rejected fail-closed"
        );
    }
    assert!(validate_remote_id("doc-finops-2026_v1").is_ok());

    let leaky = Url::parse(
        "https://user:superpass@api.notion.com/v1/pages?access_token=tok_secret_99&key=AIzaSyCanary#frag",
    )
    .expect("url");
    let redacted = redact_url(&leaky);
    for secret in ["superpass", "tok_secret_99", "AIzaSyCanary", "frag"] {
        assert!(
            !redacted.contains(secret),
            "INV-052: redact_url leaked `{secret}` in `{redacted}`"
        );
    }
    assert!(redacted.contains("api.notion.com/v1/pages"));

    // RFC 8252 loopback redirect URI checks.
    assert!(validate_loopback_redirect_uri("http://127.0.0.1:49152/callback").is_ok());
    assert!(validate_loopback_redirect_uri("http://[::1]:49152/callback").is_ok());
    for bad_redir in [
        "https://evil.example/callback",
        "http://192.168.1.10:8080/callback",
        "http://127.0.0.1/callback",
        "http://127.0.0.1:0/callback",
        "javascript:alert(1)",
    ] {
        assert!(
            validate_loopback_redirect_uri(bad_redir).is_err(),
            "loopback redirect `{bad_redir}` MUST be rejected"
        );
    }
}

#[test]
fn m57_ext_connectors_readonly_and_expired_grants_fail_closed_on_write() {
    let now = TimestampMs::new(1_765_000_000_000);
    let scopes = BTreeSet::from([String::from("drive.readonly")]);
    let roots = BTreeSet::from([String::from("root-finance")]);
    let readonly_grant = ConnectorGrant::new(
        "grant-m57-ro",
        ConnectorProvider::GoogleDrive,
        scopes,
        roots,
        true,
        ConnectorSecret::new("goog_secret_ephemeral_m57"),
    )
    .expect("valid grant")
    .with_expires_at(TimestampMs::new(now.as_i64() + 600_000));

    assert!(
        authorize_grant_operation(
            &readonly_grant,
            ConnectorProvider::GoogleDrive,
            ConnectorCapability::Read,
            "root-finance",
            now,
        )
        .is_ok()
    );
    assert!(matches!(
        authorize_grant_operation(
            &readonly_grant,
            ConnectorProvider::GoogleDrive,
            ConnectorCapability::Write,
            "root-finance",
            now,
        ),
        Err(ConnectorError::ReadOnlyGrant)
    ));
    assert!(matches!(
        authorize_grant_operation(
            &readonly_grant,
            ConnectorProvider::GoogleDrive,
            ConnectorCapability::Read,
            "root-rh",
            now,
        ),
        Err(ConnectorError::ScopeDenied { .. })
    ));

    // Expired grant & wrong provider MUST fail closed.
    assert!(
        authorize_grant_operation(
            &readonly_grant,
            ConnectorProvider::GoogleDrive,
            ConnectorCapability::Read,
            "root-finance",
            TimestampMs::new(now.as_i64() + 600_001),
        )
        .is_err()
    );
    assert!(
        authorize_grant_operation(
            &readonly_grant,
            ConnectorProvider::Notion,
            ConnectorCapability::Read,
            "root-finance",
            now,
        )
        .is_err()
    );
}
