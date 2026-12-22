// SPDX-License-Identifier: Apache-2.0
//! M287 (#293): `execute_web_research_fetch_with_env` doit imposer HTTPS fail-closed.

use unleash_aifm_bootstrap::BootstrapError;
use unleash_cli::CliError;
use unleash_cli::worker_bootstrap::execute_web_research_fetch_with_env;

#[tokio::test]
async fn m287_293_web_research_refuses_non_https_url_before_network_io() {
    let env = |k: &str| match k {
        "AIGUARD_WORKER_EGRESS_MODE" => Some(String::from("c12-and-web-permits")),
        "HTTPS_PROXY" => Some(String::from("http://127.0.0.1:1")),
        _ => None,
    };
    let err = execute_web_research_fetch_with_env("http://docs.example.org/article", &env)
        .await
        .expect_err("HTTP en clair doit être refusé avant toute I/O réseau");
    assert!(
        matches!(
            err,
            CliError::Bootstrap(BootstrapError::ConfigValidation { ref reason })
                if reason.contains("HTTPS")
        ),
        "ConfigValidation mentionnant HTTPS attendue, reçu : {err}"
    );
}
