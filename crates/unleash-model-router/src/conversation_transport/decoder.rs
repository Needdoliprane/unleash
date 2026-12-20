// SPDX-License-Identifier: Apache-2.0
use super::{ConversationDialect, ConversationOutcome, ConversationTerminal, ConversationUsage};
use crate::anthropic::{AnthropicOutcome, AnthropicStream};
use crate::gemini::{GeminiOutcome, GeminiStream};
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
        ConversationDialect::GoogleGeminiNative => {
            let mut parser = GeminiStream::new(BTreeMap::new())?;
            let _ = parser.push(bytes)?;
            let native = parser.finish()?.ok_or(StreamError::Interrupted)?;
            let (terminal, text, reported_model, usage) = match native {
                GeminiOutcome::Complete {
                    text,
                    tool_calls,
                    usage,
                    model_version,
                    ..
                } if tool_calls.is_empty() => {
                    (ConversationTerminal::Complete, text, model_version, usage)
                }
                GeminiOutcome::Truncated {
                    text,
                    tool_calls,
                    usage,
                    model_version,
                    ..
                } if tool_calls.is_empty() => {
                    (ConversationTerminal::Truncated, text, model_version, usage)
                }
                GeminiOutcome::Complete {
                    usage,
                    model_version,
                    ..
                }
                | GeminiOutcome::Truncated {
                    usage,
                    model_version,
                    ..
                }
                | GeminiOutcome::InvalidSchema {
                    usage,
                    model_version,
                    ..
                } => (
                    ConversationTerminal::InvalidContract,
                    String::new(),
                    model_version,
                    usage,
                ),
                GeminiOutcome::Refusal {
                    reason,
                    usage,
                    model_version,
                } => (
                    ConversationTerminal::Refusal,
                    format!("{reason:?}"),
                    model_version,
                    usage,
                ),
            };
            let (usage_opt, incoherent) = if usage.prompt_tokens.is_none()
                && usage.candidates_tokens.is_none()
                && usage.cached_content_tokens.is_none()
                && usage.thoughts_tokens.is_none()
            {
                (None, false)
            } else {
                match (usage.prompt_tokens, usage.cached_content_tokens) {
                    (Some(prompt), Some(cached)) => match prompt.checked_sub(cached) {
                        Some(uncached) => (
                            Some(ConversationUsage {
                                input: Some(uncached),
                                cached_input: Some(cached),
                                cache_write: None,
                                output: usage.candidates_tokens,
                                reasoning: usage.thoughts_tokens,
                            }),
                            false,
                        ),
                        None => (None, true),
                    },
                    (prompt, cached) => (
                        Some(ConversationUsage {
                            input: prompt,
                            cached_input: cached,
                            cache_write: None,
                            output: usage.candidates_tokens,
                            reasoning: usage.thoughts_tokens,
                        }),
                        false,
                    ),
                }
            };
            (terminal, text, reported_model, usage_opt, incoherent)
        }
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
    #[serde(default, rename = "obfuscation")]
    _obfuscation: Option<String>,
    /// Identifiant de fournisseur amont exposé par certaines passerelles (`OpenRouter`, `LiteLLM`).
    #[serde(default, rename = "provider")]
    _provider: Option<String>,
    /// Métriques de latence optionnelles exposées par `llama.cpp` (`llama-server`) sur le bloc final.
    #[serde(default, rename = "timings")]
    _timings: Option<serde_json::Value>,
    /// Emplacement de slot optionnel exposé par `llama.cpp` (`llama-server`).
    #[serde(default, rename = "id_slot")]
    _id_slot: Option<u64>,
    /// Progression optionnelle de traitement du prompt exposée par `llama.cpp` (`llama-server`).
    #[serde(default, rename = "prompt_progress")]
    _prompt_progress: Option<serde_json::Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    index: u32,
    delta: Delta,
    finish_reason: Option<String>,
    logprobs: Option<serde_json::Value>,
    #[serde(default, rename = "native_finish_reason")]
    _native_finish_reason: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delta {
    role: Option<String>,
    content: Option<String>,
    refusal: Option<String>,
    /// Raisonnement exposé par certains moteurs compatibles (vLLM, `SGLang`, MLX, `DeepSeek`, `OpenRouter`).
    #[serde(default, rename = "reasoning_content")]
    reasoning_content: Option<String>,
    #[serde(default, rename = "reasoning")]
    reasoning: Option<String>,
    #[serde(default, rename = "reasoning_details")]
    _reasoning_details: Option<serde_json::Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireUsage {
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
    prompt_tokens_details: Option<InputDetails>,
    completion_tokens_details: Option<OutputDetails>,
    #[serde(default, rename = "cost")]
    _cost: Option<serde_json::Value>,
    #[serde(default, rename = "is_byok")]
    _is_byok: Option<bool>,
    #[serde(default, rename = "cost_details")]
    _cost_details: Option<serde_json::Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputDetails {
    cached_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
    #[serde(rename = "cache_write_tokens_details")]
    _cache_write_tokens_details: Option<serde_json::Value>,
    audio_tokens: Option<u64>,
    #[serde(default, rename = "video_tokens")]
    video_tokens: Option<u64>,
    #[serde(default, rename = "image_tokens")]
    image_tokens: Option<u64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputDetails {
    #[serde(rename = "reasoning_tokens")]
    reasoning: Option<u64>,
    #[serde(rename = "audio_tokens")]
    audio: Option<u64>,
    #[serde(default, rename = "image_tokens")]
    image: Option<u64>,
    #[serde(default, rename = "video_tokens")]
    video: Option<u64>,
    #[serde(rename = "accepted_prediction_tokens")]
    accepted_prediction: Option<u64>,
    #[serde(rename = "rejected_prediction_tokens")]
    rejected_prediction: Option<u64>,
}
fn completions(bytes: &[u8]) -> Result<ConversationOutcome, StreamError> {
    let mut stream = CompletionStream::new();
    stream.push(bytes)?;
    stream.finish()
}

pub(super) struct ProgressDecoder {
    inner: ProgressKind,
}
enum ProgressKind {
    Responses(OpenAiStream),
    Messages(AnthropicStream),
    Completions(CompletionStream),
    Gemini(GeminiStream),
}
impl ProgressDecoder {
    pub(super) fn new(dialect: ConversationDialect) -> Result<Self, StreamError> {
        Ok(Self {
            inner: match dialect {
                ConversationDialect::OpenaiResponses => {
                    ProgressKind::Responses(OpenAiStream::new(BTreeMap::new())?)
                }
                ConversationDialect::AnthropicMessages => {
                    ProgressKind::Messages(AnthropicStream::new(BTreeMap::new())?)
                }
                ConversationDialect::OpenaiChatCompletions => {
                    ProgressKind::Completions(CompletionStream::new())
                }
                ConversationDialect::GoogleGeminiNative => {
                    ProgressKind::Gemini(GeminiStream::new(BTreeMap::new())?)
                }
            },
        })
    }
    pub(super) fn push(&mut self, bytes: &[u8]) -> Result<(), StreamError> {
        match &mut self.inner {
            ProgressKind::Responses(v) => v.push(bytes),
            ProgressKind::Messages(v) => v.push(bytes),
            ProgressKind::Completions(v) => v.push(bytes),
            ProgressKind::Gemini(v) => v.push(bytes).map(|_| ()),
        }
    }
    pub(super) fn observed_content(&self) -> bool {
        match &self.inner {
            ProgressKind::Responses(v) => v.observed_content(),
            ProgressKind::Messages(v) => v.observed_content(),
            ProgressKind::Completions(v) => v.observed_content(),
            ProgressKind::Gemini(v) => v.observed_content(),
        }
    }
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "Independent wire facts preserve final-marker, usage presence/coherence and parser poisoning"
)]
struct CompletionStream {
    framing: SseDecoder,
    id: Option<String>,
    model: Option<String>,
    text: String,
    refusal: String,
    terminal: Option<ConversationTerminal>,
    done: bool,
    usage: Option<ConversationUsage>,
    usage_seen: bool,
    incoherent: bool,
    reasoning_observed: bool,
    failed: bool,
    received: usize,
}
impl CompletionStream {
    fn new() -> Self {
        Self {
            framing: SseDecoder::new(),
            id: None,
            model: None,
            text: String::new(),
            refusal: String::new(),
            terminal: None,
            done: false,
            usage: None,
            usage_seen: false,
            incoherent: false,
            reasoning_observed: false,
            failed: false,
            received: 0,
        }
    }
    fn observed_content(&self) -> bool {
        !self.failed
            && (!self.text.is_empty() || !self.refusal.is_empty() || self.reasoning_observed)
    }
    fn push(&mut self, bytes: &[u8]) -> Result<(), StreamError> {
        if self.failed {
            return Err(StreamError::InvalidEvent);
        }
        let result = self.push_inner(bytes);
        if result.is_err() {
            self.failed = true;
        }
        result
    }
    fn push_inner(&mut self, bytes: &[u8]) -> Result<(), StreamError> {
        self.received = self.received.saturating_add(bytes.len());
        if self.received > super::MAX_CONVERSATION_RESPONSE_BYTES {
            return Err(StreamError::LimitExceeded);
        }
        for event in self.framing.push(bytes)? {
            self.accept(&event)?;
        }
        Ok(())
    }
    #[allow(
        clippy::too_many_lines,
        reason = "Closed completion events retain identity, terminal and disjoint usage checks in wire order"
    )]
    fn accept(&mut self, event: &crate::SseEvent) -> Result<(), StreamError> {
        if self.done || event.event != "message" {
            return Err(StreamError::InvalidEvent);
        }
        if event.data == "[DONE]" {
            if self.terminal.is_none() {
                return Err(StreamError::Interrupted);
            }
            self.done = true;
            return Ok(());
        }
        let chunk: Chunk = unleash_protocol::from_json_str_strict(&event.data)
            .map_err(|_| StreamError::InvalidEvent)?;
        if chunk.object != "chat.completion.chunk"
            || chunk.id.is_empty()
            || chunk.id.len() > 256
            || !is_valid_reported_model(&chunk.model)
            || chunk.choices.len() > 1
            || self.id.as_ref().is_some_and(|v| v != &chunk.id)
            || self.model.as_ref().is_some_and(|v| v != &chunk.model)
        {
            return Err(StreamError::InvalidEvent);
        }
        let _ = (chunk.created, chunk.system_fingerprint, chunk.service_tier);
        self.id = Some(chunk.id);
        self.model = Some(chunk.model);
        for choice in chunk.choices {
            if choice.index != 0
                || choice.logprobs.is_some()
                || choice
                    .delta
                    .role
                    .as_deref()
                    .is_some_and(|r| r != "assistant")
            {
                return Err(StreamError::InvalidEvent);
            }
            if let Some(prev_terminal) = self.terminal {
                // Certaines passerelles (ex. OpenRouter) répètent le choix terminal sans nouveau texte sur le bloc `usage` final.
                let empty_delta = choice.delta.content.as_deref().unwrap_or("").is_empty()
                    && choice.delta.refusal.as_deref().unwrap_or("").is_empty();
                let repeated_reason_matches =
                    choice.finish_reason.as_deref().is_none_or(|reason| {
                        let mapped = match reason {
                            "stop" => {
                                if self.refusal.is_empty() {
                                    Some(ConversationTerminal::Complete)
                                } else {
                                    Some(ConversationTerminal::Refusal)
                                }
                            }
                            "length" => Some(ConversationTerminal::Truncated),
                            "content_filter" => Some(ConversationTerminal::Refusal),
                            _ => None,
                        };
                        mapped == Some(prev_terminal)
                    });
                if chunk.usage.is_none() || !empty_delta || !repeated_reason_matches {
                    return Err(StreamError::InvalidEvent);
                }
                continue;
            }
            if choice
                .delta
                .reasoning
                .as_deref()
                .is_some_and(|v| !v.is_empty())
                || choice
                    .delta
                    .reasoning_content
                    .as_deref()
                    .is_some_and(|v| !v.is_empty())
            {
                self.reasoning_observed = true;
            }
            if let Some(value) = choice.delta.content {
                self.text.push_str(&value);
            }
            if let Some(value) = choice.delta.refusal {
                self.refusal.push_str(&value);
            }
            if self.text.len().saturating_add(self.refusal.len())
                > super::MAX_CONVERSATION_RESPONSE_BYTES
            {
                return Err(StreamError::LimitExceeded);
            }
            if let Some(reason) = choice.finish_reason {
                self.terminal = Some(match reason.as_str() {
                    "stop" => {
                        if self.refusal.is_empty() {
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
        if let Some(u) = chunk.usage {
            if self.usage_seen || self.terminal.is_none() {
                return Err(StreamError::InvalidEvent);
            }
            self.usage_seen = true;
            let cache = u
                .prompt_tokens_details
                .as_ref()
                .and_then(|d| d.cached_tokens);
            let cache_write = u
                .prompt_tokens_details
                .as_ref()
                .and_then(|d| d.cache_write_tokens);
            let reasoning = u
                .completion_tokens_details
                .as_ref()
                .and_then(|d| d.reasoning);
            let unsupported = u.prompt_tokens_details.as_ref().is_some_and(|d| {
                d.audio_tokens.is_some_and(|n| n > 0)
                    || d.video_tokens.is_some_and(|n| n > 0)
                    || d.image_tokens.is_some_and(|n| n > 0)
            }) || u.completion_tokens_details.as_ref().is_some_and(|d| {
                d.audio.is_some_and(|n| n > 0)
                    || d.image.is_some_and(|n| n > 0)
                    || d.video.is_some_and(|n| n > 0)
                    || d.accepted_prediction.is_some_and(|n| n > 0)
                    || d.rejected_prediction.is_some_and(|n| n > 0)
            });
            let input = u.prompt_tokens.checked_sub(cache.unwrap_or(0));
            self.incoherent = input.is_none()
                || u.prompt_tokens.checked_add(u.completion_tokens) != Some(u.total_tokens)
                || reasoning.is_some_and(|r| r > u.completion_tokens)
                || unsupported;
            if !self.incoherent {
                self.usage = Some(ConversationUsage {
                    input,
                    cached_input: cache,
                    cache_write,
                    output: Some(u.completion_tokens),
                    reasoning,
                });
            }
        }
        Ok(())
    }
    fn finish(mut self) -> Result<ConversationOutcome, StreamError> {
        if self.failed {
            return Err(StreamError::InvalidEvent);
        }
        self.framing.finish()?;
        if !self.done {
            return Err(StreamError::Interrupted);
        }
        let terminal = self.terminal.ok_or(StreamError::Interrupted)?;
        if terminal == ConversationTerminal::Refusal && !self.refusal.is_empty() {
            self.text = self.refusal;
        }
        Ok(ConversationOutcome {
            terminal,
            text: self.text,
            reported_model: self.model,
            usage: self.usage,
            usage_incoherent: self.incoherent,
            locality: DataLocality::ApprovedRemote,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bug_p0_3_accepts_final_chat_chunk_carrying_both_finish_reason_and_usage()
    -> Result<(), StreamError> {
        let sse = concat!(
            "data: {\"id\":\"chat-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"fixture-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Bonjour\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chat-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"fixture-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":5,\"total_tokens\":17,\"prompt_tokens_details\":{\"cached_tokens\":2}}}\n\n",
            "data: [DONE]\n\n"
        );
        let mut progress = ProgressDecoder::new(ConversationDialect::OpenaiChatCompletions)?;
        progress.push(sse.as_bytes())?;
        assert!(progress.observed_content());

        let outcome = decode(ConversationDialect::OpenaiChatCompletions, sse.as_bytes())?;
        assert_eq!(outcome.terminal, ConversationTerminal::Complete);
        assert_eq!(outcome.text, "Bonjour");
        assert!(!outcome.usage_incoherent);
        assert_eq!(
            outcome.usage,
            Some(ConversationUsage {
                input: Some(10),
                cached_input: Some(2),
                cache_write: None,
                output: Some(5),
                reasoning: None,
            })
        );
        Ok(())
    }

    #[test]
    fn t_pass3_openrouter_free_reasoning_and_trailing_usage_chunk() -> Result<(), StreamError> {
        let sse = concat!(
            ": OPENROUTER PROCESSING\n\n",
            "data: {\"id\":\"gen-p3-1\",\"object\":\"chat.completion.chunk\",\"created\":1797781702,\"model\":\"nvidia/nemotron-3.5-lightning:free\",\"provider\":\"Nvidia\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"\",\"role\":\"assistant\",\"reasoning\":\"Think\",\"reasoning_details\":[{\"type\":\"reasoning.text\",\"text\":\"Think\",\"format\":\"unknown\",\"index\":0}]},\"finish_reason\":null,\"native_finish_reason\":null}]}\n\n",
            "data: {\"id\":\"gen-p3-1\",\"object\":\"chat.completion.chunk\",\"created\":1797781702,\"model\":\"nvidia/nemotron-3.5-lightning:free\",\"provider\":\"Nvidia\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Bonjour OpenRouter !\",\"role\":\"assistant\"},\"finish_reason\":null,\"native_finish_reason\":null}]}\n\n",
            "data: {\"id\":\"gen-p3-1\",\"object\":\"chat.completion.chunk\",\"created\":1797781702,\"model\":\"nvidia/nemotron-3.5-lightning:free\",\"provider\":\"Nvidia\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"\",\"role\":\"assistant\",\"reasoning\":null},\"finish_reason\":\"stop\",\"native_finish_reason\":\"stop\"}]}\n\n",
            "data: {\"id\":\"gen-p3-1\",\"object\":\"chat.completion.chunk\",\"created\":1797781702,\"model\":\"nvidia/nemotron-3.5-lightning:free\",\"provider\":\"Nvidia\",\"service_tier\":null,\"choices\":[{\"index\":0,\"delta\":{\"content\":\"\",\"role\":\"assistant\"},\"finish_reason\":\"stop\",\"native_finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":21,\"completion_tokens\":30,\"total_tokens\":51,\"cost\":0,\"is_byok\":false,\"prompt_tokens_details\":{\"cached_tokens\":0,\"cache_write_tokens\":0,\"audio_tokens\":0,\"video_tokens\":0},\"cost_details\":{\"upstream_inference_cost\":0},\"completion_tokens_details\":{\"reasoning_tokens\":20,\"image_tokens\":0,\"audio_tokens\":0}}}\n\n",
            "data: [DONE]\n\n"
        );
        let mut progress = ProgressDecoder::new(ConversationDialect::OpenaiChatCompletions)?;
        progress.push(sse.as_bytes())?;
        assert!(progress.observed_content());

        let outcome = decode(ConversationDialect::OpenaiChatCompletions, sse.as_bytes())?;
        assert_eq!(outcome.terminal, ConversationTerminal::Complete);
        assert_eq!(outcome.text, "Bonjour OpenRouter !");
        assert!(!outcome.usage_incoherent);
        assert_eq!(
            outcome.usage,
            Some(ConversationUsage {
                input: Some(21),
                cached_input: Some(0),
                cache_write: Some(0),
                output: Some(30),
                reasoning: Some(20),
            })
        );
        Ok(())
    }
}
