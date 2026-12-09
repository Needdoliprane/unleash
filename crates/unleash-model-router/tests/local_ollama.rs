// SPDX-License-Identifier: Apache-2.0
//! Opt-in smoke tests for the native Ollama decoder with a real, small local model.
//! Set `UNLEASH_TEST_OLLAMA_PORT` for a loopback-only forwarding fixture on an offline bench.
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;
use unleash_model_router::{
    StreamError,
    ollama::{OllamaOutcome, OllamaStream},
};

const MODEL: &str = "smollm2:135m";
type TestResult = Result<(), Box<dyn std::error::Error>>;

async fn chat(prompt: &str, limit: u32) -> Result<reqwest::Response, Box<dyn std::error::Error>> {
    let request = json!({
        "model": MODEL, "stream": true,
        "messages": [{"role":"user","content":prompt}],
        "options": {"temperature":0, "num_predict":limit}
    });
    Ok(send_request(&request).await?.error_for_status()?)
}

async fn send_request(request: &Value) -> Result<reqwest::Response, Box<dyn std::error::Error>> {
    let port: u16 = std::env::var("UNLEASH_TEST_OLLAMA_PORT")
        .unwrap_or_else(|_| "11434".to_owned())
        .parse()?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(60))
        .build()?;
    Ok(client
        .post(format!("http://127.0.0.1:{port}/api/chat"))
        .header("Content-Type", "application/json")
        .body(serde_json::to_vec(request)?)
        .send()
        .await?)
}

#[tokio::test]
#[ignore = "requiert Ollama local sur 127.0.0.1:11434"]
#[expect(
    clippy::print_stdout,
    reason = "opt-in test prints synthetic inference measurements"
)]
async fn local_ollama_e2e_length_preserves_native_usage_and_durations() -> TestResult {
    let mut response = chat("Count from one to twenty in English.", 2).await?;
    let mut decoder = OllamaStream::new(MODEL, BTreeMap::new())?;
    let mut wire = Vec::new();
    while let Some(bytes) = response.chunk().await? {
        decoder.push(&bytes)?;
        wire.extend_from_slice(&bytes);
    }
    let raw: Value = serde_json::from_str(
        std::str::from_utf8(&wire)?
            .lines()
            .last()
            .ok_or("empty stream")?,
    )?;
    assert_eq!(
        raw.get("done_reason").and_then(Value::as_str),
        Some("length")
    );
    let OllamaOutcome::Truncated { usage, durations } = decoder.finish()? else {
        return Err("a token-limited generation must be classified as truncated".into());
    };
    assert_eq!(usage.output, Some(2));
    assert_eq!(
        usage.input,
        Some(
            raw.get("prompt_eval_count")
                .and_then(Value::as_u64)
                .ok_or("missing input usage")?
        )
    );
    let observed = serde_json::to_value(durations.ok_or("missing native durations")?)?;
    assert_eq!(
        observed.get("unit").and_then(Value::as_str),
        Some("nanoseconds")
    );
    for key in [
        "total_duration",
        "load_duration",
        "prompt_eval_duration",
        "eval_duration",
    ] {
        assert!(
            raw.get(key).is_some_and(Value::is_u64),
            "missing native counter {key}"
        );
        assert_eq!(observed.get(key), raw.get(key));
    }
    println!("terminal={raw}");
    Ok(())
}

#[tokio::test]
#[ignore = "requiert Ollama local sur 127.0.0.1:11434"]
async fn local_ollama_e2e_interruption_before_terminal_has_no_completed_outcome() -> TestResult {
    let mut response = chat("Count from one to twenty in English.", 32).await?;
    let mut line = Vec::new();
    while let Some(bytes) = response.chunk().await? {
        if let Some(end) = bytes.iter().position(|byte| *byte == b'\n') {
            line.extend_from_slice(bytes.get(..=end).ok_or("missing frame bytes")?);
            break;
        }
        line.extend_from_slice(&bytes);
    }
    drop(response);
    let frame: Value = serde_json::from_slice(&line)?;
    assert_eq!(frame.get("done").and_then(Value::as_bool), Some(false));
    let mut decoder = OllamaStream::new(MODEL, BTreeMap::new())?;
    decoder.push(&line)?;
    assert!(matches!(decoder.finish(), Err(StreamError::Interrupted)));
    Ok(())
}

#[tokio::test]
#[ignore = "requiert Ollama local sur 127.0.0.1:11434"]
#[expect(
    clippy::print_stdout,
    reason = "opt-in test prints synthetic inference measurements"
)]
async fn local_ollama_e2e_plain_answer_does_not_propose_a_tool() -> TestResult {
    let mut response = chat("Greet a colleague in one short sentence in English.", 96).await?;
    let mut decoder = OllamaStream::new(MODEL, BTreeMap::new())?;
    while let Some(bytes) = response.chunk().await? {
        decoder.push(&bytes)?;
    }
    let OllamaOutcome::Completed {
        text, tools, usage, ..
    } = decoder.finish()?
    else {
        return Err("expected a complete short greeting".into());
    };
    assert!(!text.trim().is_empty());
    assert!(tools.is_empty());
    assert!(usage.output.is_some_and(|n| n > 0));
    println!(
        "plain response: {} bytes, {} proposed tools, output usage {:?}",
        text.len(),
        tools.len(),
        usage.output
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requiert Ollama local sur 127.0.0.1:11434"]
async fn local_ollama_e2e_unsupported_tool_is_a_request_refusal() -> TestResult {
    use unleash_model_router::provider_answer::{
        ProviderAnswer, ProviderRefusal, classify_provider_answer,
    };

    let response = send_request(&json!({
        "model": MODEL, "stream": true,
        "messages": [{"role":"user","content":"Call the synthetic_color tool with color blue."}],
        "tools": [{"type":"function","function":{
            "name":"synthetic_color","description":"Synthetic colour label",
            "parameters":{"type":"object","properties":{"color":{"type":"string"}},"required":["color"]}
        }}],
        "options":{"temperature":0,"num_predict":24}
    })).await?;
    let status = response.status().as_u16();
    let body: Value = serde_json::from_slice(&response.bytes().await?)?;
    assert!(
        body.get("error")
            .and_then(Value::as_str)
            .is_some_and(|message| message.contains("does not support tools"))
    );
    assert_eq!(
        classify_provider_answer(status),
        ProviderAnswer::Refused {
            refusal: ProviderRefusal::RequestRejected,
            status: 400,
        }
    );
    Ok(())
}
