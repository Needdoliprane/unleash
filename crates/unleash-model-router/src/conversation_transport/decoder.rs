use super::{ConversationDialect, ConversationOutcome, ConversationTerminal, ConversationUsage};
use crate::anthropic::{AnthropicOutcome, AnthropicStream};
use crate::openai::{OpenAiOutcome, OpenAiStream};
use crate::{SseDecoder, StreamError, is_valid_reported_model};
use serde::Deserialize;
use std::collections::BTreeMap;
use unleash_domain::DataLocality;

/// Native parsers deliberately receive no tool contracts.
#[allow(
    clippy::too_many_lines,
    reason = "Native outcomes are mapped without erasing their distinct terminal and usage semantics"
)]
pub(super) fn decode(
    dialect: ConversationDialect,
    bytes: &[u8],
) -> Result<ConversationOutcome, StreamError> {
    let (terminal, text, reported_model, usage, usage_incoherent) = match dialect {
        ConversationDialect::OpenaiResponses => {
            let mut parser = OpenAiStream::new(BTreeMap::new())?;
            parser.push(bytes)?;
            let native = parser.finish()?.ok_or(StreamError::Interrupted)?;
            let model = parser.reported_model().map(str::to_owned);
            let (terminal, text, usage) = match native {
                OpenAiOutcome::Success { text, tools, usage } if tools.is_empty() => {
                    (ConversationTerminal::Complete, text, usage)
                }
                OpenAiOutcome::Success { usage, .. } | OpenAiOutcome::InvalidSchema { usage } => {
                    (ConversationTerminal::InvalidContract, String::new(), usage)
                }
                OpenAiOutcome::Refusal { reason, usage } => {
                    (ConversationTerminal::Refusal, reason, usage)
                }
                OpenAiOutcome::Truncated { usage } => {
                    (ConversationTerminal::Truncated, String::new(), usage)
                }
            };
            let (usage, incoherent) = match usage {
                None => (None, false),
                Some(u) => {
                    let input = u.input.checked_sub(u.cache.unwrap_or(0));
                    let coherent = input.is_some()
                        && u.input.checked_add(u.output) == Some(u.total)
                        && u.reasoning.is_none_or(|r| r <= u.output);
                    if coherent {
                        (
                            Some(ConversationUsage {
                                input,
                                cached_input: u.cache,
                                cache_write: u.cache_write,
                                output: Some(u.output),
                                reasoning: u.reasoning,
                            }),
                            false,
                        )
                    } else {
                        (None, true)
                    }
                }
            };
            (terminal, text, model, usage, incoherent)
        }
        ConversationDialect::AnthropicMessages => {
            let mut parser = AnthropicStream::new(BTreeMap::new())?;
            parser.push(bytes)?;
            let native = parser.finish()?.ok_or(StreamError::Interrupted)?;
            let model = parser.reported_model().map(str::to_owned);
            let (terminal, text, u) = match native {
                AnthropicOutcome::Success {
                    text, tools, usage, ..
                } if tools.is_empty() => (ConversationTerminal::Complete, text, usage),
                AnthropicOutcome::Success { usage, .. }
                | AnthropicOutcome::InvalidSchema { usage } => {
                    (ConversationTerminal::InvalidContract, String::new(), usage)
                }
                AnthropicOutcome::Refusal { explanation, usage } => (
                    ConversationTerminal::Refusal,
                    explanation.unwrap_or_default(),
                    usage,
                ),
                AnthropicOutcome::Truncated { usage, .. } => {
                    (ConversationTerminal::Truncated, String::new(), usage)
                }
            };
            let usage = if u.input.is_none()
                && u.output.is_none()
                && u.cache_read.is_none()
                && u.cache_creation.is_none()
            {
                None
            } else {
                Some(ConversationUsage {
                    input: u.input,
                    cached_input: u.cache_read,
                    cache_write: u.cache_creation,
                    output: u.output,
                    reasoning: None,
                })
            };
            (terminal, text, model, usage, false)
        }
        ConversationDialect::OpenaiChatCompletions => return completions(bytes),
    };
    Ok(ConversationOutcome {
        terminal,
        text,
        reported_model,
        usage,
        usage_incoherent,
        locality: DataLocality::ApprovedRemote,
    })
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Chunk {
    id: String,
    object: String,
    created: u64,
    model: String,
    choices: Vec<Choice>,
    usage: Option<WireUsage>,
    system_fingerprint: Option<String>,
    service_tier: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    index: u32,
    delta: Delta,
    finish_reason: Option<String>,
    logprobs: Option<serde_json::Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delta {
    role: Option<String>,
    content: Option<String>,
    refusal: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireUsage {
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
    prompt_tokens_details: Option<InputDetails>,
    completion_tokens_details: Option<OutputDetails>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputDetails {
    cached_tokens: Option<u64>,
    audio_tokens: Option<u64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputDetails {
    #[serde(rename = "reasoning_tokens")]
    reasoning: Option<u64>,
    #[serde(rename = "audio_tokens")]
    audio: Option<u64>,
    #[serde(rename = "accepted_prediction_tokens")]
    accepted_prediction: Option<u64>,
    #[serde(rename = "rejected_prediction_tokens")]
    rejected_prediction: Option<u64>,
}
#[allow(
    clippy::too_many_lines,
    reason = "Closed native completion stream validation is kept in wire order"
)]
fn completions(bytes: &[u8]) -> Result<ConversationOutcome, StreamError> {
    let mut framing = SseDecoder::new();
    let events = framing.push(bytes)?;
    framing.finish()?;
    let mut id = None;
    let mut model = None;
    let mut text = String::new();
    let mut refusal = String::new();
    let mut terminal = None;
    let mut done = false;
    let mut usage = None;
    let mut usage_seen = false;
    let mut incoherent = false;
    for event in events {
        if done || event.event != "message" {
            return Err(StreamError::InvalidEvent);
        }
        if event.data == "[DONE]" {
            if terminal.is_none() {
                return Err(StreamError::Interrupted);
            }
            done = true;
            continue;
        }
        let chunk: Chunk = unleash_protocol::from_json_str_strict(&event.data)
            .map_err(|_| StreamError::InvalidEvent)?;
        if chunk.object != "chat.completion.chunk"
            || chunk.id.is_empty()
            || chunk.id.len() > 256
            || !is_valid_reported_model(&chunk.model)
            || chunk.choices.len() > 1
            || id.as_ref().is_some_and(|v| v != &chunk.id)
            || model.as_ref().is_some_and(|v| v != &chunk.model)
        {
            return Err(StreamError::InvalidEvent);
        }
        let _ = (chunk.created, chunk.system_fingerprint, chunk.service_tier);
        id = Some(chunk.id);
        model = Some(chunk.model);
        if let Some(u) = chunk.usage {
            if usage_seen || terminal.is_none() || !chunk.choices.is_empty() {
                return Err(StreamError::InvalidEvent);
            }
            usage_seen = true;
            let cache = u
                .prompt_tokens_details
                .as_ref()
                .and_then(|d| d.cached_tokens);
            let reasoning = u
                .completion_tokens_details
                .as_ref()
                .and_then(|d| d.reasoning);
            let unsupported = u
                .prompt_tokens_details
                .as_ref()
                .is_some_and(|d| d.audio_tokens.is_some_and(|n| n > 0))
                || u.completion_tokens_details.as_ref().is_some_and(|d| {
                    d.audio.is_some_and(|n| n > 0)
                        || d.accepted_prediction.is_some_and(|n| n > 0)
                        || d.rejected_prediction.is_some_and(|n| n > 0)
                });
            let input = u.prompt_tokens.checked_sub(cache.unwrap_or(0));
            incoherent = input.is_none()
                || u.prompt_tokens.checked_add(u.completion_tokens) != Some(u.total_tokens)
                || reasoning.is_some_and(|r| r > u.completion_tokens)
                || unsupported;
            if !incoherent {
                usage = Some(ConversationUsage {
                    input,
                    cached_input: cache,
                    cache_write: None,
                    output: Some(u.completion_tokens),
                    reasoning,
                });
            }
        }
        for choice in chunk.choices {
            if terminal.is_some()
                || choice.index != 0
                || choice.logprobs.is_some()
                || choice
                    .delta
                    .role
                    .as_deref()
                    .is_some_and(|r| r != "assistant")
            {
                return Err(StreamError::InvalidEvent);
            }
            if let Some(value) = choice.delta.content {
                text.push_str(&value);
            }
            if let Some(value) = choice.delta.refusal {
                refusal.push_str(&value);
            }
            if text.len().saturating_add(refusal.len()) > super::MAX_CONVERSATION_RESPONSE_BYTES {
                return Err(StreamError::LimitExceeded);
            }
            if let Some(reason) = choice.finish_reason {
                terminal = Some(match reason.as_str() {
                    "stop" => {
                        if refusal.is_empty() {
                            ConversationTerminal::Complete
                        } else {
                            ConversationTerminal::Refusal
                        }
                    }
                    "length" => ConversationTerminal::Truncated,
                    "content_filter" => ConversationTerminal::Refusal,
                    _ => return Err(StreamError::InvalidEvent),
                });
            }
        }
    }
    if !done {
        return Err(StreamError::Interrupted);
    }
    let terminal = terminal.ok_or(StreamError::Interrupted)?;
    if terminal == ConversationTerminal::Refusal && !refusal.is_empty() {
        text = refusal;
    }
    Ok(ConversationOutcome {
        terminal,
        text,
        reported_model: model,
        usage,
        usage_incoherent: incoherent,
        locality: DataLocality::ApprovedRemote,
    })
}
