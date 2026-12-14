// SPDX-License-Identifier: Apache-2.0
//! Extension M57 — Étanchéité environnement PTY (`ExplicitV1`), isolation `TMPDIR`,
//! rejet de variables dangereuses (`LD_PRELOAD`, `DYLD_INSERT_LIBRARIES`) et stabilité digest.

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use unleash_domain::HostId;
use unleash_process_host::{
    effective_environment_digest_v1, explicit_environment_v1, isolated_child_tmp_dir,
};
use unleash_testkit::local_test_dir;

#[test]
fn m57_ext_explicit_environment_isolates_tmpdir_and_produces_deterministic_digest() {
    let root = local_test_dir("m57-proc-env").expect("temp dir");
    let runtime = root.path().canonicalize().expect("canonical");
    let host_id = HostId::from_u128(0x5700_0001);
    let tmp_dir = isolated_child_tmp_dir(&runtime, &host_id);

    let base_env = BTreeMap::from([
        (String::from("TERM"), String::from("xterm-256color")),
        (String::from("LANG"), String::from("C.UTF-8")),
    ]);
    let eff1 = explicit_environment_v1(&base_env, &tmp_dir).expect("explicit env 1");
    let eff2 = explicit_environment_v1(&base_env, &tmp_dir).expect("explicit env 2");

    // Isolated TMPDIR is injected and matches the dedicated isolated_child_tmp_dir(host_id).
    let tmp_val = eff1
        .get("TMPDIR")
        .expect("TMPDIR must be set in explicit environment");
    assert_eq!(
        tmp_val,
        tmp_dir.to_str().expect("utf8"),
        "TMPDIR must equal the isolated child tmp dir"
    );
    assert!(
        tmp_val.contains(&host_id.to_string()),
        "TMPDIR must be scoped to host_id: {tmp_val}"
    );

    // Ambient secrets from host env (e.g. PATH/HOME/API keys) must NEVER leak unrequested.
    for forbidden in [
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "GEMINI_API_KEY",
        "GH_TOKEN",
        "AWS_SECRET_ACCESS_KEY",
        "UNLEASH_DEV_OPENAI_API_KEY",
    ] {
        assert!(
            !eff1.contains_key(forbidden),
            "ambient secret `{forbidden}` must not appear in ExplicitV1 env"
        );
    }

    // Digest stability & sensitivity to any single env mutation.
    let d1 = effective_environment_digest_v1(&eff1).expect("digest 1");
    let d2 = effective_environment_digest_v1(&eff2).expect("digest 2");
    assert_eq!(d1, d2);

    let mut mutated = base_env;
    mutated.insert(String::from("TERM"), String::from("vt100"));
    let eff3 = explicit_environment_v1(&mutated, &tmp_dir).expect("explicit env 3");
    let d3 = effective_environment_digest_v1(&eff3).expect("digest 3");
    assert_ne!(d1, d3, "changing any env value must change digest");
}

#[test]
fn m57_ext_explicit_environment_rejects_loader_injection_and_null_bytes() {
    let root = local_test_dir("m57-proc-env-bad").expect("temp dir");
    let runtime = root.path().canonicalize().expect("canonical");
    let tmp_dir = isolated_child_tmp_dir(&runtime, &HostId::from_u128(0x5700_0002));

    for (k, v) in [
        ("LD_PRELOAD", "/tmp/evil.so"),
        ("DYLD_INSERT_LIBRARIES", "/tmp/evil.dylib"),
        ("BAD=KEY", "value"),
        ("NULL_VAL", "abc\0def"),
        ("", "empty_key"),
    ] {
        let env = BTreeMap::from([(k.to_owned(), v.to_owned())]);
        assert!(
            explicit_environment_v1(&env, &tmp_dir).is_err(),
            "dangerous env entry `{k}={v}` MUST be rejected fail-closed"
        );
    }
}
