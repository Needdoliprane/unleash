// SPDX-License-Identifier: Apache-2.0
//! ADR-25 Lot 3 — Contract tests for `Hector Local Pro` strict `allow_external=false`
//! local model guardrails (`Ollama`, `llama.cpp`, `LM Studio`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::collections::VecDeque;
use std::error::Error;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use unleash_domain::{DataLocality, ModelPolicy};
use unleash_model_router::aifm_relay::{
    AifmLlmRelayRequest, LlmRelayCapability, SCHEMA_LLM_RELAY_REQUEST_V2,
};
use unleash_model_router::local_pro::{
    LocalProBackendKind, LocalProChatMessage, LocalProClient, LocalProError,
    LocalProInferencePolicy, LocalProInferenceRequest,
};

type TestResult = Result<(), Box<dyn Error>>;

struct LoopbackModelServer {
    addr: SocketAddr,
    requests: Arc<AtomicUsize>,
    captured_paths: Arc<Mutex<Vec<String>>>,
    captured_bodies: Arc<Mutex<Vec<String>>>,
    replies: Arc<Mutex<VecDeque<(String, String, String)>>>,
    shutdown: Arc<Notify>,
}

impl LoopbackModelServer {
    async fn start() -> Result<Self, Box<dyn Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let requests = Arc::new(AtomicUsize::new(0));
        let captured_paths = Arc::new(Mutex::new(Vec::new()));
        let captured_bodies = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(VecDeque::new()));
        let shutdown = Arc::new(Notify::new());

        let req_count = Arc::clone(&requests);
        let path_capture = Arc::clone(&captured_paths);
        let body_capture = Arc::clone(&captured_bodies);
        let reply_queue = Arc::clone(&replies);
        let shut_notify = Arc::clone(&shutdown);

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = shut_notify.notified() => break,
                    accepted = listener.accept() => {
                        let Ok((mut stream, _)) = accepted else {
                            break;
                        };
                        req_count.fetch_add(1, Ordering::SeqCst);
                        let path_reader = Arc::clone(&path_capture);
                        let body_reader = Arc::clone(&body_capture);
                        let reply_reader = Arc::clone(&reply_queue);
                        tokio::spawn(async move {
                            let mut raw = Vec::new();
                            let mut buf = [0_u8; 4096];
                            let mut header_end = None;
                            let mut content_len = 0_usize;
                            loop {
                                match tokio::time::timeout(
                                    Duration::from_secs(2),
                                    stream.read(&mut buf),
                                ).await {
                                    Ok(Ok(0) | Err(_)) | Err(_) => break,
                                    Ok(Ok(n)) => {
                                        raw.extend_from_slice(&buf[..n]);
                                        if header_end.is_none()
                                            && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                                        {
                                            header_end = Some(pos + 4);
                                            let head = String::from_utf8_lossy(&raw[..pos]);
                                            content_len = head
                                                .lines()
                                                .find_map(|line| {
                                                    let (k, v) = line.split_once(':')?;
                                                    k.eq_ignore_ascii_case("content-length")
                                                        .then(|| v.trim().parse::<usize>().ok())
                                                        .flatten()
                                                })
                                                .unwrap_or(0);
                                        }
                                        if let Some(end) = header_end
                                            && raw.len() >= end + content_len
                                        {
                                            break;
                                        }
                                    }
                                }
                            }
                            if let Some(end) = header_end {
                                let head = String::from_utf8_lossy(&raw[..end - 4]);
                                let path = head
                                    .lines()
                                    .next()
                                    .and_then(|l| l.split_whitespace().nth(1))
                                    .unwrap_or("")
                                    .to_owned();
                                path_reader.lock().unwrap().push(path);
                                let body_end = (end + content_len).min(raw.len());
                                body_reader
                                    .lock()
                                    .unwrap()
                                    .push(String::from_utf8_lossy(&raw[end..body_end]).into_owned());
                            }
                            let (status, extra, body) = reply_reader
                                .lock()
                                .unwrap()
                                .pop_front()
                                .unwrap_or_else(|| {
                                    (
                                        String::from("500 Internal Server Error"),
                                        String::new(),
                                        String::from(r#"{"error":"empty"}"#),
                                    )
                                });
                            let resp = format!(
                                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                            let _ = stream.shutdown().await;
                        });
                    }
                }
            }
        });

        Ok(Self {
            addr,
            requests,
            captured_paths,
            captured_bodies,
            replies,
            shutdown,
        })
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn push_json(&self, body: String) {
        self.replies
            .lock()
            .unwrap()
            .push_back((String::from("200 OK"), String::new(), body));
    }

    fn push_raw(&self, status: &str, extra_headers: &str, body: String) {
        self.replies
            .lock()
            .unwrap()
            .push_back((status.to_owned(), extra_headers.to_owned(), body));
    }
}

impl Drop for LoopbackModelServer {
    fn drop(&mut self) {
        self.shutdown.notify_waiters();
    }
}

fn chat_req(backend: LocalProBackendKind, endpoint: &str) -> LocalProInferenceRequest {
    LocalProInferenceRequest {
        backend,
        endpoint: endpoint.to_owned(),
        model: String::from("qwen3-8b-instruct-q4_k_m"),
        messages: vec![LocalProChatMessage {
            role: String::from("user"),
            content: String::from("Summarize local changes."),
        }],
        max_output_tokens: 256,
    }
}

#[tokio::test]
async fn t_adr25_lot3_llamacpp_lmstudio_and_ollama_loopback_succeed() -> TestResult {
    let server = LoopbackModelServer::start().await?;
    let client = LocalProClient::new(LocalProInferencePolicy::strict_local_pro())?;

    // 1. llama.cpp (/v1/chat/completions)
    server.push_json(
        serde_json::json!({
            "id": "chatcmpl-1",
            "object": "chat.completion",
            "model": "qwen3-8b-instruct-q4_k_m",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "llama.cpp summary"},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 12, "completion_tokens": 5, "total_tokens": 17}
        })
        .to_string(),
    );
    let llama_resp = client
        .infer(&chat_req(LocalProBackendKind::LlamaCpp, &server.base_url()))
        .await?;
    assert_eq!(llama_resp.backend, LocalProBackendKind::LlamaCpp);
    assert_eq!(llama_resp.assistant_text, "llama.cpp summary");
    assert_eq!(
        llama_resp.usage.as_ref().and_then(|u| u.output_tokens),
        Some(5)
    );

    // 2. LM Studio (/v1/chat/completions)
    server.push_json(
        serde_json::json!({
            "id": "chatcmpl-2",
            "model": "qwen3-8b-instruct-q4_k_m",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "lmstudio summary"},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 20, "completion_tokens": 8, "total_tokens": 28}
        })
        .to_string(),
    );
    let lmstudio_resp = client
        .infer(&chat_req(
            LocalProBackendKind::LmStudio,
            &format!("{}/v1", server.base_url()),
        ))
        .await?;
    assert_eq!(lmstudio_resp.backend, LocalProBackendKind::LmStudio);
    assert_eq!(lmstudio_resp.assistant_text, "lmstudio summary");

    // 3. Ollama (/api/chat)
    server.push_json(
        serde_json::json!({
            "model": "qwen3-8b-instruct-q4_k_m",
            "message": {"role": "assistant", "content": "ollama summary"},
            "done": true,
            "done_reason": "stop",
            "prompt_eval_count": 15,
            "eval_count": 9
        })
        .to_string(),
    );
    let ollama_resp = client
        .infer(&chat_req(LocalProBackendKind::Ollama, &server.base_url()))
        .await?;
    assert_eq!(ollama_resp.backend, LocalProBackendKind::Ollama);
    assert_eq!(ollama_resp.assistant_text, "ollama summary");
    assert_eq!(
        ollama_resp.usage.as_ref().and_then(|u| u.output_tokens),
        Some(9)
    );

    let paths = server.captured_paths.lock().unwrap().clone();
    assert_eq!(
        paths,
        vec!["/v1/chat/completions", "/v1/chat/completions", "/api/chat",]
    );
    let bodies = server.captured_bodies.lock().unwrap().clone();
    assert_eq!(bodies.len(), 3);
    assert!(bodies[0].contains(r#""stream":false"#));
    assert!(bodies[2].contains(r#""num_predict":256"#));
    assert_eq!(server.requests.load(Ordering::SeqCst), 3);

    Ok(())
}

#[tokio::test]
async fn t_adr25_lot3_non_loopback_rejected_before_socket_and_cloud_fallback_forbidden()
-> TestResult {
    let client = LocalProClient::new(LocalProInferencePolicy::strict_local_pro())?;

    for bad_url in [
        "https://api.openai.com",
        "https://openrouter.ai/api",
        "http://192.168.1.50:8080",
        "http://10.0.0.42:11434",
        "http://169.254.169.254:80",
        "http://0.0.0.0:8080",
        "http://[::ffff:192.168.1.1]:8080",
        "http://evil.localhost.example:8080",
    ] {
        let err = client
            .infer(&chat_req(LocalProBackendKind::LlamaCpp, bad_url))
            .await
            .unwrap_err();
        assert!(
            matches!(err, LocalProError::LocalOnlyViolation { .. }),
            "expected LocalOnlyViolation for {bad_url}, got {err:?}"
        );
    }

    // Explicitly refuse any cloud fallback or aifm_c14_relay call when allow_external == false
    let relay_req = AifmLlmRelayRequest {
        schema_version: String::from(SCHEMA_LLM_RELAY_REQUEST_V2),
        mission_id: String::from("11111111-1111-4111-8111-111111111111"),
        attempt_id: String::from("22222222-2222-4222-8222-222222222222"),
        step_id: String::from("s1"),
        capability: LlmRelayCapability::Generate,
        prompt: String::from("hello"),
        documents: None,
        max_output_tokens: Some(100),
        provider_id: Some(String::from("gpt-6-luna")),
        workspace_id: None,
        allow_external: true,
    };
    let err_relay = client.reject_cloud_relay_fallback(&relay_req).unwrap_err();
    assert!(matches!(err_relay, LocalProError::CloudFallbackForbidden));

    // ModelPolicy::Forbidden blocks local inference before socket
    let forbidden_policy = LocalProInferencePolicy {
        model_policy: ModelPolicy::Forbidden,
        ..LocalProInferencePolicy::strict_local_pro()
    };
    let forbidden_client = LocalProClient::new(forbidden_policy)?;
    let err_forbid = forbidden_client
        .infer(&chat_req(
            LocalProBackendKind::Ollama,
            "http://127.0.0.1:11434",
        ))
        .await
        .unwrap_err();
    assert!(matches!(err_forbid, LocalProError::PolicyForbidden));

    // Strict policy refuses allow_cloud_fallback=true when allow_external=false
    let bad_policy = LocalProInferencePolicy {
        model_policy: ModelPolicy::AllowedBounded,
        data_locality: DataLocality::LocalOnly,
        allow_external: false,
        allow_cloud_fallback: true,
        ..LocalProInferencePolicy::strict_local_pro()
    };
    assert!(matches!(
        LocalProClient::new(bad_policy),
        Err(LocalProError::CloudFallbackForbidden)
    ));

    Ok(())
}

#[tokio::test]
async fn t_adr25_lot3_unreachable_local_port_and_redirect_fail_closed_no_fallback() -> TestResult {
    // Bind and drop an ephemeral loopback listener to get an unused closed port
    let ephemeral = TcpListener::bind("127.0.0.1:0").await?;
    let closed_port = ephemeral.local_addr()?.port();
    drop(ephemeral);

    let client = LocalProClient::new(LocalProInferencePolicy::strict_local_pro())?;
    let err = client
        .infer(&chat_req(
            LocalProBackendKind::LlamaCpp,
            &format!("http://127.0.0.1:{closed_port}"),
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        LocalProError::LocalModelUnavailable {
            backend: LocalProBackendKind::LlamaCpp,
            ..
        }
    ));

    // HTTP 302 redirect to cloud endpoint must be refused without following redirect
    let server = LoopbackModelServer::start().await?;
    server.push_raw(
        "302 Found",
        "Location: https://api.openai.com/v1/chat/completions\r\n",
        String::new(),
    );
    let err_redir = client
        .infer(&chat_req(LocalProBackendKind::LmStudio, &server.base_url()))
        .await
        .unwrap_err();
    assert!(matches!(
        err_redir,
        LocalProError::LocalOnlyViolation { .. } | LocalProError::LocalModelUnavailable { .. }
    ));

    // HTTP 503 from local server -> LocalModelUnavailable (zero cloud fallback)
    server.push_raw(
        "503 Service Unavailable",
        "",
        String::from(r#"{"error":"model loading"}"#),
    );
    let err_503 = client
        .infer(&chat_req(LocalProBackendKind::Ollama, &server.base_url()))
        .await
        .unwrap_err();
    assert!(matches!(
        err_503,
        LocalProError::LocalModelUnavailable {
            backend: LocalProBackendKind::Ollama,
            ..
        }
    ));

    Ok(())
}
