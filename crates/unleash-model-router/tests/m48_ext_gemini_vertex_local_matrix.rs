// SPDX-License-Identifier: Apache-2.0
//! Tests d'extension `unleash-model-router` (`M48` / `ADR-28` & `ADR-25`) :
//! 1. Validation complète des identifiants Google Gemini & chemins Vertex AI (sans allowlist figée,
//!    rejet strict de `?key=`, traversal `..`, fragments `#`, caractères de contrôle et sur-taille).
//! 2. Barrières souveraines pré-réseau (`LocalProInferencePolicy` `allow_external=false`,
//!    `ModelPolicy::Forbidden` & endpoint distant non-loopback) prouvées avec un vrai écouteur TCP
//!    local (`hit_count == 0`, zéro octet émis sur le fil).
//! 3. Contrôle de placement & anti-repli cloud (`validate_endpoint_url_for_placement`,
//!    `validate_fallback_sovereignty`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::net::TcpListener;
use unleash_domain::ModelPolicy;
use unleash_model_router::gemini::validate_gemini_model_id;
use unleash_model_router::local_pro::{
    LocalProBackendKind, LocalProChatMessage, LocalProClient, LocalProError,
    LocalProInferencePolicy, LocalProInferenceRequest,
};
use unleash_model_router::tls::{
    SovereigntyError, TlsTransportError, validate_endpoint_url_for_placement,
    validate_fallback_sovereignty,
};
use unleash_protocol::PlacementClass;

#[test]
fn t_m48_ext_gemini_model_id_and_vertex_path_matrix() {
    let accepted = [
        ("gemini-neon", "gemini-neon"),
        ("gemini-carbon", "gemini-carbon"),
        ("gemini-2.5-pro", "gemini-2.5-pro"),
        ("gemini-2.5-flash", "gemini-2.5-flash"),
        ("gemini-2.5-flash-lite", "gemini-2.5-flash-lite"),
        ("gemini-3-pro-preview", "gemini-3-pro-preview"),
        ("models/gemini-2.5-pro", "gemini-2.5-pro"),
        ("endpoints/1234567890", "endpoints/1234567890"),
        (
            "projects/ovpt-prod/locations/europe-west1/endpoints/998877",
            "projects/ovpt-prod/locations/europe-west1/endpoints/998877",
        ),
    ];
    for (raw, expected) in accepted {
        assert_eq!(
            validate_gemini_model_id(raw).expect("valid gemini/vertex id"),
            expected,
            "identifiant Gemini/Vertex légitime attendu pour `{raw}`"
        );
    }

    let oversized = format!("gemini-{}", "x".repeat(300));
    let rejected = [
        "",
        "   ",
        "models/",
        "gemini-2.5-flash?key=AIzaSyLeakCanary",
        "gemini-2.5-flash&alt=sse",
        "gemini-2.5-flash#frag",
        "../secret/model",
        "projects/p/../other/endpoints/1",
        "/leading/slash",
        "trailing/slash/",
        "double//slash",
        "custom/unprefixed/path",
        "gemini 2.5 flash",
        "gemini-2.5\nX-Injected: 1",
        "gemini-2.5%2f..%2fsecret",
        oversized.as_str(),
    ];
    for bad in rejected {
        assert!(
            validate_gemini_model_id(bad).is_err(),
            "identifiant Gemini/Vertex dangereux doit être rejeté fail-closed : `{bad:?}`"
        );
    }
}

#[tokio::test]
async fn t_m48_ext_local_pro_sovereignty_zero_tcp_bytes_before_network() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&hits);
    let accept_task = tokio::spawn(async move {
        while let Ok((_sock, _)) = listener.accept().await {
            hits_bg.fetch_add(1, Ordering::SeqCst);
        }
    });

    // 1. `ModelPolicy::Forbidden` refuse avant tout appel réseau (`hit_count == 0`).
    let forbidden_policy = LocalProInferencePolicy {
        model_policy: ModelPolicy::Forbidden,
        ..LocalProInferencePolicy::strict_local_pro()
    };
    let forbidden_client = LocalProClient::new(forbidden_policy).expect("forbidden local client");
    let loopback_req = LocalProInferenceRequest {
        backend: LocalProBackendKind::Ollama,
        endpoint: format!("http://{addr}"),
        model: String::from("smollm2:135m"),
        messages: vec![LocalProChatMessage {
            role: String::from("user"),
            content: String::from("ping"),
        }],
        max_output_tokens: 64,
    };
    let res_forbidden = forbidden_client.infer(&loopback_req).await;
    assert!(
        matches!(res_forbidden, Err(LocalProError::PolicyForbidden)),
        "ModelPolicy::Forbidden doit être bloqué pré-réseau : {res_forbidden:?}"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "0 connexion TCP ne doit être ouverte sous ModelPolicy::Forbidden"
    );

    // 2. Endpoint cloud externe sous LocalPro (`allow_external=false`) rejeté avant socket.
    let local_client =
        LocalProClient::new(LocalProInferencePolicy::strict_local_pro()).expect("local client");
    let remote_req = LocalProInferenceRequest {
        backend: LocalProBackendKind::Ollama,
        endpoint: String::from("https://api.openai.com/v1"),
        model: String::from("gpt-6-luna"),
        messages: vec![LocalProChatMessage {
            role: String::from("user"),
            content: String::from("ping"),
        }],
        max_output_tokens: 64,
    };
    assert!(
        matches!(
            local_client.infer(&remote_req).await,
            Err(LocalProError::LocalOnlyViolation { .. })
        ),
        "LocalProClient doit refuser tout endpoint cloud externe"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // 3. Repli cloud explicitement refusé dès la validation de politique.
    let invalid_fallback_policy = LocalProInferencePolicy {
        allow_cloud_fallback: true,
        ..LocalProInferencePolicy::strict_local_pro()
    };
    assert!(matches!(
        LocalProClient::new(invalid_fallback_policy),
        Err(LocalProError::CloudFallbackForbidden)
    ));

    // 4. Anti-faux-local, interdiction `?key=` et anti-repli cloud (`ADR-17` / `ADR-28`).
    assert!(
        validate_endpoint_url_for_placement(
            "http://127.0.0.1:11434",
            PlacementClass::LocalLoopback
        )
        .is_ok()
    );
    assert!(matches!(
        validate_endpoint_url_for_placement(
            "https://ollama.public.example/v1",
            PlacementClass::LocalLoopback
        ),
        Err(TlsTransportError::InvalidUrl { .. })
    ));
    assert!(matches!(
        validate_endpoint_url_for_placement(
            "https://generativelanguage.googleapis.com/v1beta?key=AIzaSyForbiddenQuery",
            PlacementClass::ExternalCloud
        ),
        Err(TlsTransportError::InvalidUrl { .. })
    ));
    assert!(matches!(
        validate_fallback_sovereignty(
            PlacementClass::LocalLoopback,
            PlacementClass::ExternalCloud,
            ModelPolicy::AllowedBounded,
        ),
        Err(SovereigntyError::ForbiddenPlacementFallback { .. })
    ));
    assert!(matches!(
        validate_fallback_sovereignty(
            PlacementClass::LocalLoopback,
            PlacementClass::LocalLoopback,
            ModelPolicy::Forbidden,
        ),
        Err(SovereigntyError::ModelPolicyForbidden)
    ));
    assert!(
        validate_fallback_sovereignty(
            PlacementClass::LocalLoopback,
            PlacementClass::LocalLoopback,
            ModelPolicy::AllowedBounded,
        )
        .is_ok()
    );

    accept_task.abort();
}
