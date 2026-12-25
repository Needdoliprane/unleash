// SPDX-License-Identifier: Apache-2.0
//! Tests M189 Phase 1 — Garde Airgap `ARB-2` (`0` clé API LLM Cloud en Airgap) et rechargement
//! à chaud confiné `llm-providers` en mode Cloud uniquement (compatible `..data` Kubernetes).

#![allow(clippy::expect_used)]

#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt as _, symlink};

use unleash_model_router::transport::enforce_airgap_zero_cloud_llm_env;
#[cfg(unix)]
use unleash_model_router::transport::{
    enforce_airgap_zero_cloud_llm_dir, load_cloud_llm_provider_key_from_dir,
};

#[test]
fn t_m189_airgap_env_blocks_every_cloud_llm_key_with_zero_leak() {
    let canary = "test-canary-airgap-blocked-771122";

    for (flag_k, flag_v) in [
        ("OVPT_STACK", "airgap"),
        ("AIFM_ALLOW_EXTERNAL", "false"),
        ("AIFM_EGRESS_CLOUD_ALLOWED", "0"),
    ] {
        for forbidden in [
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "OPENROUTER_API_KEY",
            "GEMINI_API_KEY",
            "MISTRAL_API_KEY",
            "UNLEASH_LLM_PROVIDERS_DIR",
            "UNLEASH_LLM_PROVIDERS_FILE",
            "PARTNER_LLM_API_KEY",
        ] {
            let err =
                enforce_airgap_zero_cloud_llm_env([(flag_k, flag_v), (forbidden, canary)], false)
                    .expect_err("Airgap MUST reject Cloud LLM key");
            assert!(err.contains("ARB-2"), "must cite ARB-2: {err}");
            assert!(err.contains(forbidden), "must cite var name: {err}");
            assert!(
                !err.contains(canary),
                "secret canary MUST NEVER leak in error message"
            );
        }
    }

    // Airgap with blank/empty values or unrelated vars succeeds.
    enforce_airgap_zero_cloud_llm_env(
        [
            ("OVPT_STACK", "airgap"),
            ("OPENAI_API_KEY", "   "),
            ("UNLEASH_LOG_FORMAT", "json"),
        ],
        false,
    )
    .expect("empty cloud key and normal vars are allowed in airgap");

    // Cloud mode permits Cloud LLM keys.
    enforce_airgap_zero_cloud_llm_env(
        [("OVPT_STACK", "cloud"), ("OPENROUTER_API_KEY", canary)],
        false,
    )
    .expect("cloud mode allows cloud LLM keys");
}

#[cfg(unix)]
#[test]
fn t_m189_llm_providers_hot_reload_cloud_only_and_airgap_denied() {
    let mount = tempfile::tempdir().expect("mount dir");
    let ts1 = mount.path().join("..2026_12_25_01");
    std::fs::create_dir(&ts1).expect("mkdir ts1");
    let key_v1 = "CANARY_CLOUD_OPENROUTER_V1_111111";
    let key_v2 = "CANARY_CLOUD_OPENROUTER_V2_222222";

    let v1_path = ts1.join("OPENROUTER_API_KEY");
    std::fs::write(&v1_path, format!("{key_v1}\n")).expect("write v1");
    std::fs::set_permissions(&v1_path, std::fs::Permissions::from_mode(0o440)).expect("chmod");
    let dotdot_data = mount.path().join("..data");
    symlink("..2026_12_25_01", &dotdot_data).expect("symlink ..data");
    symlink(
        "..data/OPENROUTER_API_KEY",
        mount.path().join("OPENROUTER_API_KEY"),
    )
    .expect("symlink key");

    // 1. Airgap MUST refuse both directory presence check and key load!
    let dir_err = enforce_airgap_zero_cloud_llm_dir(mount.path(), true)
        .expect_err("non-empty llm-providers dir must fail closed in Airgap");
    assert!(dir_err.contains("ARB-2"));
    assert!(
        load_cloud_llm_provider_key_from_dir(mount.path(), "OPENROUTER_API_KEY", true).is_err(),
        "ARB-2: Airgap MUST NEVER load a Cloud LLM provider key"
    );

    // 2. Cloud loads V1 cleanly.
    enforce_airgap_zero_cloud_llm_dir(mount.path(), false).expect("cloud dir ok");
    let loaded_v1 = load_cloud_llm_provider_key_from_dir(mount.path(), "OPENROUTER_API_KEY", false)
        .expect("cloud V1 load");
    assert_eq!(loaded_v1.as_str(), key_v1);

    // 3. Atomic Kubernetes `..data` symlink swap -> Cloud hot-reloads V2 immediately.
    let ts2 = mount.path().join("..2026_12_25_02");
    std::fs::create_dir(&ts2).expect("mkdir ts2");
    let v2_path = ts2.join("OPENROUTER_API_KEY");
    std::fs::write(&v2_path, format!("{key_v2}\n")).expect("write v2");
    std::fs::set_permissions(&v2_path, std::fs::Permissions::from_mode(0o440)).expect("chmod");
    let dotdot_tmp = mount.path().join("..data_tmp");
    symlink("..2026_12_25_02", &dotdot_tmp).expect("symlink tmp");
    std::fs::rename(&dotdot_tmp, &dotdot_data).expect("atomic swap");

    let loaded_v2 = load_cloud_llm_provider_key_from_dir(mount.path(), "OPENROUTER_API_KEY", false)
        .expect("cloud V2 hot reload");
    assert_eq!(loaded_v2.as_str(), key_v2);

    // 4. Fail-closed on traversal, empty file, bad permissions, and symlink escape.
    assert!(load_cloud_llm_provider_key_from_dir(mount.path(), "../etc/passwd", false).is_err());
    std::fs::set_permissions(&v2_path, std::fs::Permissions::from_mode(0o644)).expect("chmod 0644");
    assert!(
        load_cloud_llm_provider_key_from_dir(mount.path(), "OPENROUTER_API_KEY", false).is_err()
    );

    let outside = tempfile::tempdir().expect("outside");
    let outside_key = outside.path().join("OPENROUTER_API_KEY");
    std::fs::write(&outside_key, format!("{key_v2}\n")).expect("write outside");
    std::fs::set_permissions(&outside_key, std::fs::Permissions::from_mode(0o400)).expect("chmod");
    symlink(outside.path(), &dotdot_tmp).expect("escape link");
    std::fs::rename(&dotdot_tmp, &dotdot_data).expect("swap escape");
    assert!(
        load_cloud_llm_provider_key_from_dir(mount.path(), "OPENROUTER_API_KEY", false).is_err()
    );
}
