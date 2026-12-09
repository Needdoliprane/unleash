// SPDX-License-Identifier: Apache-2.0
//! Partial T-F012-014/017 coverage on synthetic native Ollama NDJSON.

use crate::ollama::{
    OllamaDurationUnit, OllamaNativeDurations, OllamaOutcome, OllamaStream, OllamaToolProposal,
};
use crate::{MAX_EVENT, MAX_LINE, StreamError, Usage};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const MODEL: &str = "fixture-chat:v1";

fn contracts() -> BTreeMap<String, Value> {
    BTreeMap::from([(
        "read_note".into(),
        json!({
            "type": "object",
            "required": ["id"],
            "properties": {"id": {"type":"integer"}},
            "additionalProperties": false
        }),
    )])
}

fn chat(message: &Value, terminal: Option<&str>) -> String {
    let mut frame = json!({
        "model": MODEL,
        "created_at": "2026-11-20T00:00:00Z",
        "message": message,
        "done": terminal.is_some(),
    });
    if let Some(reason) = terminal
        && let Some(fields) = frame.as_object_mut()
    {
        fields.insert("done_reason".into(), json!(reason));
        fields.insert("prompt_eval_count".into(), json!(0));
        fields.insert("eval_count".into(), json!(3));
    }
    format!("{frame}\n")
}

#[test]
fn t_f012_014_ollama_chat_is_invariant_under_byte_splits() -> Result<(), StreamError> {
    let first = chat(
        &json!({"role":"assistant","content":"Caf","thinking":"internal"}),
        None,
    );
    let end = chat(
        &json!({
            "role":"assistant",
            "content":"é",
            "tool_calls":[{"function":{"index":0,"name":"read_note","arguments":{"id":7}}}]
        }),
        Some("stop"),
    );
    let fixture = format!("{first}{end}").into_bytes();
    for split in 0..=fixture.len() {
        let (left, right) = fixture.split_at(split);
        let mut decoded = OllamaStream::new(MODEL, contracts())?;
        decoded.push(left)?;
        decoded.push(right)?;
        assert_eq!(
            decoded.finish()?,
            OllamaOutcome::Completed {
                text: "Café".into(),
                tools: vec![OllamaToolProposal {
                    id: None,
                    index: Some(0),
                    name: "read_note".into(),
                    arguments: json!({"id":7}),
                }],
                usage: Usage {
                    input: Some(0),
                    output: Some(3),
                    cache: None,
                    reasoning: None,
                },
                durations: None,
            },
            "split {split}"
        );
    }
    Ok(())
}

#[test]
fn t_f012_014_ollama_requires_terminal_line_delimiter() -> Result<(), StreamError> {
    let progress = chat(&json!({"role":"assistant","content":"draft"}), None);
    let terminal = chat(&json!({"role":"assistant","content":""}), Some("stop"));
    for bytes in [progress.as_bytes(), terminal.trim_end().as_bytes()] {
        let mut decoded = OllamaStream::new(MODEL, BTreeMap::new())?;
        decoded.push(bytes)?;
        assert_eq!(decoded.finish(), Err(StreamError::Interrupted));
    }
    Ok(())
}

#[test]
fn t_f012_014_ollama_proposals_require_schema_and_normal_stop() -> Result<(), StreamError> {
    let message = json!({
        "role":"assistant",
        "content":"",
        "tool_calls":[{"id":"fixture-item","function":{"index":0,"name":"read_note","arguments":{"id":"wrong"}}}]
    });
    for reason in ["stop", "length"] {
        let mut decoded = OllamaStream::new(MODEL, contracts())?;
        decoded.push(chat(&message, Some(reason)).as_bytes())?;
        let usage = Usage {
            input: Some(0),
            output: Some(3),
            cache: None,
            reasoning: None,
        };
        let expected = if reason == "stop" {
            OllamaOutcome::InvalidSchema {
                usage,
                durations: None,
            }
        } else {
            OllamaOutcome::Truncated {
                usage,
                durations: None,
            }
        };
        assert_eq!(decoded.finish(), Ok(expected));
    }
    Ok(())
}

#[test]
fn t_f012_014_ollama_rejects_pairing_and_trailing_data() -> Result<(), StreamError> {
    let terminal = chat(&json!({"role":"assistant","content":""}), Some("stop"));
    let different_model = terminal.replace(MODEL, "different-model");
    let duplicate_key = terminal.replace("\"done\":true", "\"done\":false,\"done\":true");
    for malformed in [different_model, duplicate_key] {
        let mut decoded = OllamaStream::new(MODEL, BTreeMap::new())?;
        assert_eq!(
            decoded.push(malformed.as_bytes()),
            Err(StreamError::InvalidEvent)
        );
        assert_eq!(decoded.finish(), Err(StreamError::InvalidEvent));
    }
    let mut decoded = OllamaStream::new(MODEL, BTreeMap::new())?;
    decoded.push(terminal.as_bytes())?;
    assert_eq!(decoded.push(b"\n"), Ok(()));
    assert_eq!(decoded.push(b"   \r\n"), Ok(()));
    assert_eq!(
        decoded.push(b"{\"done\":false}\n"),
        Err(StreamError::InvalidEvent)
    );
    assert_eq!(decoded.finish(), Err(StreamError::InvalidEvent));
    Ok(())
}

#[test]
fn bug_p1_2_ollama_tolerates_load_unload_missing_reason_and_tracks_thinking_progress()
-> Result<(), StreamError> {
    // 1. `thinking` tokens mark observed_content without leaking into final text.
    let mut stream = OllamaStream::new(MODEL, BTreeMap::new())?;
    let think_chunk = chat(
        &json!({"role":"assistant","content":"","thinking":"step 1"}),
        None,
    );
    stream.push(think_chunk.as_bytes())?;
    assert!(stream.observed_content());
    let done_no_reason = json!({
        "model": MODEL,
        "created_at": "2026-11-18T00:00:00Z",
        "message": {"role": "assistant", "content": "final"},
        "done": true
    })
    .to_string()
        + "\n";
    stream.push(done_no_reason.as_bytes())?;
    stream.push(b"\n\r\n")?;
    assert_eq!(
        stream.finish()?,
        OllamaOutcome::Completed {
            text: String::from("final"),
            tools: vec![],
            usage: Usage {
                input: None,
                output: None,
                cache: None,
                reasoning: None,
            },
            durations: None,
        }
    );

    // 2. `done_reason` "load" and "unload" accepted cleanly.
    for reason in ["load", "unload"] {
        let mut s = OllamaStream::new(MODEL, BTreeMap::new())?;
        let frame = chat(&json!({"role":"assistant","content":"ok"}), Some(reason));
        s.push(frame.as_bytes())?;
        assert!(matches!(s.finish()?, OllamaOutcome::Completed { text, .. } if text == "ok"));
    }

    // 3. Invariant preserved: `done: false` with a `done_reason` is still rejected.
    let mut bad = OllamaStream::new(MODEL, BTreeMap::new())?;
    let invalid = json!({
        "model": MODEL,
        "created_at": "2026-11-18T00:00:00Z",
        "message": {"role": "assistant", "content": ""},
        "done": false,
        "done_reason": "stop"
    })
    .to_string()
        + "\n";
    assert_eq!(bad.push(invalid.as_bytes()), Err(StreamError::InvalidEvent));
    Ok(())
}

#[test]
fn t_f012_017_ollama_does_not_invent_missing_usage() -> Result<(), StreamError> {
    let mut decoded = OllamaStream::new(MODEL, BTreeMap::new())?;
    let terminal = chat(&json!({"role":"assistant","content":"ok"}), Some("stop"))
        .replace(",\"prompt_eval_count\":0", "");
    decoded.push(terminal.as_bytes())?;
    assert_eq!(
        decoded.finish()?,
        OllamaOutcome::Completed {
            text: "ok".into(),
            tools: vec![],
            usage: Usage {
                input: None,
                output: Some(3),
                cache: None,
                reasoning: None,
            },
            durations: None,
        }
    );
    Ok(())
}

// F012-R05 / AC-F012-016 / REQ-MODEL-016 : préserver les durées natives en ns quand elles sont
// présentes (y compris 0 explicite) et laisser `None` quand elles manquent.
#[test]
fn t_f012_r05_ollama_preserves_native_durations_and_keeps_missing_none() -> Result<(), StreamError>
{
    let mut with_durations: Value = serde_json::from_str(&chat(
        &json!({"role":"assistant","content":"ok"}),
        Some("stop"),
    ))
    .expect("frame json");
    if let Some(obj) = with_durations.as_object_mut() {
        obj.insert("total_duration".into(), json!(45_000_000));
        obj.insert("load_duration".into(), json!(0));
        obj.insert("prompt_eval_duration".into(), json!(12_000_000));
        obj.insert("eval_duration".into(), json!(33_000_000));
    }
    let with_durations = format!("{with_durations}\n");
    let mut decoded = OllamaStream::new(MODEL, BTreeMap::new())?;
    decoded.push(with_durations.as_bytes())?;
    assert_eq!(
        decoded.finish()?,
        OllamaOutcome::Completed {
            text: "ok".into(),
            tools: vec![],
            usage: Usage {
                input: Some(0),
                output: Some(3),
                cache: None,
                reasoning: None,
            },
            durations: Some(OllamaNativeDurations {
                unit: OllamaDurationUnit::Nanoseconds,
                total_duration: Some(45_000_000),
                load_duration: Some(0),
                prompt_eval_duration: Some(12_000_000),
                eval_duration: Some(33_000_000),
            }),
        }
    );

    // Durées partielles : seule la durée fournie est peuplée, les autres restent `None`.
    let mut partial: Value = serde_json::from_str(&chat(
        &json!({"role":"assistant","content":"hi"}),
        Some("stop"),
    ))
    .expect("frame json");
    if let Some(obj) = partial.as_object_mut() {
        obj.insert("total_duration".into(), json!(1_000));
    }
    let partial = format!("{partial}\n");
    let mut decoded_partial = OllamaStream::new(MODEL, BTreeMap::new())?;
    decoded_partial.push(partial.as_bytes())?;
    assert_eq!(
        decoded_partial.finish()?.durations(),
        Some(OllamaNativeDurations {
            unit: OllamaDurationUnit::Nanoseconds,
            total_duration: Some(1_000),
            load_duration: None,
            prompt_eval_duration: None,
            eval_duration: None,
        })
    );
    Ok(())
}

#[test]
fn t_f012_014_ollama_reports_stream_failure_without_raw_message() -> Result<(), StreamError> {
    let mut decoded = OllamaStream::new(MODEL, BTreeMap::new())?;
    decoded.push(chat(&json!({"role":"assistant","content":"unfinished"}), None).as_bytes())?;
    decoded.push(b"{\"error\":\"fixture private diagnostic\",\"status\":500}\n")?;
    assert_eq!(
        decoded.finish(),
        Ok(OllamaOutcome::Failed { status: Some(500) })
    );
    Ok(())
}

#[test]
fn t_f012_014_ollama_bounds_frame_and_response() -> Result<(), StreamError> {
    let mut too_long = OllamaStream::new(MODEL, BTreeMap::new())?;
    assert_eq!(
        too_long.push(&vec![b' '; MAX_LINE + 1]),
        Err(StreamError::LimitExceeded)
    );

    let progress = chat(&json!({"role":"assistant","content":"part"}), None);
    let mut too_much = OllamaStream::new(MODEL, BTreeMap::new())?;
    for _ in 0..MAX_EVENT / progress.len() {
        too_much.push(progress.as_bytes())?;
    }
    assert_eq!(
        too_much.push(progress.as_bytes()),
        Err(StreamError::LimitExceeded)
    );
    assert_eq!(too_much.finish(), Err(StreamError::InvalidEvent));
    Ok(())
}
