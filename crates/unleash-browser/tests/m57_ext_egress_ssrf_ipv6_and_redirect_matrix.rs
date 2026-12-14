// SPDX-License-Identifier: Apache-2.0
//! Extension M57 — Matrice anti-SSRF Egress `unleash-browser` (IPv4-mapped IPv6,
//! métadonnées cloud, userinfo spoofing, schémas interdits) & `ModelPolicy::Forbidden`.

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use unleash_browser::{EgressPolicy, ModelAttemptKind, ModelPolicyEnforcer, normalize_origin};
use unleash_domain::{ModelPolicy, RunId};
use url::Url;

#[test]
fn m57_ext_browser_egress_blocks_ssrf_ipv6_metadata_userinfo_and_non_http_schemes() {
    let policy =
        EgressPolicy::from_urls(&["https://app.asterive.example:8443/portal"]).expect("policy");

    // Exact origin (scheme + host + port) is permitted.
    let ok_origin =
        normalize_origin(&Url::parse("https://app.asterive.example:8443/invoices/42").unwrap())
            .expect("allowed origin");
    assert!(
        policy
            .check_origin(&ok_origin, ModelPolicy::Forbidden)
            .is_ok()
    );

    // Non-HTTP schemes and userinfo authority smuggling MUST fail at normalize_origin.
    for bad_syntax_or_scheme in [
        "https://app.asterive.example:8443@evil.example:8443/",
        "https://user:pass@app.asterive.example:8443/",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "gopher://127.0.0.1:6379/_INFO",
    ] {
        let parsed = Url::parse(bad_syntax_or_scheme).expect("valid url syntax");
        assert!(
            normalize_origin(&parsed).is_err(),
            "normalize_origin MUST reject `{bad_syntax_or_scheme}`"
        );
    }

    // Every SSRF, wrong scheme/port, subdomain spoof & metadata IP MUST be blocked by check_origin.
    let forbidden_urls = [
        "http://app.asterive.example:8443/portal",
        "https://app.asterive.example:443/portal",
        "https://app.asterive.example:8444/portal",
        "https://evil.app.asterive.example:8443/",
        "https://app.asterive.example.evil.com:8443/",
        "http://127.0.0.1:8443/",
        "http://169.254.169.254/latest/meta-data/",
        "http://100.100.100.200/latest/meta-data/",
        "http://10.0.0.1/",
        "http://192.168.1.1/",
        "http://[::1]:8443/",
        "http://[::ffff:127.0.0.1]:8443/",
        "http://[::ffff:169.254.169.254]/latest/meta-data/",
    ];
    for raw in forbidden_urls {
        let parsed = Url::parse(raw).expect("valid url syntax");
        let check = normalize_origin(&parsed)
            .and_then(|origin| policy.check_origin(&origin, ModelPolicy::Forbidden));
        assert!(
            check.is_err(),
            "EgressPolicy MUST block fail-closed: `{raw}`"
        );
    }
}

#[test]
fn m57_ext_browser_model_policy_enforcer_blocks_forbidden_transitively() {
    let enforcer = ModelPolicyEnforcer::new();
    let run_id = RunId::from_u128(0x5700_0001);
    for kind in [
        ModelAttemptKind::TextGeneration,
        ModelAttemptKind::Vision,
        ModelAttemptKind::Embedding,
        ModelAttemptKind::ManagerSummary,
        ModelAttemptKind::SelectorRepair,
        ModelAttemptKind::Sampling,
    ] {
        assert!(
            enforcer
                .guard_model_call(run_id, ModelPolicy::Forbidden, kind, "m57-forbidden")
                .is_err(),
            "ModelPolicy::Forbidden MUST reject browser model attempt kind={kind:?}"
        );
    }
    assert_eq!(enforcer.dispatch_count(), 0);
    assert_eq!(enforcer.denied_attempt_count(), 6);
    assert!(
        enforcer
            .guard_model_call(
                run_id,
                ModelPolicy::AllowedBounded,
                ModelAttemptKind::TextGeneration,
                "m57-allowed-bounded",
            )
            .is_ok()
    );
}
