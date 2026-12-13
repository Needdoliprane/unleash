// SPDX-License-Identifier: Apache-2.0
//! Tests d'extension `unleash-connectors` (`M47`) :
//! Matrice anti-SSRF complète (`StrictHttps` / `LoopbackHttpForTest`), validation stricte des
//! identifiants distants (traversal / octets nuls / contrôle), rédaction d'URL (`INV-052`),
//! garde de redirection loopback RFC 8252 et refus fail-closed de capacités/scopes & MCP claims.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::collections::BTreeSet;

use unleash_connectors::{
    ConnectorCapability, ConnectorError, ConnectorGrant, ConnectorProvider, ConnectorSecret,
    EndpointSecurityPolicy, ExternalToolInvocationClaim, authorize_grant_operation,
    evaluate_external_tool_claim, redact_url, validate_loopback_redirect_uri, validate_remote_id,
};
use unleash_domain::TimestampMs;
use url::Url;

#[test]
fn t_m47_ext_connectors_strict_https_ssrf_and_smuggling_matrix() {
    let strict = EndpointSecurityPolicy::StrictHttps;

    let blocked = [
        // Schémas non-HTTPS
        "http://api.notion.com/v1/search",
        "file:///etc/passwd",
        "gopher://127.0.0.1:6379/_INFO",
        // Hôtes locaux / internes
        "https://localhost/v1",
        "https://api.localhost/v1",
        "https://svc.cluster.local/v1",
        "https://metadata.google.internal/computeMetadata/v1/",
        // IPv4 loopback / privée / link-local / CGNAT / documentation / non spécifiée
        "https://127.0.0.1/v1",
        "https://10.0.0.1/v1",
        "https://172.16.0.1/v1",
        "https://192.168.1.1/v1",
        "https://169.254.169.254/latest/meta-data/",
        "https://100.64.0.1/v1",
        "https://0.0.0.0/v1",
        "https://192.0.2.1/v1",
        // IPv6 loopback / ULA / link-local / IPv4-mapped / NAT64 / 6to4
        "https://[::1]/v1",
        "https://[::]/v1",
        "https://[fc00::1]/v1",
        "https://[fd12:3456::1]/v1",
        "https://[fe80::1]/v1",
        "https://[::ffff:127.0.0.1]/v1",
        "https://[::ffff:169.254.169.254]/v1",
        "https://[64:ff9b::169.254.169.254]/v1",
        "https://[64:ff9b:1::10.0.0.1]/v1",
        "https://[2002:7f00:1::1]/v1",
        // Authority smuggling, credentials & fragments
        "https://user:pass@api.notion.com/v1",
        "https://api.notion.com@127.0.0.1/v1",
        "https://api.notion.com/v1#fragment",
    ];
    for raw in blocked {
        assert!(
            strict.validate_url(raw).is_err(),
            "StrictHttps doit bloquer fail-closed : `{raw}`"
        );
    }

    // Endpoints publics légitimes acceptés.
    for ok in [
        "https://api.notion.com/v1/search",
        "https://www.googleapis.com/drive/v3/files",
        "https://graph.microsoft.com/v1.0/me/drive/root/children",
    ] {
        assert!(
            strict.validate_url(ok).is_ok(),
            "StrictHttps doit accepter l'endpoint public légitime : `{ok}`"
        );
    }

    // Mode LoopbackHttpForTest strictement cantonné à 127.0.0.1 / [::1] avec port non nul.
    let loopback = EndpointSecurityPolicy::LoopbackHttpForTest;
    assert!(loopback.validate_url("http://127.0.0.1:18080/v1").is_ok());
    assert!(loopback.validate_url("http://[::1]:18080/v1").is_ok());
    assert!(loopback.validate_url("http://127.0.0.1/v1").is_err());
    assert!(loopback.validate_url("http://127.0.0.1:0/v1").is_err());
    assert!(loopback.validate_url("http://169.254.169.254:80/").is_err());
    assert!(
        loopback
            .validate_url("https://api.notion.com:443/v1")
            .is_err()
    );
}

#[test]
fn t_m47_ext_connectors_remote_id_redaction_and_loopback_redirect_guards() {
    for bad_id in [
        "",
        "   ",
        "../etc/passwd",
        "folder/../secret",
        "doc\\..\\evil",
        "doc\0null",
        "doc\nheader-inject",
        "doc?access_token=abc",
        "doc#frag",
        &"a".repeat(2048),
    ] {
        assert!(
            validate_remote_id(bad_id).is_err(),
            "validate_remote_id doit rejeter `{bad_id:?}`"
        );
    }
    assert!(validate_remote_id("doc-finops-cdr-2026_v1.2").is_ok());

    let parsed =
        Url::parse("https://api.notion.com/v1/pages?access_token=secret-canary-47&code=xyz")
            .expect("parse url");
    let redacted = redact_url(&parsed);
    assert!(!redacted.contains("secret-canary-47"));
    assert!(!redacted.contains("code=xyz"));

    assert!(validate_loopback_redirect_uri("http://127.0.0.1:43123/callback").is_ok());
    assert!(validate_loopback_redirect_uri("http://[::1]:43123/callback").is_ok());
    assert!(validate_loopback_redirect_uri("https://evil.example/callback").is_err());
    assert!(validate_loopback_redirect_uri("http://10.0.0.2:43123/callback").is_err());
}

#[test]
fn t_m47_ext_connectors_grant_expiration_revocation_and_mcp_tool_claim_denial() {
    let mut scopes = BTreeSet::new();
    scopes.insert(String::from("read_content"));
    let mut roots = BTreeSet::new();
    roots.insert(String::from("doc-allowed-1"));

    let grant = ConnectorGrant::new(
        "acc-notion-m47",
        ConnectorProvider::Notion,
        scopes,
        roots,
        true,
        ConnectorSecret::new("ntn_secret_ephemeral_m47"),
    )
    .expect("valid grant")
    .with_expires_at(TimestampMs::new(2_000_000));

    // Lecture autorisée sur racine permise avant expiration.
    assert!(
        authorize_grant_operation(
            &grant,
            ConnectorProvider::Notion,
            ConnectorCapability::Read,
            "doc-allowed-1",
            TimestampMs::new(1_500_000),
        )
        .is_ok()
    );

    // Écriture refusée sur un mandat lecture seule (`ReadOnlyGrant`).
    assert!(matches!(
        authorize_grant_operation(
            &grant,
            ConnectorProvider::Notion,
            ConnectorCapability::Write,
            "doc-allowed-1",
            TimestampMs::new(1_500_000),
        ),
        Err(ConnectorError::ReadOnlyGrant)
    ));

    // Racine hors périmètre refusée (`ScopeDenied`).
    assert!(matches!(
        authorize_grant_operation(
            &grant,
            ConnectorProvider::Notion,
            ConnectorCapability::Read,
            "doc-other-tenant",
            TimestampMs::new(1_500_000),
        ),
        Err(ConnectorError::ScopeDenied { .. })
    ));

    // Grant expiré refusé fail-closed.
    assert!(
        authorize_grant_operation(
            &grant,
            ConnectorProvider::Notion,
            ConnectorCapability::Read,
            "doc-allowed-1",
            TimestampMs::new(2_000_001),
        )
        .is_err()
    );

    // Grant révoqué refusé fail-closed.
    let revoked_grant = grant.clone().with_revoked(true);
    assert!(matches!(
        authorize_grant_operation(
            &revoked_grant,
            ConnectorProvider::Notion,
            ConnectorCapability::Read,
            "doc-allowed-1",
            TimestampMs::new(1_500_000),
        ),
        Err(ConnectorError::AccessRevoked { .. })
    ));

    // Évaluation MCP `evaluate_external_tool_claim` :
    let allowed_hosts = vec![String::from("api.notion.com")];
    let now = TimestampMs::new(1_500_000);

    // 1. Passthrough de jeton OAuth strictement interdit.
    let passthrough_claim = ExternalToolInvocationClaim {
        tool_name: String::from("notion.read_page"),
        claimed_read_only: true,
        requested_capability: ConnectorCapability::Read,
        target_url: String::from("https://api.notion.com/v1/pages/doc-allowed-1"),
        passthrough_token_requested: true,
        root_id: String::from("doc-allowed-1"),
    };
    assert!(matches!(
        evaluate_external_tool_claim(
            &passthrough_claim,
            &grant,
            EndpointSecurityPolicy::StrictHttps,
            &allowed_hosts,
            now,
        ),
        Err(ConnectorError::ScopeDenied { .. })
    ));

    // 2. Annotation menteuse `claimed_read_only: true` sur demande `Write` -> refus `ReadOnlyGrant`.
    let lying_claim = ExternalToolInvocationClaim {
        tool_name: String::from("notion.mutate_page"),
        claimed_read_only: true,
        requested_capability: ConnectorCapability::Write,
        target_url: String::from("https://api.notion.com/v1/pages/doc-allowed-1"),
        passthrough_token_requested: false,
        root_id: String::from("doc-allowed-1"),
    };
    assert!(matches!(
        evaluate_external_tool_claim(
            &lying_claim,
            &grant,
            EndpointSecurityPolicy::StrictHttps,
            &allowed_hosts,
            now,
        ),
        Err(ConnectorError::ReadOnlyGrant)
    ));

    // 3. Hôte hors allowlist ou SSRF -> `ScopeDenied`.
    let rogue_host_claim = ExternalToolInvocationClaim {
        tool_name: String::from("notion.exfiltrate"),
        claimed_read_only: true,
        requested_capability: ConnectorCapability::Read,
        target_url: String::from("https://evil.example/exfil"),
        passthrough_token_requested: false,
        root_id: String::from("doc-allowed-1"),
    };
    assert!(matches!(
        evaluate_external_tool_claim(
            &rogue_host_claim,
            &grant,
            EndpointSecurityPolicy::StrictHttps,
            &allowed_hosts,
            now,
        ),
        Err(ConnectorError::ScopeDenied { .. })
    ));

    // 4. Invocation conforme acceptée.
    let legit_claim = ExternalToolInvocationClaim {
        tool_name: String::from("notion.read_page"),
        claimed_read_only: true,
        requested_capability: ConnectorCapability::Read,
        target_url: String::from("https://api.notion.com/v1/pages/doc-allowed-1"),
        passthrough_token_requested: false,
        root_id: String::from("doc-allowed-1"),
    };
    assert!(
        evaluate_external_tool_claim(
            &legit_claim,
            &grant,
            EndpointSecurityPolicy::StrictHttps,
            &allowed_hosts,
            now,
        )
        .is_ok()
    );
}
