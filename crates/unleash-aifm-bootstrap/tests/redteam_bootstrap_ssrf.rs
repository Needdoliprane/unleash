// SPDX-License-Identifier: Apache-2.0
//! Wave 2 Red-Team Security (`RT-SEC-03`): anti-IMDS / SSRF IP literal enforcement in
//! `unleash-aifm-bootstrap`.

use unleash_aifm_bootstrap::wire_v2::validate_strict_https_endpoint_url;

#[test]
fn rt_sec_03_bootstrap_rejects_imds_and_forbidden_ip_literals() {
    for bad in [
        "https://169.254.169.254",
        "https://169.254.169.254:443",
        "https://[::ffff:169.254.169.254]",
        "https://[fe80::1]:8443",
        "https://0.0.0.0:8443",
        "https://[::]:8443",
        "https://224.0.0.1:8443",
        "https://255.255.255.255:8443",
        "https://127.0.0.1:0",
    ] {
        assert!(
            validate_strict_https_endpoint_url(bad, "base_url").is_err(),
            "RT-SEC-03: validate_strict_https_endpoint_url doit refuser {bad}"
        );
    }

    // Valid on-prem / loopback HTTPS origins must remain accepted.
    assert!(
        validate_strict_https_endpoint_url("https://aifm.internal.corp:8443", "base_url").is_ok()
    );
    assert!(validate_strict_https_endpoint_url("https://127.0.0.1:8443", "base_url").is_ok());
    assert!(validate_strict_https_endpoint_url("https://10.0.0.42:8443", "base_url").is_ok());
}
