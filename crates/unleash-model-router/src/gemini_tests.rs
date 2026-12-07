// SPDX-License-Identifier: Apache-2.0
//! Unit tests for native Google Gemini request builder & bounded SSE decoder (`ADR-28` Axe B).

use std::collections::BTreeMap;
use std::error::Error;

use serde_json::{Value, json};

use crate::StreamError;
use crate::gemini::{
    GeminiContent, GeminiFunctionCallingConfig, GeminiFunctionCallingMode,
    GeminiFunctionDeclaration, GeminiFunctionResponse, GeminiGenerateRequestBody,
    GeminiGenerationConfig, GeminiOutcome, GeminiPart, GeminiRefusalReason, GeminiRole,
    GeminiStream, GeminiStreamDelta, GeminiSystemInstruction, GeminiThoughtSignature, GeminiTool,
    GeminiToolConfig, GeminiUsage, ThinkingConfig, ThinkingLevel, decode_generate_content_response,
    validate_gemini_model_id,
};

type TestResult = Result<(), Box<dyn Error>>;

fn sse_event(payload: &Value) -> String {
    format!("data: {payload}\n\n")
}

fn weather_contracts() -> BTreeMap<String, Value> {
    [(
        "get_weather".to_owned(),
        json!({
            "type": "object",
            "properties": {
                "city": { "type": "string" },
                "unit": { "type": "string", "enum": ["celsius", "fahrenheit"] }
            },
            "required": ["city"],
            "additionalProperties": false
        }),
    )]
    .into_iter()
    .collect()
}

#[test]
fn streaming_text_handles_arbitrary_chunk_splits_and_crlf() -> TestResult {
    let fixture = format!(
        "{}{}{}",
        sse_event(&json!({
            "candidates": [{
                "content": { "role": "model", "parts": [{ "text": "Héllo " }] }
            }],
            "usageMetadata": { "promptTokenCount": 12, "candidatesTokenCount": 2, "totalTokenCount": 14 },
            "modelVersion": "gemini-neon-001",
            "responseId": "resp_neon_01"
        })),
        sse_event(&json!({
            "candidates": [{
                "content": { "role": "model", "parts": [{ "text": "world!" }] },
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 12,
                "candidatesTokenCount": 5,
                "cachedContentTokenCount": 4,
                "thoughtsTokenCount": 8,
                "totalTokenCount": 25
            },
            "modelVersion": "gemini-neon-001",
            "responseId": "resp_neon_01"
        })),
        ""
    );

    // Byte-by-byte delivery.
    let mut byte_stream = GeminiStream::new(BTreeMap::new())?;
    let mut text_deltas = Vec::new();
    for byte in fixture.as_bytes() {
        for delta in byte_stream.push(std::slice::from_ref(byte))? {
            if let GeminiStreamDelta::Text(chunk) = delta {
                text_deltas.push(chunk);
            }
        }
    }
    assert_eq!(text_deltas, vec!["Héllo ", "world!"]);
    assert_eq!(byte_stream.reported_model(), Some("gemini-neon-001"));
    assert_eq!(byte_stream.response_id(), Some("resp_neon_01"));
    assert!(byte_stream.observed_content());

    let outcome = byte_stream.finish()?.ok_or("missing outcome")?;
    assert_eq!(byte_stream.finish()?, None);
    assert_eq!(
        outcome,
        GeminiOutcome::Complete {
            text: "Héllo world!".to_owned(),
            tool_calls: Vec::new(),
            thought_signatures: Vec::new(),
            usage: GeminiUsage {
                prompt_tokens: Some(12),
                candidates_tokens: Some(5),
                cached_content_tokens: Some(4),
                thoughts_tokens: Some(8),
                total_tokens: Some(25),
            },
            model_version: Some("gemini-neon-001".to_owned()),
        }
    );

    // Every two-way split boundary + CRLF variant.
    let crlf = fixture.replace('\n', "\r\n");
    for split in 0..=crlf.len() {
        if !crlf.is_char_boundary(split) {
            continue;
        }
        let (left, right) = crlf.split_at(split);
        let mut s = GeminiStream::new(BTreeMap::new())?;
        s.push(left.as_bytes())?;
        s.push(right.as_bytes())?;
        let out = s.finish()?.ok_or("missing split outcome")?;
        assert!(matches!(out, GeminiOutcome::Complete { ref text, .. } if text == "Héllo world!"));
    }
    Ok(())
}

fn build_weather_followup_request(
    model_turn: GeminiContent,
    tool_response_turn: GeminiContent,
) -> Result<GeminiGenerateRequestBody, Box<dyn Error>> {
    let schema = weather_contracts()
        .get("get_weather")
        .cloned()
        .ok_or("missing schema")?;
    Ok(GeminiGenerateRequestBody::new(vec![
        GeminiContent::user_text("What is the weather in Paris?"),
        model_turn,
        tool_response_turn,
    ])
    .with_tools(vec![GeminiTool {
        function_declarations: vec![GeminiFunctionDeclaration {
            name: "get_weather".to_owned(),
            description: Some("Fetch current weather".to_owned()),
            parameters: Some(schema),
        }],
    }])
    .with_tool_config(GeminiToolConfig {
        function_calling_config: GeminiFunctionCallingConfig {
            mode: GeminiFunctionCallingMode::Auto,
            allowed_function_names: None,
        },
    }))
}

fn thought_signature_tool_sse(thought_sig: &str, call_sig: &str) -> String {
    format!(
        "{}{}",
        sse_event(&json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{
                        "thought": true,
                        "text": "Need to check Paris weather before answering.",
                        "thoughtSignature": thought_sig
                    }]
                }
            }],
            "usageMetadata": { "promptTokenCount": 40, "thoughtsTokenCount": 19 }
        })),
        sse_event(&json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{
                        "functionCall": { "name": "get_weather", "args": { "city": "Paris", "unit": "celsius" } },
                        "thoughtSignature": call_sig
                    }]
                },
                "finishReason": "STOP"
            }],
            "usageMetadata": { "promptTokenCount": 40, "candidatesTokenCount": 14, "thoughtsTokenCount": 19, "totalTokenCount": 73 },
            "modelVersion": "gemini-carbon"
        }))
    )
}

#[test]
fn tool_calling_preserves_thought_signatures_across_multi_tool_round_trip() -> TestResult {
    let thought_sig = "CiQBAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhscHR4fICEiIw==";
    let call_sig = "CikB99887766554433221100aabbccddeeff_opaque_tool_sig";
    let sse = thought_signature_tool_sse(thought_sig, call_sig);

    let mut stream = GeminiStream::new(weather_contracts())?;
    let deltas = stream.push(sse.as_bytes())?;
    assert!(
        deltas
            .iter()
            .any(|d| matches!(d, GeminiStreamDelta::Thought(t) if t.contains("Paris weather")))
    );
    assert_eq!(
        stream.accumulated_thoughts(),
        "Need to check Paris weather before answering."
    );

    let GeminiOutcome::Complete {
        text,
        tool_calls,
        thought_signatures,
        usage,
        model_version,
    } = stream.finish()?.ok_or("missing outcome")?
    else {
        return Err("expected Complete outcome".into());
    };
    assert!(text.is_empty());
    assert_eq!(model_version.as_deref(), Some("gemini-carbon"));
    assert_eq!(usage.thoughts_tokens, Some(19));
    assert_eq!(
        tool_calls.first().map(|c| c.name.as_str()),
        Some("get_weather")
    );
    assert_eq!(
        thought_signatures,
        vec![
            GeminiThoughtSignature {
                tool_call_index: None,
                signature: thought_sig.to_owned()
            },
            GeminiThoughtSignature {
                tool_call_index: Some(0),
                signature: call_sig.to_owned()
            },
        ]
    );

    let model_turn =
        GeminiContent::from_turn_with_signatures(&text, &tool_calls, &thought_signatures);
    let tool_response_turn = GeminiContent::function_responses(vec![GeminiFunctionResponse {
        name: "get_weather".to_owned(),
        response: json!({"temperature_c": 18, "condition": "clear"}),
        id: None,
    }]);
    let next_req = build_weather_followup_request(model_turn, tool_response_turn)?;
    let serialized = next_req.to_json_value()?;
    let contents = serialized
        .get("contents")
        .and_then(Value::as_array)
        .ok_or("missing contents")?;
    assert_eq!(contents.len(), 3);

    let turn1 = contents.get(1).ok_or("missing model turn")?;
    assert_eq!(turn1.get("role").and_then(Value::as_str), Some("model"));
    let turn1_parts = turn1
        .get("parts")
        .and_then(Value::as_array)
        .ok_or("missing model parts")?;
    assert_eq!(
        turn1_parts.first(),
        Some(&json!({ "thought": true, "thoughtSignature": thought_sig }))
    );
    assert_eq!(
        turn1_parts.get(1),
        Some(&json!({
            "functionCall": { "name": "get_weather", "args": { "city": "Paris", "unit": "celsius" } },
            "thoughtSignature": call_sig
        }))
    );
    assert_eq!(
        contents
            .get(2)
            .and_then(|t| t.pointer("/parts/0/functionResponse/name")),
        Some(&json!("get_weather"))
    );
    let reparsed: GeminiGenerateRequestBody = serde_json::from_value(serialized)?;
    assert_eq!(reparsed, next_req);
    Ok(())
}

#[test]
fn invalid_tool_arguments_and_undeclared_tools_map_to_invalid_schema() -> TestResult {
    // 1. Invalid argument type (`city` is integer instead of string).
    let bad_args_sse = sse_event(&json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [{
                    "functionCall": { "name": "get_weather", "args": { "city": 42 } }
                }]
            },
            "finishReason": "STOP"
        }],
        "usageMetadata": { "promptTokenCount": 10, "candidatesTokenCount": 5 },
        "modelVersion": "gemini-2.5-pro"
    }));
    let mut s1 = GeminiStream::new(weather_contracts())?;
    s1.push(bad_args_sse.as_bytes())?;
    let out1 = s1.finish()?.ok_or("missing out1")?;
    assert!(matches!(
        out1,
        GeminiOutcome::InvalidSchema {
            ref detail,
            usage: GeminiUsage { prompt_tokens: Some(10), candidates_tokens: Some(5), .. },
            model_version: Some(ref mv),
        } if detail.contains("JSON Schema") && mv == "gemini-2.5-pro"
    ));

    // 2. Undeclared tool name.
    let undeclared_sse = sse_event(&json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [{
                    "functionCall": { "name": "delete_database", "args": {} }
                }]
            },
            "finishReason": "STOP"
        }]
    }));
    let mut s2 = GeminiStream::new(weather_contracts())?;
    s2.push(undeclared_sse.as_bytes())?;
    let out2 = s2.finish()?.ok_or("missing out2")?;
    assert!(matches!(
        out2,
        GeminiOutcome::InvalidSchema { ref detail, .. } if detail.contains("not declared")
    ));

    // 3. Provider-reported MALFORMED_FUNCTION_CALL.
    let malformed_sse = sse_event(&json!({
        "candidates": [{
            "finishReason": "MALFORMED_FUNCTION_CALL"
        }],
        "usageMetadata": { "promptTokenCount": 9 }
    }));
    let mut s3 = GeminiStream::new(weather_contracts())?;
    s3.push(malformed_sse.as_bytes())?;
    let out3 = s3.finish()?.ok_or("missing out3")?;
    assert!(matches!(
        out3,
        GeminiOutcome::InvalidSchema { ref detail, .. } if detail == "MALFORMED_FUNCTION_CALL"
    ));
    Ok(())
}

#[test]
fn thinking_config_structured_output_and_multimodal_inline_data_serialize_faithfully() -> TestResult
{
    let schema = json!({
        "type": "OBJECT",
        "properties": {
            "summary": { "type": "STRING" },
            "score": { "type": "INTEGER" }
        },
        "required": ["summary", "score"]
    });
    let req = GeminiGenerateRequestBody::new(vec![GeminiContent {
        role: GeminiRole::User,
        parts: vec![
            GeminiPart::text("Analyze this screenshot."),
            GeminiPart::inline_data("image/png", "iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB"),
        ],
    }])
    .with_system_instruction(GeminiSystemInstruction::text(
        "Return strict JSON matching schema.",
    ))
    .with_generation_config(GeminiGenerationConfig {
        temperature: Some(0.2),
        top_p: Some(0.95),
        top_k: Some(40),
        max_output_tokens: Some(2048),
        stop_sequences: Some(vec!["END".to_owned()]),
        response_mime_type: None,
        response_schema: None,
        thinking_config: None,
    })
    .with_thinking_config(ThinkingConfig {
        thinking_budget: Some(4096),
        thinking_level: Some(ThinkingLevel::High),
        include_thoughts: Some(true),
    })
    .with_structured_output("application/json", Some(schema.clone()))
    .with_tool_config(GeminiToolConfig {
        function_calling_config: GeminiFunctionCallingConfig {
            mode: GeminiFunctionCallingMode::Any,
            allowed_function_names: Some(vec!["get_weather".to_owned()]),
        },
    });

    let val = req.to_json_value()?;
    assert_eq!(
        val.pointer("/systemInstruction/parts/0/text"),
        Some(&json!("Return strict JSON matching schema."))
    );
    assert_eq!(
        val.pointer("/contents/0/parts/1/inlineData/mimeType"),
        Some(&json!("image/png"))
    );
    assert_eq!(
        val.pointer("/contents/0/parts/1/inlineData/data"),
        Some(&json!("iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB"))
    );
    assert_eq!(
        val.pointer("/generationConfig/thinkingConfig"),
        Some(&json!({
            "thinkingBudget": 4096,
            "thinkingLevel": "HIGH",
            "includeThoughts": true
        }))
    );
    assert_eq!(
        val.pointer("/generationConfig/responseMimeType"),
        Some(&json!("application/json"))
    );
    assert_eq!(
        val.pointer("/generationConfig/responseSchema"),
        Some(&schema)
    );
    assert_eq!(
        val.pointer("/toolConfig/functionCallingConfig"),
        Some(&json!({
            "mode": "ANY",
            "allowedFunctionNames": ["get_weather"]
        }))
    );

    // InlineData Debug must never dump base64 payload bytes.
    let dbg = format!("{req:?}");
    assert!(!dbg.contains("iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB"));
    Ok(())
}

#[test]
fn all_finish_and_refusal_reasons_map_explicitly() -> TestResult {
    let refusal_cases = [
        ("SAFETY", GeminiRefusalReason::Safety),
        ("RECITATION", GeminiRefusalReason::Recitation),
        ("BLOCKLIST", GeminiRefusalReason::Blocklist),
        ("PROHIBITED_CONTENT", GeminiRefusalReason::ProhibitedContent),
        ("SPII", GeminiRefusalReason::Spii),
        ("IMAGE_SAFETY", GeminiRefusalReason::ImageSafety),
    ];
    for (wire_reason, expected) in refusal_cases {
        let sse = sse_event(&json!({
            "candidates": [{ "finishReason": wire_reason }],
            "usageMetadata": { "promptTokenCount": 7 },
            "modelVersion": "gemini-2.5-flash"
        }));
        let mut s = GeminiStream::new(BTreeMap::new())?;
        s.push(sse.as_bytes())?;
        let out = s.finish()?.ok_or("missing refusal")?;
        assert_eq!(
            out,
            GeminiOutcome::Refusal {
                reason: expected,
                usage: GeminiUsage {
                    prompt_tokens: Some(7),
                    ..GeminiUsage::default()
                },
                model_version: Some("gemini-2.5-flash".to_owned()),
            }
        );
    }

    // promptFeedback.blockReason (no candidates array at all).
    let blocked = sse_event(&json!({
        "promptFeedback": { "blockReason": "PROHIBITED_CONTENT" },
        "usageMetadata": { "promptTokenCount": 15 },
        "modelVersion": "gemini-2.5-pro"
    }));
    let mut sb = GeminiStream::new(BTreeMap::new())?;
    sb.push(blocked.as_bytes())?;
    let out_b = sb.finish()?.ok_or("missing prompt block")?;
    assert_eq!(
        out_b,
        GeminiOutcome::Refusal {
            reason: GeminiRefusalReason::PromptBlocked {
                block_reason: "PROHIBITED_CONTENT".to_owned(),
            },
            usage: GeminiUsage {
                prompt_tokens: Some(15),
                ..GeminiUsage::default()
            },
            model_version: Some("gemini-2.5-pro".to_owned()),
        }
    );

    // MAX_TOKENS -> Truncated with partial text and thoughtSignature preserved.
    let truncated = sse_event(&json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [
                    { "thought": true, "thoughtSignature": "sig_trunc" },
                    { "text": "Partial answer..." }
                ]
            },
            "finishReason": "MAX_TOKENS"
        }],
        "usageMetadata": {
            "promptTokenCount": 20,
            "candidatesTokenCount": 100,
            "thoughtsTokenCount": 30,
            "totalTokenCount": 150
        },
        "modelVersion": "gemini-2.5-flash-lite"
    }));
    let mut st = GeminiStream::new(BTreeMap::new())?;
    st.push(truncated.as_bytes())?;
    let out_t = st.finish()?.ok_or("missing truncated")?;
    assert_eq!(
        out_t,
        GeminiOutcome::Truncated {
            text: "Partial answer...".to_owned(),
            tool_calls: Vec::new(),
            thought_signatures: vec![GeminiThoughtSignature {
                tool_call_index: None,
                signature: "sig_trunc".to_owned(),
            }],
            usage: GeminiUsage {
                prompt_tokens: Some(20),
                candidates_tokens: Some(100),
                cached_content_tokens: None,
                thoughts_tokens: Some(30),
                total_tokens: Some(150),
            },
            model_version: Some("gemini-2.5-flash-lite".to_owned()),
        }
    );

    // Unknown finishReason fails closed (never fabricated as Complete).
    let unknown = sse_event(&json!({
        "candidates": [{ "finishReason": "FUTURE_UNKNOWN_STATUS" }]
    }));
    let mut su = GeminiStream::new(BTreeMap::new())?;
    assert_eq!(su.push(unknown.as_bytes()), Err(StreamError::InvalidEvent));
    assert_eq!(su.finish(), Err(StreamError::InvalidEvent));
    Ok(())
}

#[test]
fn interrupted_stream_without_finish_reason_never_fabricates_complete() -> TestResult {
    // 1. Clean SSE frame boundary but missing finishReason.
    let partial = sse_event(&json!({
        "candidates": [{
            "content": { "role": "model", "parts": [{ "text": "Halfway through" }] }
        }],
        "usageMetadata": { "promptTokenCount": 5, "candidatesTokenCount": 3 }
    }));
    let mut s1 = GeminiStream::new(BTreeMap::new())?;
    s1.push(partial.as_bytes())?;
    assert_eq!(
        s1.observed_usage(),
        Some(GeminiUsage {
            prompt_tokens: Some(5),
            candidates_tokens: Some(3),
            ..GeminiUsage::default()
        })
    );
    assert_eq!(s1.finish(), Err(StreamError::Interrupted));

    // 2. Cut mid-JSON line.
    let mut s2 = GeminiStream::new(BTreeMap::new())?;
    s2.push(b"data: {\"candidates\":[{\"content\":")?;
    assert_eq!(s2.finish(), Err(StreamError::Interrupted));

    // 3. Empty stream.
    let mut s3 = GeminiStream::new(BTreeMap::new())?;
    assert_eq!(s3.finish(), Err(StreamError::Interrupted));

    // 4. Non-monotonic usage regression fails atomically without corrupting last valid snapshot.
    let mut s4 = GeminiStream::new(BTreeMap::new())?;
    s4.push(partial.as_bytes())?;
    let bad_usage = sse_event(&json!({
        "usageMetadata": { "promptTokenCount": 5, "candidatesTokenCount": 1 }
    }));
    assert_eq!(
        s4.push(bad_usage.as_bytes()),
        Err(StreamError::InvalidEvent)
    );
    assert_eq!(
        s4.observed_usage(),
        Some(GeminiUsage {
            prompt_tokens: Some(5),
            candidates_tokens: Some(3),
            ..GeminiUsage::default()
        })
    );
    Ok(())
}

#[test]
fn accepts_arbitrary_gemini_and_vertex_model_ids_without_allowlist() {
    let valid_ids = [
        "gemini-neon",
        "gemini-carbon",
        "gemini-2.5-pro",
        "gemini-2.5-flash",
        "gemini-2.5-flash-lite",
        "gemini-3-pro-preview",
        "gemini-3-flash-preview-2026-11-15",
        "models/gemini-neon",
        "custom-enterprise-tuned-v9@001",
        "endpoints/1234567890123456789",
        "projects/acme-prod/locations/europe-west4/endpoints/987654321",
    ];
    for id in valid_ids {
        assert!(validate_gemini_model_id(id).is_ok(), "should accept {id}");
    }

    let invalid_ids = [
        "",
        "   ",
        "gemini-2.5-pro?key=secret",
        "gemini-2.5-pro#fragment",
        "gemini-2.5-pro&alt=sse",
        "../etc/passwd",
        "gemini\nnewline",
        "arbitrary/unknown/prefix",
    ];
    for id in invalid_ids {
        assert!(validate_gemini_model_id(id).is_err(), "should reject {id}");
    }
}

#[test]
fn non_streaming_decode_matches_streaming_semantics() -> TestResult {
    let body = json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [
                    { "thought": true, "thoughtSignature": "sig_non_stream" },
                    { "text": "{\"ok\":true}" }
                ]
            },
            "finishReason": "STOP"
        }],
        "usageMetadata": {
            "promptTokenCount": 33,
            "candidatesTokenCount": 7,
            "cachedContentTokenCount": 10,
            "thoughtsTokenCount": 22,
            "totalTokenCount": 62
        },
        "modelVersion": "gemini-3-pro-preview",
        "responseId": "resp_ns_42"
    });
    let (outcome, reported_model, response_id) =
        decode_generate_content_response(&serde_json::to_vec(&body)?, BTreeMap::new())?;
    assert_eq!(reported_model.as_deref(), Some("gemini-3-pro-preview"));
    assert_eq!(response_id.as_deref(), Some("resp_ns_42"));
    assert_eq!(
        outcome,
        GeminiOutcome::Complete {
            text: "{\"ok\":true}".to_owned(),
            tool_calls: Vec::new(),
            thought_signatures: vec![GeminiThoughtSignature {
                tool_call_index: None,
                signature: "sig_non_stream".to_owned(),
            }],
            usage: GeminiUsage {
                prompt_tokens: Some(33),
                candidates_tokens: Some(7),
                cached_content_tokens: Some(10),
                thoughts_tokens: Some(22),
                total_tokens: Some(62),
            },
            model_version: Some("gemini-3-pro-preview".to_owned()),
        }
    );
    Ok(())
}
