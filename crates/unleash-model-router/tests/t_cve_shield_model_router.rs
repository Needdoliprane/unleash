// SPDX-License-Identifier: Apache-2.0
//! CVE Shield backend tests for `unleash-model-router` (`M296 Phase 1`).
//!
//! Exercises `Hector Local Pro` (`allow_external=false`, `INV-018`) local-only guardrails:
//! - Loopback-only URL validation (blocks cloud, private RFC1918, metadata, userinfo, port 0),
//! - `ModelPolicy::Forbidden` & `CloudFallbackForbidden` fail-closed enforcement,
//! - HTTP redirect blocking (zero redirect following to external hosts),
//! - Bounded response size limit & malformed JSON rejection,
//! - Ollama + OpenAI-compatible local inference dialects & secret/prompt redaction in `Debug`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use unleash_domain::{DataLocality, ModelPolicy};
use unleash_model_router::aifm_relay::{
    AifmLlmRelayRequest, AifmLlmRelayResponse, AifmRelayError, LlmRelayAccountingStatus,
    LlmRelayCapability, LlmRelayEgressClass, SCHEMA_LLM_RELAY_RESPONSE_V2,
};
use unleash_model_router::local_pro::{
    LocalProBackendKind, LocalProChatMessage, LocalProClient, LocalProError,
    LocalProInferencePolicy, LocalProInferenceRequest,
};
use uuid::Uuid;

async fn spawn_local_stub(status: &str, extra_headers: &str, body: &str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let status = status.to_owned();
    let extra_headers = extra_headers.to_owned();
    let body = body.to_owned();
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    format!("http://{addr}")
}

#[test]
fn cve_shield_local_pro_policy_url_request_validation_and_redaction() {
    // All backend dialect names
    for (kind, name) in [
        (LocalProBackendKind::Ollama, "ollama"),
        (LocalProBackendKind::LlamaCpp, "llama_cpp"),
        (LocalProBackendKind::LmStudio, "lm_studio"),
        (LocalProBackendKind::Mlx, "mlx"),
        (LocalProBackendKind::VllmLocal, "vllm_local"),
        (LocalProBackendKind::SglangLocal, "sglang_local"),
        (LocalProBackendKind::Ramalama, "ramalama"),
        (LocalProBackendKind::Localai, "localai"),
        (LocalProBackendKind::Jan, "jan"),
    ] {
        assert_eq!(kind.as_str(), name);
    }

    // Policy validation fail-closed checks
    let strict = LocalProInferencePolicy::strict_local_pro();
    assert!(strict.validate().is_ok());

    let mut bad_cloud = strict.clone();
    bad_cloud.allow_cloud_fallback = true;
    assert_eq!(
        bad_cloud.validate(),
        Err(LocalProError::CloudFallbackForbidden)
    );

    let mut zero_timeout = strict.clone();
    zero_timeout.connect_timeout = Duration::ZERO;
    assert!(matches!(
        zero_timeout.validate(),
        Err(LocalProError::InvalidConfig { .. })
    ));

    let mut inverted_timeout = strict.clone();
    inverted_timeout.connect_timeout = Duration::from_secs(10);
    inverted_timeout.request_timeout = Duration::from_secs(2);
    assert!(matches!(
        inverted_timeout.validate(),
        Err(LocalProError::InvalidConfig { .. })
    ));

    let mut huge_resp = strict.clone();
    huge_resp.max_response_bytes = 10 * 1024 * 1024;
    assert!(matches!(
        huge_resp.validate(),
        Err(LocalProError::InvalidConfig { .. })
    ));

    // Loopback URL guardrails
    assert!(
        strict
            .validate_loopback_url("http://127.0.0.1:11434")
            .is_ok()
    );
    assert!(
        strict
            .validate_loopback_url("http://localhost:8080/v1")
            .is_ok()
    );
    assert!(strict.validate_loopback_url("http://[::1]:1234").is_ok());
    for evil in [
        "",
        "http://127.0.0.1:11434\nX-Evil: 1",
        "not-a-url",
        "ftp://127.0.0.1:21",
        "http://user:pass@127.0.0.1:11434",
        "http://127.0.0.1:11434?q=1",
        "http://127.0.0.1:11434#frag",
        "http://127.0.0.1:0",
        "https://api.openai.com/v1",
        "http://169.254.169.254/latest",
        "http://10.0.0.42:11434",
        "http://0.0.0.0:11434",
    ] {
        assert!(
            matches!(
                strict.validate_loopback_url(evil),
                Err(LocalProError::LocalOnlyViolation { .. })
            ),
            "must block non-loopback/hostile endpoint: {evil:?}"
        );
    }

    // Request bounds & prompt content redaction in Debug
    let prompt_canary = "PROMPT-CONFIDENTIAL-CANARY-9988";
    let msg = LocalProChatMessage {
        role: String::from("user"),
        content: prompt_canary.to_owned(),
    };
    assert!(!format!("{msg:?}").contains(prompt_canary));

    let req = LocalProInferenceRequest {
        backend: LocalProBackendKind::Ollama,
        endpoint: String::from("http://127.0.0.1:11434"),
        model: String::from("qwen3:8b"),
        messages: vec![msg],
        max_output_tokens: 256,
    };
    assert!(req.validate().is_ok());
    assert!(!format!("{req:?}").contains(prompt_canary));

    // Invalid requests rejected
    let mut bad_model = req.clone();
    bad_model.model = String::new();
    assert!(matches!(
        bad_model.validate(),
        Err(LocalProError::InvalidRequest { .. })
    ));
    let mut empty_msgs = req.clone();
    empty_msgs.messages.clear();
    assert!(matches!(
        empty_msgs.validate(),
        Err(LocalProError::InvalidRequest { .. })
    ));
    let mut bad_role = req.clone();
    bad_role.messages[0].role = String::from("user\nspoof");
    assert!(matches!(
        bad_role.validate(),
        Err(LocalProError::InvalidRequest { .. })
    ));
    let mut zero_tokens = req;
    zero_tokens.max_output_tokens = 0;
    assert!(matches!(
        zero_tokens.validate(),
        Err(LocalProError::InvalidRequest { .. })
    ));
}

#[tokio::test]
async fn cve_shield_local_pro_client_infer_dialects_redirects_and_policy_forbidden() {
    // 1. ModelPolicy::Forbidden blocks even loopback inference before any socket
    let mut forbidden_pol = LocalProInferencePolicy::strict_local_pro();
    forbidden_pol.model_policy = ModelPolicy::Forbidden;
    forbidden_pol.data_locality = DataLocality::LocalOnly;
    let forbidden_client = LocalProClient::new(forbidden_pol).expect("client");
    assert!(format!("{forbidden_client:?}").contains("LocalProClient"));
    assert_eq!(
        forbidden_client.policy().model_policy,
        ModelPolicy::Forbidden
    );
    let dummy_req = LocalProInferenceRequest {
        backend: LocalProBackendKind::Ollama,
        endpoint: String::from("http://127.0.0.1:11434"),
        model: String::from("llama3.2"),
        messages: vec![LocalProChatMessage {
            role: String::from("user"),
            content: String::from("hi"),
        }],
        max_output_tokens: 64,
    };
    assert_eq!(
        forbidden_client.infer(&dummy_req).await,
        Err(LocalProError::PolicyForbidden)
    );

    let client = LocalProClient::new(LocalProInferencePolicy::strict_local_pro()).expect("client");

    // 2. Nominal Ollama loopback inference + response Debug redaction
    let ollama_ep = spawn_local_stub(
        "200 OK",
        "",
        r#"{"model":"qwen3:8b","message":{"role":"assistant","content":"ANSWER-SECRET-CANARY"},"done":true,"done_reason":"stop","prompt_eval_count":10,"eval_count":5}"#,
    )
    .await;
    let mut ollama_req = dummy_req.clone();
    ollama_req.endpoint = ollama_ep;
    let ollama_resp = client.infer(&ollama_req).await.expect("ollama ok");
    assert_eq!(ollama_resp.assistant_text, "ANSWER-SECRET-CANARY");
    assert!(!format!("{ollama_resp:?}").contains("ANSWER-SECRET-CANARY"));

    // 3. Nominal OpenAI-compatible (llama.cpp / MLX / vLLM) loopback inference
    let oai_ep = spawn_local_stub(
        "200 OK",
        "",
        r#"{"model":"mistral-local","choices":[{"message":{"role":"assistant","content":"ok-oai"},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":4,"total_tokens":16}}"#,
    )
    .await;
    let oai_req = LocalProInferenceRequest {
        backend: LocalProBackendKind::Mlx,
        endpoint: format!("{oai_ep}/v1"),
        model: String::from("mistral-local"),
        messages: vec![LocalProChatMessage {
            role: String::from("user"),
            content: String::from("ping"),
        }],
        max_output_tokens: 64,
    };
    let oai_resp = client.infer(&oai_req).await.expect("oai ok");
    assert_eq!(oai_resp.assistant_text, "ok-oai");

    // 4. HTTP 302 Redirect from local endpoint -> LocalOnlyViolation (never followed!)
    let redir_ep = spawn_local_stub(
        "302 Found",
        "Location: https://api.openai.com/v1/chat/completions\r\n",
        "{}",
    )
    .await;
    let mut redir_req = dummy_req.clone();
    redir_req.endpoint = redir_ep;
    assert!(matches!(
        client.infer(&redir_req).await,
        Err(LocalProError::LocalOnlyViolation { .. })
    ));

    // 5. HTTP 503 error -> LocalModelUnavailable
    let err_ep = spawn_local_stub("503 Service Unavailable", "", "busy").await;
    let mut err_req = dummy_req.clone();
    err_req.endpoint = err_ep;
    assert!(matches!(
        client.infer(&err_req).await,
        Err(LocalProError::LocalModelUnavailable { .. })
    ));

    // 6. Malformed JSON response -> MalformedResponse
    let bad_json_ep = spawn_local_stub("200 OK", "", "{not-valid-json").await;
    let mut bad_json_req = dummy_req;
    bad_json_req.endpoint = bad_json_ep;
    assert!(matches!(
        client.infer(&bad_json_req).await,
        Err(LocalProError::MalformedResponse { .. })
    ));
}

#[test]
fn cve_shield_aifm_relay_request_response_embed_rerank_and_local_pro_block() {
    let mission = Uuid::from_u128(0x1111_2222_3333_4444_5555_6666_7777_8888);
    let attempt = Uuid::from_u128(0xAAAA_BBBB_CCCC_DDDD_EEEE_FFFF_0000_1111);
    let corr = Uuid::from_u128(0x9999_8888_7777_6666_5555_4444_3333_2222);
    let receipt = Uuid::from_u128(0x1234_5678_90AB_CDEF_1234_5678_90AB_CDEF);

    // Request::generate + with_workspace_id (nil rejected, valid accepted)
    let req = AifmLlmRelayRequest::generate(
        mission,
        attempt,
        String::from("step-1"),
        String::from("Summarize \"quoted\" text\nwith\\backslash"),
        256,
        Some(String::from("local-qwen")),
        true,
    )
    .expect("generate request");
    assert!(matches!(
        req.clone().with_workspace_id(Uuid::nil()),
        Err(AifmRelayError::InvalidRequest { .. })
    ));
    let req_ws = req
        .with_workspace_id(Uuid::from_u128(0xCAFE_BABE_0001))
        .expect("workspace_id ok");

    // LocalProClient blocks any AIFM C14 relay fallback when allow_external=false
    let local_client =
        LocalProClient::new(LocalProInferencePolicy::strict_local_pro()).expect("local client");
    assert_eq!(
        local_client.reject_cloud_relay_fallback(&req_ws),
        Err(LocalProError::CloudFallbackForbidden)
    );

    let mut base_resp = AifmLlmRelayResponse {
        schema_version: String::from(SCHEMA_LLM_RELAY_RESPONSE_V2),
        correlation_id: corr.hyphenated().to_string(),
        mission_id: mission.hyphenated().to_string(),
        attempt_id: attempt.hyphenated().to_string(),
        step_id: String::from("step-1"),
        capability: LlmRelayCapability::Embed,
        provider_id: String::from("local-embed"),
        egress_class: LlmRelayEgressClass::Local,
        accounting_status: LlmRelayAccountingStatus::Observed,
        input_tokens: Some(10),
        output_tokens: Some(0),
        receipt_id: receipt.hyphenated().to_string(),
        output_text: None,
        embedding: Some(vec![0.1, 0.2, 0.3]),
        embedding_space_id: Some(String::from("bge-m3:1024")),
        scores: None,
    };
    assert!(base_resp.validate().is_ok());
    assert!(format!("{base_resp:?}").contains("AifmLlmRelayResponse"));

    // Observed missing tokens -> MalformedResponse
    let mut bad_obs = base_resp.clone();
    bad_obs.output_tokens = None;
    assert!(matches!(
        bad_obs.validate(),
        Err(AifmRelayError::MalformedResponse { .. })
    ));

    // Unknown carrying tokens -> MalformedResponse
    let mut bad_unk = base_resp.clone();
    bad_unk.accounting_status = LlmRelayAccountingStatus::Unknown;
    assert!(matches!(
        bad_unk.validate(),
        Err(AifmRelayError::MalformedResponse { .. })
    ));

    // Embed missing vector / empty / non-finite / missing or bad space_id -> MalformedResponse
    let mut no_emb = base_resp.clone();
    no_emb.embedding = None;
    assert!(no_emb.validate().is_err());
    let mut nan_emb = base_resp.clone();
    nan_emb.embedding = Some(vec![f64::NAN]);
    assert!(nan_emb.validate().is_err());
    let mut no_space = base_resp.clone();
    no_space.embedding_space_id = None;
    assert!(no_space.validate().is_err());
    let mut bad_space = base_resp.clone();
    bad_space.embedding_space_id = Some(String::from("BAD SPACE!!"));
    assert!(bad_space.validate().is_err());

    // Rerank valid & negative paths
    base_resp.capability = LlmRelayCapability::Rerank;
    base_resp.embedding = None;
    base_resp.embedding_space_id = None;
    assert!(base_resp.validate().is_err()); // missing scores
    base_resp.scores = Some(vec![]);
    assert!(base_resp.validate().is_err()); // empty scores
    base_resp.scores = Some(vec![f64::INFINITY]);
    assert!(base_resp.validate().is_err()); // non-finite
    base_resp.scores = Some(vec![0.95, 0.42]);
    assert!(base_resp.validate().is_ok());
}
