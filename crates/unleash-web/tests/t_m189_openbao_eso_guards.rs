// SPDX-License-Identifier: Apache-2.0
//! Tests M189 Phase 1 côté `unleash-web` :
//! - Résolution prioritaire `OIDC_CLIENT_SECRET_FILE` / `UNLEASH_OIDC_CLIENT_SECRET_FILE` + fail-closed,
//! - Garde Airgap `ARB-2` (zéro clé API LLM Cloud en mode Airgap, zéro fuite de secret).

#![allow(clippy::expect_used)]

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use unleash_web::{
    AuthMode, ENV_OIDC_CLIENT_SECRET_FILE, ENV_UNLEASH_OIDC_CLIENT_SECRET_FILE, OidcAuthConfig,
    WebAuthConfig, WebConfig, WebTlsConfig, enforce_web_airgap_zero_cloud_llm_env,
    resolve_oidc_client_secret_file_from_lookup,
};

#[cfg(unix)]
fn write_secret_file(dir: &tempfile::TempDir, name: &str, value: &str) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, format!("{value}\n")).expect("write secret");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o440)).expect("chmod 0440");
    path
}

fn minimal_oidc_config(secret_path: Option<PathBuf>, public_origin: &str) -> WebConfig {
    WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        public_origin: Some(public_origin.to_owned()),
        auth_mode: AuthMode::Oidc,
        trusted_proxies: vec!["127.0.0.1/32".parse().expect("cidr")],
        tls: None::<WebTlsConfig>,
        auth: WebAuthConfig {
            oidc: Some(OidcAuthConfig {
                issuer_url: String::from("https://sso.dev.k8s.home.arpa/realms/unleash"),
                client_id: String::from("unleash-web"),
                client_secret_file: secret_path,
                allowed_roles: vec![String::from("unleash-operator")],
                ..OidcAuthConfig::default()
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    }
}

#[test]
fn t_m189_oidc_client_secret_file_env_override_precedence_and_fail_closed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let toml_nonexistent = tmp.path().join("legacy-init-secret-not-mounted");
    let env_v1_canary = "CANARY_M189_ENV_OVERRIDE_OIDC_112233";
    let env_v2_canary = "CANARY_M189_ALIAS_OVERRIDE_OIDC_445566";
    let env_primary = write_secret_file(&tmp, "OIDC_CLIENT_SECRET", env_v1_canary);
    let env_alias = write_secret_file(&tmp, "UNLEASH_OIDC_CLIENT_SECRET", env_v2_canary);

    // 1. OIDC_CLIENT_SECRET_FILE overrides legacy TOML path (Phase 2 cutover without breaking TOML).
    let cfg = minimal_oidc_config(
        Some(toml_nonexistent.clone()),
        "https://unleash.dev.k8s.home.arpa",
    );
    let validated = cfg
        .validate_with_env_vars(&[
            (
                ENV_OIDC_CLIENT_SECRET_FILE.to_owned(),
                env_primary.to_string_lossy().into_owned(),
            ),
            (
                ENV_UNLEASH_OIDC_CLIENT_SECRET_FILE.to_owned(),
                env_alias.to_string_lossy().into_owned(),
            ),
        ])
        .expect("OIDC_CLIENT_SECRET_FILE must override TOML path");
    assert_eq!(
        validated.oidc_client_secret.as_deref().map(String::as_str),
        Some(env_v1_canary)
    );
    assert_eq!(
        validated
            .config
            .auth
            .oidc
            .as_ref()
            .and_then(|o| o.client_secret_file.as_deref()),
        Some(env_primary.as_path())
    );
    let dbg = format!("{validated:?}");
    assert!(!dbg.contains(env_v1_canary));
    assert!(!dbg.contains(env_v2_canary));

    // 2. Fallback alias UNLEASH_OIDC_CLIENT_SECRET_FILE when primary is unset.
    let cfg_alias =
        minimal_oidc_config(Some(toml_nonexistent), "https://unleash.dev.k8s.home.arpa");
    let validated_alias = cfg_alias
        .validate_with_env_vars(&[(
            ENV_UNLEASH_OIDC_CLIENT_SECRET_FILE.to_owned(),
            env_alias.to_string_lossy().into_owned(),
        )])
        .expect("UNLEASH_OIDC_CLIENT_SECRET_FILE must work as fallback");
    assert_eq!(
        validated_alias
            .oidc_client_secret
            .as_deref()
            .map(String::as_str),
        Some(env_v2_canary)
    );

    // 3. Empty/whitespace OIDC_CLIENT_SECRET_FILE MUST fail closed (never silently downgrade to public).
    let empty_err = resolve_oidc_client_secret_file_from_lookup(None, |k| {
        (k == ENV_OIDC_CLIENT_SECRET_FILE).then(|| String::from("   "))
    })
    .expect_err("blank OIDC_CLIENT_SECRET_FILE must fail closed");
    assert!(empty_err.to_string().contains("OIDC_CLIENT_SECRET_FILE"));

    // 4. Path under .claude/ via env MUST fail closed (INV-046).
    let cfg_claude = minimal_oidc_config(None, "https://unleash.dev.k8s.home.arpa");
    let claude_err = cfg_claude
        .validate_with_env_vars(&[(
            ENV_OIDC_CLIENT_SECRET_FILE.to_owned(),
            String::from(".claude/secrets/oidc"),
        )])
        .expect_err(".claude/ path via OIDC_CLIENT_SECRET_FILE must fail closed");
    assert!(!claude_err.to_string().contains(env_v1_canary));
}

#[test]
fn t_m189_web_airgap_rejects_cloud_llm_api_keys_without_secret_leak() {
    let canary = "test-canary-cloud-llm-forbidden-airgap-999888";

    // Airgap via OVPT_STACK=airgap -> MUST reject Cloud LLM API key, ZERO secret in error.
    for var_name in [
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "OPENROUTER_API_KEY",
        "MISTRAL_API_KEY",
        "UNLEASH_LLM_PROVIDERS_DIR",
        "CUSTOM_LLM_API_KEY",
    ] {
        let err = enforce_web_airgap_zero_cloud_llm_env(
            [("OVPT_STACK", "airgap"), (var_name, canary)],
            false,
        )
        .expect_err("Airgap must reject Cloud LLM key");
        let msg = err.to_string();
        assert!(msg.contains("ARB-2"), "missing ARB-2 marker: {msg}");
        assert!(msg.contains(var_name), "missing var name: {msg}");
        assert!(
            !msg.contains(canary),
            "secret canary MUST NEVER appear in error message: {msg}"
        );
    }

    // Airgap via public_origin `https://unleash-airgap.dev.k8s.home.arpa` even without OVPT_STACK!
    let tmp = tempfile::tempdir().expect("tempdir");
    let oidc_secret = write_secret_file(&tmp, "OIDC_CLIENT_SECRET", "oidc-secret-ok");
    let airgap_cfg = minimal_oidc_config(
        Some(oidc_secret.clone()),
        "https://unleash-airgap.dev.k8s.home.arpa",
    );
    let err = airgap_cfg
        .validate_with_env_vars(&[("OPENAI_API_KEY".to_owned(), canary.to_owned())])
        .expect_err("airgap public_origin must fail closed when OPENAI_API_KEY is set");
    assert!(!err.to_string().contains(canary));

    // Airgap with 0 Cloud LLM key passes cleanly.
    let airgap_ok_cfg = minimal_oidc_config(
        Some(oidc_secret.clone()),
        "https://unleash-airgap.dev.k8s.home.arpa",
    );
    airgap_ok_cfg
        .validate_with_env_vars(&[("OVPT_STACK".to_owned(), "airgap".to_owned())])
        .expect("airgap config without Cloud LLM keys must validate");

    // Cloud mode with Cloud LLM key env var passes cleanly.
    let cloud_cfg = minimal_oidc_config(Some(oidc_secret), "https://unleash.dev.k8s.home.arpa");
    cloud_cfg
        .validate_with_env_vars(&[
            ("OVPT_STACK".to_owned(), "cloud".to_owned()),
            ("OPENROUTER_API_KEY".to_owned(), canary.to_owned()),
        ])
        .expect("cloud mode may hold Cloud LLM key");
}
