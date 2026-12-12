// SPDX-License-Identifier: Apache-2.0
//! Tests de régression `AUD-X-011` : exigence HMAC fail-closed hors loopback sur `GuardAdapterConfig`.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use secrecy::SecretString;
use unleash_guard_adapter::{GuardAdapterConfig, GuardAdapterError};

#[test]
fn t_aud_x_011_non_loopback_guard_requires_hmac_key_when_enforced() {
    let err = GuardAdapterConfig::builder("https://gateway-mtls.ai-guard.svc:8443")
        .require_hmac_off_loopback(true)
        .bearer_token(SecretString::from("bearer-token-only-no-hmac".to_owned()))
        .build()
        .expect_err("non-loopback endpoint without HMAC key must fail closed");
    assert!(
        matches!(err, GuardAdapterError::InvalidConfig { .. }),
        "expected InvalidConfig, got {err:?}"
    );
}

#[test]
fn t_aud_x_011_non_loopback_guard_accepts_valid_hmac_key_and_loopback_stays_allowed() {
    let remote_ok = GuardAdapterConfig::builder("https://gateway-mtls.ai-guard.svc:8443")
        .require_hmac_off_loopback(true)
        .bearer_token(SecretString::from("bearer-token-with-hmac".to_owned()))
        .hmac_key(SecretString::from("0123456789abcdef-hmac-key".to_owned()))
        .build();
    assert!(
        remote_ok.is_ok(),
        "expected Ok with HMAC key: {remote_ok:?}"
    );

    let loopback_ok = GuardAdapterConfig::builder("https://127.0.0.1:8443")
        .require_hmac_off_loopback(true)
        .bearer_token(SecretString::from("loopback-bearer".to_owned()))
        .build();
    assert!(
        loopback_ok.is_ok(),
        "loopback endpoint should remain valid for local dev/tests: {loopback_ok:?}"
    );
}
