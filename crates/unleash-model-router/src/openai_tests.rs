// SPDX-License-Identifier: Apache-2.0
//! T-F012-004/005/011: bounded subset of Responses streaming fixtures.
use crate::StreamError;
use crate::openai::OpenAiUsage;
use crate::openai::{OpenAiOutcome, OpenAiStream};
use serde_json::json;

fn run(fixture: &str, known_tool: bool) -> Result<Option<OpenAiOutcome>, StreamError> {
    let contracts = if known_tool {
        [("weather".to_owned(), json!({"type":"object","properties":{"city":{"type":"string"}},"required":["city"],"additionalProperties":false}))].into_iter().collect()
    } else {
        std::collections::BTreeMap::default()
    };
    let mut stream = OpenAiStream::new(contracts)?;
    for byte in fixture.as_bytes() {
        stream.push(std::slice::from_ref(byte))?;
    }
    let result = stream.finish()?;
    assert_eq!(stream.finish()?, None);
    Ok(result)
}

#[test]
fn sequence_and_item_id_mismatches_are_rejected() {
    let fixture = include_str!("../fixtures/openai-responses-2026-11-18-function.sse");
    let skipped = fixture.replacen("\"sequence_number\":4", "\"sequence_number\":5", 1);
    assert_eq!(run(&skipped, true), Err(StreamError::InvalidEvent));
    let wrong_id = fixture.replacen("\"item_id\":\"fc_1\"", "\"item_id\":\"fc_other\"", 1);
    assert_eq!(run(&wrong_id, true), Err(StreamError::InvalidEvent));
}

#[test]
fn terminal_and_partial_following_event_in_one_chunk_never_emit()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = include_str!("../fixtures/openai-responses-2026-11-18-function.sse");
    let contracts = [("weather".to_owned(), json!({"type":"object"}))]
        .into_iter()
        .collect();
    let mut stream = OpenAiStream::new(contracts)?;
    let malformed = format!("{fixture}event: response.incomplete\ndata: {{");
    assert_eq!(
        stream.push(malformed.as_bytes()),
        Err(StreamError::InvalidEvent)
    );
    assert_eq!(stream.finish(), Err(StreamError::InvalidEvent));
    let mut stream = OpenAiStream::new(
        [("weather".to_owned(), json!({"type":"object"}))]
            .into_iter()
            .collect(),
    )?;
    stream.push(fixture.as_bytes())?;
    assert_eq!(
        stream.push(b"event: response.incomplete\ndata: {"),
        Err(StreamError::InvalidEvent)
    );
    assert_eq!(stream.finish(), Err(StreamError::InvalidEvent));
    Ok(())
}

#[test]
fn trailing_comment_rejected_at_every_chunk_split() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = format!(
        "{}: heartbeat\n\n",
        include_str!("../fixtures/openai-responses-2026-11-18-function.sse")
    );
    for split in 0..=fixture.len() {
        if !fixture.is_char_boundary(split) {
            continue;
        }
        let mut stream = OpenAiStream::new(
            [("weather".to_owned(), json!({"type":"object"}))]
                .into_iter()
                .collect(),
        )?;
        let (left, right) = fixture.split_at(split);
        let first = stream.push(left.as_bytes());
        if first.is_ok() {
            assert_eq!(
                stream.push(right.as_bytes()),
                Err(StreamError::InvalidEvent),
                "split {split}"
            );
        } else {
            assert_eq!(first, Err(StreamError::InvalidEvent), "split {split}");
        }
        assert_eq!(stream.finish(), Err(StreamError::InvalidEvent));
    }
    Ok(())
}

#[test]
fn text_fixture_and_detailed_usage() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = include_str!("../fixtures/openai-responses-2026-11-18-text.sse");
    assert!(
        matches!(run(fixture, true)?, Some(OpenAiOutcome::Success { text, tools, usage: Some(OpenAiUsage { input: 0, output: 2, total: 2, cache: Some(0), cache_write: Some(0), reasoning: Some(1) }) }) if text == "Héllo" && tools.is_empty())
    );
    let partial = fixture.replace("\"input_tokens_details\":{\"cached_tokens\":0,\"cache_write_tokens\":0},\"output_tokens_details\":{\"reasoning_tokens\":1}", "\"input_tokens_details\":null,\"output_tokens_details\":null");
    assert!(matches!(
        run(&partial, true)?,
        Some(OpenAiOutcome::Success {
            usage: Some(OpenAiUsage {
                input: 0,
                output: 2,
                total: 2,
                cache: None,
                cache_write: None,
                reasoning: None
            }),
            ..
        })
    ));
    let unknown = fixture.replace("\"cached_tokens\":0", "\"cached_tokens\":0,\"extra\":1");
    assert_eq!(run(&unknown, true), Err(StreamError::InvalidEvent));
    Ok(())
}

#[test]
fn function_arguments_require_done_item_and_completion() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = include_str!("../fixtures/openai-responses-2026-11-18-function.sse");
    assert!(matches!(
        run(&fixture.replace('\n', "\r\n"), true)?,
        Some(OpenAiOutcome::Success { .. })
    ));
    assert!(
        matches!(run(fixture, true)?, Some(OpenAiOutcome::Success { tools, usage: None, .. }) if tools.len() == 1 && tools.first().is_some_and(|p| p.id == "call_1" && p.name == "weather" && p.arguments == json!({"city":"Paris"})))
    );
    assert_eq!(
        run(fixture, false)?,
        Some(OpenAiOutcome::InvalidSchema { usage: None })
    );
    let mismatch = fixture.replacen("\\\"Paris\\\"}", "\\\"Lyon\\\"}", 1);
    assert!(run(&mismatch, true).is_err());
    let cut = fixture
        .split("event: response.completed")
        .next()
        .ok_or(StreamError::InvalidEvent)?;
    assert_eq!(run(cut, true), Err(StreamError::Interrupted));
    Ok(())
}

#[test]
fn refused_incomplete_unknown_and_mismatched_event_fail_closed()
-> Result<(), Box<dyn std::error::Error>> {
    assert!(
        matches!(run(include_str!("../fixtures/openai-responses-2026-11-18-refusal.sse"), true)?, Some(OpenAiOutcome::Refusal { reason, usage: None }) if reason == "Non")
    );
    assert_eq!(
        run(
            include_str!("../fixtures/openai-responses-2026-11-18-incomplete.sse"),
            true
        )?,
        Some(OpenAiOutcome::Truncated { usage: None })
    );
    let fixture = include_str!("../fixtures/openai-responses-2026-11-18-text.sse");
    let unknown = fixture.replacen(
        "\"sequence_number\":0",
        "\"unrecognized\":true,\"sequence_number\":0",
        1,
    );
    assert_eq!(run(&unknown, true), Err(StreamError::InvalidEvent));
    let wrong = fixture.replacen("event: response.created", "event: response.completed", 1);
    assert_eq!(run(&wrong, true), Err(StreamError::InvalidEvent));
    let contradictory = fixture.replacen(
        "\"incomplete_details\":null",
        "\"incomplete_details\":{\"reason\":\"max_output_tokens\"}",
        1,
    );
    assert_eq!(run(&contradictory, true), Err(StreamError::InvalidEvent));
    Ok(())
}

#[test]
fn bug_p0_2_openai_2026_fields_and_incomplete_item_semantics() -> Result<(), StreamError> {
    // 1. Reasoning item + obfuscation + cache_write_tokens_details + response.incomplete(content_filter)
    let reasoning_content_filter = concat!(
        "event: response.created\ndata: {\"type\":\"response.created\",\"sequence_number\":0,\"response\":{\"id\":\"resp_r\",\"object\":\"response\",\"created_at\":1,\"status\":\"in_progress\",\"model\":\"gpt-6.1-sol\",\"output\":[],\"incomplete_details\":null,\"usage\":null}}\n\n",
        "event: response.in_progress\ndata: {\"type\":\"response.in_progress\",\"sequence_number\":1,\"response\":{\"id\":\"resp_r\",\"object\":\"response\",\"created_at\":1,\"status\":\"in_progress\",\"model\":\"gpt-6.1-sol\",\"output\":[]}}\n\n",
        "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"sequence_number\":2,\"output_index\":0,\"item\":{\"type\":\"reasoning\",\"id\":\"rs_1\",\"summary\":[],\"content\":[],\"status\":\"in_progress\"}}\n\n",
        "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"sequence_number\":3,\"output_index\":0,\"item\":{\"type\":\"reasoning\",\"id\":\"rs_1\",\"summary\":[],\"content\":[],\"encrypted_content\":\"enc\",\"status\":\"completed\"}}\n\n",
        "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"sequence_number\":4,\"output_index\":1,\"item\":{\"type\":\"message\",\"id\":\"msg_1\",\"status\":\"in_progress\",\"role\":\"assistant\",\"content\":[]}}\n\n",
        "event: response.content_part.added\ndata: {\"type\":\"response.content_part.added\",\"sequence_number\":5,\"item_id\":\"msg_1\",\"output_index\":1,\"content_index\":0,\"part\":{\"type\":\"output_text\",\"text\":\"\",\"annotations\":[],\"logprobs\":[]}}\n\n",
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"sequence_number\":6,\"item_id\":\"msg_1\",\"output_index\":1,\"content_index\":0,\"delta\":\"Partial\",\"logprobs\":[],\"obfuscation\":\"xyz\"}\n\n",
        "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"sequence_number\":7,\"output_index\":1,\"item\":{\"type\":\"message\",\"id\":\"msg_1\",\"status\":\"incomplete\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Partial\",\"annotations\":[],\"logprobs\":[]}]}}\n\n",
        "event: response.incomplete\ndata: {\"type\":\"response.incomplete\",\"sequence_number\":8,\"response\":{\"id\":\"resp_r\",\"object\":\"response\",\"created_at\":1,\"status\":\"incomplete\",\"model\":\"gpt-6.1-sol\",\"output\":[],\"incomplete_details\":{\"reason\":\"content_filter\"},\"usage\":{\"input_tokens\":10,\"output_tokens\":4,\"total_tokens\":14,\"input_tokens_details\":{\"cached_tokens\":2,\"cache_write_tokens\":3,\"cache_write_tokens_details\":{\"ephemeral_5m\":3}}}}}\n\n",
    );
    let outcome = run(reasoning_content_filter, true)?;
    assert_eq!(
        outcome,
        Some(OpenAiOutcome::Refusal {
            reason: String::from("content_filter"),
            usage: Some(crate::openai::OpenAiUsage {
                input: 10,
                output: 4,
                total: 14,
                cache: Some(2),
                cache_write: Some(3),
                reasoning: None,
            }),
        })
    );

    // 2. response.output_item.done with status="incomplete" is allowed on response.incomplete(max_output_tokens)
    let incomplete_msg_trunc = reasoning_content_filter.replace(
        "\"reason\":\"content_filter\"",
        "\"reason\":\"max_output_tokens\"",
    );
    assert!(matches!(
        run(&incomplete_msg_trunc, true)?,
        Some(OpenAiOutcome::Truncated { .. })
    ));

    // 3. Event::Completed still rejects an item whose status stayed "incomplete"!
    let forged_completed = concat!(
        "event: response.created\ndata: {\"type\":\"response.created\",\"sequence_number\":0,\"response\":{\"id\":\"resp_c\",\"object\":\"response\",\"created_at\":1,\"status\":\"in_progress\",\"model\":\"gpt-6.1-sol\",\"output\":[]}}\n\n",
        "event: response.in_progress\ndata: {\"type\":\"response.in_progress\",\"sequence_number\":1,\"response\":{\"id\":\"resp_c\",\"object\":\"response\",\"created_at\":1,\"status\":\"in_progress\",\"model\":\"gpt-6.1-sol\",\"output\":[]}}\n\n",
        "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"sequence_number\":2,\"output_index\":0,\"item\":{\"type\":\"message\",\"id\":\"msg_1\",\"status\":\"in_progress\",\"role\":\"assistant\",\"content\":[]}}\n\n",
        "event: response.content_part.added\ndata: {\"type\":\"response.content_part.added\",\"sequence_number\":3,\"item_id\":\"msg_1\",\"output_index\":0,\"content_index\":0,\"part\":{\"type\":\"output_text\",\"text\":\"\",\"annotations\":[],\"logprobs\":[]}}\n\n",
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"sequence_number\":4,\"item_id\":\"msg_1\",\"output_index\":0,\"content_index\":0,\"delta\":\"Partial\",\"logprobs\":[]}\n\n",
        "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"sequence_number\":5,\"output_index\":0,\"item\":{\"type\":\"message\",\"id\":\"msg_1\",\"status\":\"incomplete\",\"role\":\"assistant\",\"content\":[]}}\n\n",
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"sequence_number\":6,\"response\":{\"id\":\"resp_c\",\"object\":\"response\",\"created_at\":1,\"status\":\"completed\",\"model\":\"gpt-6.1-sol\",\"output\":[{\"type\":\"message\",\"id\":\"msg_1\",\"status\":\"incomplete\",\"role\":\"assistant\",\"content\":[]}]}}\n\n",
    );
    assert_eq!(run(forged_completed, true), Err(StreamError::InvalidEvent));
    Ok(())
}
