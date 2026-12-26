// SPDX-License-Identifier: Apache-2.0
//! CVE Shield backend tests for `unleash-guard-adapter` (`M296 Phase 1`).
//!
//! Exercises fail-closed endpoint/TLS/mTLS/HMAC/Bearer config validation, secret redaction
//! across `Debug`/`Display`/`contains_secret_material`, and all `GuardAdapterError` mappings.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::time::Duration;

use secrecy::SecretString;
use unleash_action_broker::{GuardMappingProfile, GuardPortError};
use unleash_guard_adapter::config::MAX_ALLOWED_TIMEOUT_MS;
use unleash_guard_adapter::{
    CONTRACT_VERSION_V1_1, DEFAULT_CONTRACT_VERSION, GuardAdapterConfig, GuardAdapterError,
    MAX_ALLOWED_RESPONSE_BYTES,
};

#[test]
fn cve_shield_guard_adapter_config_validation_and_secret_redaction() {
    let bearer_canary = "guard-bearer-canary-top-secret-998877";
    let hmac_canary = b"guard-hmac-key-canary-32-bytes!!".to_vec();
    let prev_hmac = b"guard-prev-hmac-key-canary-32b!!".to_vec();

    // 1. Valid HTTPS config with bearer + HMAC rotation + getters + Debug/Display redaction
    let builder = GuardAdapterConfig::builder("https://guard.example.com:8443")
        .contract_version(DEFAULT_CONTRACT_VERSION)
        .preferred_contract_version(CONTRACT_VERSION_V1_1)
        .allow_approval_v1(true)
        .mapping_profile(GuardMappingProfile::NoneAccepted)
        .timeout(Duration::from_secs(5))
        .connect_timeout(Duration::from_secs(2))
        .max_response_bytes(32 * 1024)
        .bearer_token(SecretString::from(bearer_canary.to_owned()))
        .hmac_key_with_id("kid-active", hmac_canary.clone())
        .add_previous_hmac_key("kid-prev", prev_hmac.clone())
        .require_hmac_off_loopback(true);
    let builder_dbg = format!("{builder:?}");
    assert!(!builder_dbg.contains(bearer_canary));
    assert!(!builder_dbg.contains("guard-hmac-key-canary"));

    let cfg = builder.build().expect("valid config");
    assert_eq!(cfg.endpoint().as_str(), "https://guard.example.com:8443/");
    assert!(!cfg.allow_loopback_http());
    assert_eq!(cfg.contract_version(), DEFAULT_CONTRACT_VERSION);
    assert_eq!(
        cfg.preferred_contract_version(),
        Some(CONTRACT_VERSION_V1_1)
    );
    assert!(cfg.allow_approval_v1());
    assert_eq!(cfg.timeout(), Duration::from_secs(5));
    assert_eq!(cfg.connect_timeout(), Duration::from_secs(2));
    assert_eq!(cfg.max_response_bytes(), 32 * 1024);
    assert!(cfg.has_bearer_token());
    assert!(cfg.has_hmac_key());
    assert!(!cfg.require_mtls());
    assert!(!cfg.has_client_identity());

    let dbg = format!("{cfg:?}");
    let disp = format!("{cfg}");
    assert!(dbg.contains("[REDACTED]"));
    assert!(disp.contains("[REDACTED]"));
    assert!(!cfg.contains_secret_material(&dbg));
    assert!(!cfg.contains_secret_material(&disp));
    assert!(cfg.contains_secret_material(&format!("leak {bearer_canary}")));
    assert!(
        cfg.contains_secret_material(&format!("leak {}", String::from_utf8_lossy(&hmac_canary)))
    );
    assert!(cfg.contains_secret_material(&format!("leak {}", String::from_utf8_lossy(&prev_hmac))));

    // 2. Hostile / invalid configurations MUST fail closed
    assert!(GuardAdapterConfig::new("http://guard.example.com:8443").is_err());
    assert!(GuardAdapterConfig::new("https://user:pass@guard.example.com").is_err());
    assert!(GuardAdapterConfig::new("https://guard.example.com?q=1").is_err());
    assert!(GuardAdapterConfig::new("https://guard.example.com#frag").is_err());
    assert!(GuardAdapterConfig::new("https://169.254.169.254/latest").is_err());
    assert!(GuardAdapterConfig::new_loopback_for_test("http://127.0.0.1:8080").is_ok());
    assert!(GuardAdapterConfig::new_loopback_for_test("http://guard.example.com").is_err());

    // Invalid contract_version & preferred_contract_version
    assert!(matches!(
        GuardAdapterConfig::builder("https://guard.example.com")
            .contract_version("   ")
            .build(),
        Err(GuardAdapterError::InvalidConfig { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::builder("https://guard.example.com")
            .preferred_contract_version("unleash.guard.v99")
            .build(),
        Err(GuardAdapterError::InvalidConfig { .. })
    ));

    // Invalid timeouts & max_response_bytes
    assert!(matches!(
        GuardAdapterConfig::builder("https://guard.example.com")
            .timeout(Duration::ZERO)
            .build(),
        Err(GuardAdapterError::InvalidConfig { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::builder("https://guard.example.com")
            .timeout(Duration::from_millis(MAX_ALLOWED_TIMEOUT_MS + 1))
            .build(),
        Err(GuardAdapterError::InvalidConfig { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::builder("https://guard.example.com")
            .timeout(Duration::from_secs(2))
            .connect_timeout(Duration::from_secs(3))
            .build(),
        Err(GuardAdapterError::InvalidConfig { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::builder("https://guard.example.com")
            .max_response_bytes(0)
            .build(),
        Err(GuardAdapterError::InvalidConfig { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::builder("https://guard.example.com")
            .max_response_bytes(MAX_ALLOWED_RESPONSE_BYTES + 1)
            .build(),
        Err(GuardAdapterError::InvalidConfig { .. })
    ));

    // Invalid bearer token (empty or CRLF control char)
    assert!(matches!(
        GuardAdapterConfig::builder("https://guard.example.com")
            .bearer_token(SecretString::from("   ".to_owned()))
            .build(),
        Err(GuardAdapterError::InvalidConfig { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::builder("https://guard.example.com")
            .bearer_token(SecretString::from("tok\r\nX-Evil: 1".to_owned()))
            .build(),
        Err(GuardAdapterError::InvalidConfig { .. })
    ));

    // Short HMAC key & require_hmac_off_loopback without key
    assert!(matches!(
        GuardAdapterConfig::builder("https://guard.example.com")
            .hmac_key(SecretString::from("short".to_owned()))
            .build(),
        Err(GuardAdapterError::InvalidConfig { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::builder("https://guard.example.com")
            .hmac_key_bytes(vec![1u8; 8])
            .build(),
        Err(GuardAdapterError::InvalidConfig { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::builder("https://guard.example.com")
            .require_hmac_off_loopback(true)
            .build(),
        Err(GuardAdapterError::InvalidConfig { .. })
    ));

    // mTLS fail-closed: HTTP rejected, missing client identity rejected, bogus PEM rejected, bogus CA PEM rejected
    assert!(matches!(
        GuardAdapterConfig::builder("http://127.0.0.1:8080")
            .allow_loopback_http(true)
            .require_mtls(true)
            .build(),
        Err(GuardAdapterError::InvalidConfig { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::builder("https://guard.example.com")
            .require_mtls(true)
            .build(),
        Err(GuardAdapterError::InvalidConfig { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::builder("https://guard.example.com")
            .client_identity_pem(b"not-a-valid-pem".to_vec())
            .build(),
        Err(GuardAdapterError::InvalidConfig { .. })
    ));
    assert!(matches!(
        GuardAdapterConfig::builder("https://guard.example.com")
            .tls_root_certs_pem(b"not-a-valid-ca-pem".to_vec())
            .build(),
        Err(GuardAdapterError::InvalidConfig { .. })
    ));
}

#[test]
fn cve_shield_guard_adapter_error_exhaustive_mapping() {
    let cases: Vec<(GuardAdapterError, fn(&GuardPortError) -> bool)> = vec![
        (GuardAdapterError::Timeout { timeout_ms: 500 }, |e| {
            matches!(e, GuardPortError::Timeout { timeout_ms: 500 })
        }),
        (
            GuardAdapterError::IncompatibleProtocol {
                expected: "v1".into(),
                observed: "v0".into(),
            },
            |e| matches!(e, GuardPortError::IncompatibleProtocol { .. }),
        ),
        (
            GuardAdapterError::Unauthorized {
                reason: "bad sig".into(),
            },
            |e| matches!(e, GuardPortError::Unauthorized { .. }),
        ),
        (
            GuardAdapterError::SensitiveAttributeRejected {
                field: "env".into(),
                reason: "raw secret".into(),
            },
            |e| matches!(e, GuardPortError::Unauthorized { .. }),
        ),
        (
            GuardAdapterError::Unavailable {
                reason: "503".into(),
            },
            |e| matches!(e, GuardPortError::Unavailable { .. }),
        ),
        (
            GuardAdapterError::InvalidEndpoint {
                reason: "http".into(),
            },
            |e| matches!(e, GuardPortError::Unavailable { .. }),
        ),
        (
            GuardAdapterError::InvalidConfig {
                reason: "zero".into(),
            },
            |e| matches!(e, GuardPortError::Unavailable { .. }),
        ),
        (
            GuardAdapterError::InvalidRequest {
                reason: "empty".into(),
            },
            |e| matches!(e, GuardPortError::Unavailable { .. }),
        ),
        (
            GuardAdapterError::CanonicalizationFailed {
                detail: "jcs".into(),
            },
            |e| matches!(e, GuardPortError::Unavailable { .. }),
        ),
        (
            GuardAdapterError::Transport {
                detail: "tls".into(),
            },
            |e| matches!(e, GuardPortError::Transport { .. }),
        ),
        (
            GuardAdapterError::Conflict {
                code: "IDEMPOTENCY_CONFLICT".into(),
                reason: "dup".into(),
            },
            |e| matches!(e, GuardPortError::Conflict { .. }),
        ),
        (
            GuardAdapterError::ResponseTooLarge { limit_bytes: 1024 },
            |e| matches!(e, GuardPortError::MalformedResponse { .. }),
        ),
        (
            GuardAdapterError::MalformedResponse {
                detail: "bad json".into(),
            },
            |e| matches!(e, GuardPortError::MalformedResponse { .. }),
        ),
    ];

    for (err, check) in cases {
        let display = err.to_string();
        assert!(!display.is_empty());
        let port_err: GuardPortError = err.into();
        assert!(
            check(&port_err),
            "unexpected mapping for {display}: {port_err:?}"
        );
    }
}
