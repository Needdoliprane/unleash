// SPDX-License-Identifier: Apache-2.0
//! Native Google Gemini REST & SSE dialect (`ADR-28` Axe B).
//!
//! Supports Google AI Studio (`generativelanguage.googleapis.com`) and Google Cloud Vertex AI
//! regional endpoints across all Gemini model families (`gemini-neon`, `gemini-carbon`,
//! `gemini-2.5-pro`, `gemini-2.5-flash`, `gemini-2.5-flash-lite`, `gemini-3-pro-preview`,
//! dated snapshots, and custom Vertex fine-tuned endpoints) with zero hardcoded model allowlist.
//!
//! ## Design invariants
//! - Explicit Unleash history only (`context_mode=explicit_unleash_history`); no server-side
//!   session/thread/continuation handles are representable in outbound requests.
//! - Exact preservation of opaque `thoughtSignature` tokens across multi-tool turns.
//! - Local JSON Schema validation (`jsonschema`) of every emitted `functionCall.args`; invalid or
//!   undeclared tool calls map deterministically to `GeminiOutcome::InvalidSchema`.
//! - Interrupted streams without a terminal `finishReason` or `promptFeedback.blockReason` never
//!   fabricate `GeminiOutcome::Complete`.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{self, Deserializer};
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Value, json};

use crate::{
    MAX_ARGUMENTS, MAX_CHUNK, MAX_EVENT, MAX_MODEL_NAME, MAX_TOOLS, SseDecoder, StreamError,
    ToolProposal, is_valid_reported_model,
};

/// Maximum serialized byte size of an outbound Gemini `generateContent` JSON body (512 KiB).
pub const MAX_GEMINI_REQUEST_BYTES: usize = 524_288;
/// Maximum number of `Content` turns accepted in one outbound request.
pub const MAX_GEMINI_CONTENTS: usize = 256;
/// Maximum number of `Part` items accepted inside one `Content` turn.
pub const MAX_GEMINI_PARTS_PER_CONTENT: usize = 128;
/// Maximum number of opaque `thoughtSignature` tokens captured in one response.
pub const MAX_GEMINI_THOUGHT_SIGNATURES: usize = 256;
/// Maximum byte length of a single opaque `thoughtSignature`.
pub const MAX_GEMINI_SIGNATURE_BYTES: usize = MAX_ARGUMENTS;
/// Maximum byte length of a `responseId`.
const MAX_RESPONSE_ID_LEN: usize = 256;

/// Validate a Gemini model identifier or Vertex AI endpoint path without any hardcoded allowlist.
///
/// Accepts arbitrary model names (`gemini-neon`, `gemini-carbon`, `gemini-2.5-pro`,
/// `gemini-2.5-flash`, `gemini-2.5-flash-lite`, `gemini-3-pro-preview`, dated IDs, custom
/// fine-tuned IDs, optional `models/` prefix, or Vertex resource paths such as
/// `endpoints/1234567890` / `projects/.../locations/.../endpoints/...`).
///
/// # Errors
/// Rejects empty, oversized, control-character, whitespace, path-traversal (`..`), or
/// URL-injection (`?`, `#`, `&`, `\`, `%`) identifiers.
pub fn validate_gemini_model_id(model: &str) -> Result<&str, StreamError> {
    let trimmed = model.trim();
    let normalized = trimmed.strip_prefix("models/").unwrap_or(trimmed);
    if normalized.is_empty()
        || normalized.len() > MAX_MODEL_NAME
        || normalized.contains("..")
        || normalized.starts_with('/')
        || normalized.ends_with('/')
        || normalized.contains("//")
        || normalized.bytes().any(|b| {
            b.is_ascii_whitespace()
                || b.is_ascii_control()
                || matches!(b, b'?' | b'#' | b'&' | b'\\' | b'%')
        })
    {
        return Err(StreamError::InvalidContract);
    }
    if normalized.contains('/') {
        let valid_vertex_prefix =
            normalized.starts_with("projects/") || normalized.starts_with("endpoints/");
        if !valid_vertex_prefix {
            return Err(StreamError::InvalidContract);
        }
    }
    Ok(normalized)
}

/// Conversational role in Gemini explicit `contents` history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GeminiRole {
    /// Human input or tool execution results (`functionResponse`).
    User,
    /// Model output, thoughts, and tool proposals (`functionCall`).
    Model,
}

/// Inline base64-encoded multimodal payload (`inlineData: { mimeType, data }`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GeminiInlineData {
    /// IANA media type (e.g. `"image/png"`, `"application/pdf"`, `"audio/wav"`).
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    /// Standard base64-encoded bytes.
    pub data: String,
}

impl fmt::Debug for GeminiInlineData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeminiInlineData")
            .field("mime_type", &self.mime_type)
            .field("data_len", &self.data.len())
            .finish_non_exhaustive()
    }
}

/// Structured model function call (`functionCall: { name, args }`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeminiFunctionCall {
    /// Declared function name.
    pub name: String,
    /// JSON object arguments for the function.
    #[serde(default = "empty_json_object")]
    pub args: Value,
    /// Optional provider-assigned call correlation ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// User-side tool execution result (`functionResponse: { name, response }`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeminiFunctionResponse {
    /// Name of the function that was called.
    pub name: String,
    /// Structured JSON object response payload.
    pub response: Value,
    /// Optional call correlation ID matching the originating `functionCall.id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// Opaque thought signature captured from a Gemini model response turn.
///
/// Gemini reasoning models require echoing exact `thoughtSignature` bytes back on the
/// subsequent `model` turn before the `user` `functionResponse` turn in multi-tool loops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeminiThoughtSignature {
    /// Zero-based index into `tool_calls` when attached directly to a `functionCall` part,
    /// or `None` when attached to a thought or text part.
    pub tool_call_index: Option<usize>,
    /// Exact opaque signature token emitted by Gemini.
    pub signature: String,
}

/// Single typed part inside a Gemini `Content` or `systemInstruction` payload.
#[derive(Debug, Clone, PartialEq)]
pub enum GeminiPart {
    /// Plain text part, optionally carrying an opaque `thoughtSignature`.
    Text {
        /// UTF-8 text content.
        text: String,
        /// Optional opaque signature attached to this text part.
        thought_signature: Option<String>,
    },
    /// Multimodal inline binary payload (`inlineData`).
    InlineData(GeminiInlineData),
    /// Opaque or visible reasoning part (`thought: true`), optionally carrying `thoughtSignature`.
    Thought {
        /// Optional reasoning text (omitted for opaque signature-only thought parts).
        text: Option<String>,
        /// Optional opaque signature attached to this thought part.
        thought_signature: Option<String>,
    },
    /// Model tool call (`functionCall`) with optional opaque `thoughtSignature`.
    FunctionCall {
        /// Function call name and JSON arguments.
        call: GeminiFunctionCall,
        /// Optional opaque signature that must be echoed on the next turn.
        thought_signature: Option<String>,
    },
    /// User-supplied tool execution result (`functionResponse`).
    FunctionResponse(GeminiFunctionResponse),
}

impl GeminiPart {
    /// Build a plain text part without a thought signature.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            thought_signature: None,
        }
    }

    /// Build a multimodal `inlineData` part.
    #[must_use]
    pub fn inline_data(mime_type: impl Into<String>, data: impl Into<String>) -> Self {
        Self::InlineData(GeminiInlineData {
            mime_type: mime_type.into(),
            data: data.into(),
        })
    }

    /// Build an opaque thought part carrying only `thought: true` and `thoughtSignature`.
    #[must_use]
    pub fn opaque_thought(thought_signature: impl Into<String>) -> Self {
        Self::Thought {
            text: None,
            thought_signature: Some(thought_signature.into()),
        }
    }

    /// Build a `functionCall` part with an optional opaque `thoughtSignature`.
    #[must_use]
    pub fn function_call(
        name: impl Into<String>,
        args: Value,
        thought_signature: Option<String>,
    ) -> Self {
        Self::FunctionCall {
            call: GeminiFunctionCall {
                name: name.into(),
                args,
                id: None,
            },
            thought_signature,
        }
    }

    /// Build a `functionResponse` part.
    #[must_use]
    pub fn function_response(name: impl Into<String>, response: Value) -> Self {
        Self::FunctionResponse(GeminiFunctionResponse {
            name: name.into(),
            response,
            id: None,
        })
    }
}

impl Serialize for GeminiPart {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Text {
                text,
                thought_signature,
            } => {
                let len = 1 + usize::from(thought_signature.is_some());
                let mut map = serializer.serialize_map(Some(len))?;
                map.serialize_entry("text", text)?;
                if let Some(sig) = thought_signature {
                    map.serialize_entry("thoughtSignature", sig)?;
                }
                map.end()
            }
            Self::InlineData(inline) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("inlineData", inline)?;
                map.end()
            }
            Self::Thought {
                text,
                thought_signature,
            } => {
                let len =
                    1 + usize::from(text.is_some()) + usize::from(thought_signature.is_some());
                let mut map = serializer.serialize_map(Some(len))?;
                map.serialize_entry("thought", &true)?;
                if let Some(t) = text {
                    map.serialize_entry("text", t)?;
                }
                if let Some(sig) = thought_signature {
                    map.serialize_entry("thoughtSignature", sig)?;
                }
                map.end()
            }
            Self::FunctionCall {
                call,
                thought_signature,
            } => {
                let len = 1 + usize::from(thought_signature.is_some());
                let mut map = serializer.serialize_map(Some(len))?;
                map.serialize_entry("functionCall", call)?;
                if let Some(sig) = thought_signature {
                    map.serialize_entry("thoughtSignature", sig)?;
                }
                map.end()
            }
            Self::FunctionResponse(response) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("functionResponse", response)?;
                map.end()
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGeminiPart {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thought: Option<bool>,
    #[serde(default, rename = "thoughtSignature")]
    thought_signature: Option<String>,
    #[serde(default, rename = "inlineData")]
    inline_data: Option<GeminiInlineData>,
    #[serde(default, rename = "functionCall")]
    function_call: Option<GeminiFunctionCall>,
    #[serde(default, rename = "functionResponse")]
    function_response: Option<GeminiFunctionResponse>,
}

impl<'de> Deserialize<'de> for GeminiPart {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawGeminiPart::deserialize(deserializer)?;
        if let Some(call) = raw.function_call {
            return Ok(Self::FunctionCall {
                call,
                thought_signature: raw.thought_signature,
            });
        }
        if let Some(resp) = raw.function_response {
            return Ok(Self::FunctionResponse(resp));
        }
        if let Some(inline) = raw.inline_data {
            return Ok(Self::InlineData(inline));
        }
        if raw.thought == Some(true) {
            return Ok(Self::Thought {
                text: raw.text,
                thought_signature: raw.thought_signature,
            });
        }
        if let Some(text) = raw.text {
            return Ok(Self::Text {
                text,
                thought_signature: raw.thought_signature,
            });
        }
        if let Some(sig) = raw.thought_signature {
            return Ok(Self::Thought {
                text: None,
                thought_signature: Some(sig),
            });
        }
        Err(de::Error::custom(
            "GeminiPart must contain text, inlineData, functionCall, functionResponse, or thought",
        ))
    }
}

/// One explicit conversational turn in `contents`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeminiContent {
    /// Turn role (`user` or `model`).
    pub role: GeminiRole,
    /// Ordered parts composing this turn.
    pub parts: Vec<GeminiPart>,
}

impl GeminiContent {
    /// Build a `user` turn from explicit parts.
    #[must_use]
    pub fn user(parts: Vec<GeminiPart>) -> Self {
        Self {
            role: GeminiRole::User,
            parts,
        }
    }

    /// Build a single-text `user` turn.
    #[must_use]
    pub fn user_text(text: impl Into<String>) -> Self {
        Self::user(vec![GeminiPart::text(text)])
    }

    /// Build a `model` turn from explicit parts.
    #[must_use]
    pub fn model(parts: Vec<GeminiPart>) -> Self {
        Self {
            role: GeminiRole::Model,
            parts,
        }
    }

    /// Build a single-text `model` turn.
    #[must_use]
    pub fn model_text(text: impl Into<String>) -> Self {
        Self::model(vec![GeminiPart::text(text)])
    }

    /// Build a `user` turn carrying one or more `functionResponse` parts.
    #[must_use]
    pub fn function_responses(responses: Vec<GeminiFunctionResponse>) -> Self {
        Self::user(
            responses
                .into_iter()
                .map(GeminiPart::FunctionResponse)
                .collect(),
        )
    }

    /// Reconstruct a `model` turn from a prior Gemini outcome while preserving every opaque
    /// `thoughtSignature` verbatim before appending the subsequent `user` `functionResponse` turn.
    ///
    /// - Signatures with `tool_call_index: None` are emitted as opaque `thought: true` parts
    ///   preserving their exact `thoughtSignature` bytes.
    /// - Signatures with `tool_call_index: Some(i)` are attached directly onto the corresponding
    ///   `functionCall` part `i`. Any extra or out-of-range signatures are preserved as opaque
    ///   `thought: true` parts so no signature bytes are ever dropped.
    #[must_use]
    pub fn from_turn_with_signatures(
        text: &str,
        tool_calls: &[ToolProposal],
        thought_signatures: &[GeminiThoughtSignature],
    ) -> Self {
        let mut parts = Vec::new();
        let mut tool_sig_map: BTreeMap<usize, String> = BTreeMap::new();

        for sig in thought_signatures {
            match sig.tool_call_index {
                Some(idx) if idx < tool_calls.len() && !tool_sig_map.contains_key(&idx) => {
                    tool_sig_map.insert(idx, sig.signature.clone());
                }
                _ => {
                    parts.push(GeminiPart::opaque_thought(sig.signature.clone()));
                }
            }
        }

        if !text.is_empty() {
            parts.push(GeminiPart::text(text));
        }

        for (idx, tool) in tool_calls.iter().enumerate() {
            let thought_signature = tool_sig_map.remove(&idx);
            let call_id = if tool.id.is_empty() || tool.id.starts_with("gemini_call_") {
                None
            } else {
                Some(tool.id.clone())
            };
            parts.push(GeminiPart::FunctionCall {
                call: GeminiFunctionCall {
                    name: tool.name.clone(),
                    args: tool.arguments.clone(),
                    id: call_id,
                },
                thought_signature,
            });
        }

        Self::model(parts)
    }
}

/// Top-level `systemInstruction` payload (`{ "parts": [...] }`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeminiSystemInstruction {
    /// Ordered system prompt parts.
    pub parts: Vec<GeminiPart>,
}

impl GeminiSystemInstruction {
    /// Build a single-text `systemInstruction`.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            parts: vec![GeminiPart::text(text)],
        }
    }
}

/// Single function declaration inside `tools[].functionDeclarations`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeminiFunctionDeclaration {
    /// Function identifier matched against emitted `functionCall.name`.
    pub name: String,
    /// Optional human-readable description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional JSON Schema describing the function's object arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<Value>,
}

/// Gemini `tools` container entry carrying `functionDeclarations`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeminiTool {
    /// Declared functions callable by the model.
    #[serde(rename = "functionDeclarations")]
    pub function_declarations: Vec<GeminiFunctionDeclaration>,
}

/// Function calling mode for `toolConfig.functionCallingConfig.mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GeminiFunctionCallingMode {
    /// Model decides between text and function calls (`AUTO`).
    Auto,
    /// Model must emit one of the allowed function calls (`ANY`).
    Any,
    /// Function calling disabled for this turn (`NONE`).
    None,
}

/// `functionCallingConfig` payload inside `toolConfig`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeminiFunctionCallingConfig {
    /// Function calling mode (`AUTO`, `ANY`, `NONE`).
    pub mode: GeminiFunctionCallingMode,
    /// Optional whitelist of callable function names (used with `ANY` mode).
    #[serde(
        default,
        rename = "allowedFunctionNames",
        skip_serializing_if = "Option::is_none"
    )]
    pub allowed_function_names: Option<Vec<String>>,
}

/// Top-level `toolConfig` payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeminiToolConfig {
    /// Function calling configuration.
    #[serde(rename = "functionCallingConfig")]
    pub function_calling_config: GeminiFunctionCallingConfig,
}

/// Reasoning effort level for Gemini thinking models (`thinkingLevel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ThinkingLevel {
    /// Minimal reasoning effort (`MINIMAL`).
    Minimal,
    /// Low reasoning effort (`LOW`).
    Low,
    /// Medium reasoning effort (`MEDIUM`).
    Medium,
    /// High reasoning effort (`HIGH`).
    High,
}

/// Thinking/reasoning configuration serialized under `generationConfig.thinkingConfig`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ThinkingConfig {
    /// Token budget for thinking models (`thinkingBudget`).
    #[serde(
        default,
        rename = "thinkingBudget",
        skip_serializing_if = "Option::is_none"
    )]
    pub thinking_budget: Option<u32>,
    /// Named thinking effort level (`thinkingLevel`).
    #[serde(
        default,
        rename = "thinkingLevel",
        skip_serializing_if = "Option::is_none"
    )]
    pub thinking_level: Option<ThinkingLevel>,
    /// Whether to include thought summaries in the response (`includeThoughts`).
    #[serde(
        default,
        rename = "includeThoughts",
        skip_serializing_if = "Option::is_none"
    )]
    pub include_thoughts: Option<bool>,
}

/// Generation controls, structured output schema, and `thinkingConfig`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GeminiGenerationConfig {
    /// Sampling temperature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// Nucleus sampling `topP`.
    #[serde(default, rename = "topP", skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    /// Top-K sampling `topK`.
    #[serde(default, rename = "topK", skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    /// Maximum output tokens (`maxOutputTokens`).
    #[serde(
        default,
        rename = "maxOutputTokens",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_output_tokens: Option<u32>,
    /// Stop sequences (`stopSequences`).
    #[serde(
        default,
        rename = "stopSequences",
        skip_serializing_if = "Option::is_none"
    )]
    pub stop_sequences: Option<Vec<String>>,
    /// Structured output MIME type, e.g. `"application/json"` (`responseMimeType`).
    #[serde(
        default,
        rename = "responseMimeType",
        skip_serializing_if = "Option::is_none"
    )]
    pub response_mime_type: Option<String>,
    /// Structured output JSON Schema (`responseSchema`).
    #[serde(
        default,
        rename = "responseSchema",
        skip_serializing_if = "Option::is_none"
    )]
    pub response_schema: Option<Value>,
    /// Reasoning/thinking configuration (`thinkingConfig`).
    #[serde(
        default,
        rename = "thinkingConfig",
        skip_serializing_if = "Option::is_none"
    )]
    pub thinking_config: Option<ThinkingConfig>,
}

/// Explicit-history native Gemini `generateContent` / `streamGenerateContent` request body.
///
/// Closed schema: carries only explicit Unleash history (`systemInstruction`, `contents`),
/// native tools (`tools`, `toolConfig`), and `generationConfig`. Server-side continuation
/// handles (`previous_response_id`, `conversation`, `cachedContent`, etc.) are unrepresentable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeminiGenerateRequestBody {
    /// Optional explicit system instruction (`systemInstruction`).
    #[serde(
        default,
        rename = "systemInstruction",
        skip_serializing_if = "Option::is_none"
    )]
    pub system_instruction: Option<GeminiSystemInstruction>,
    /// Explicit alternating conversational turns (`contents`).
    pub contents: Vec<GeminiContent>,
    /// Optional native function declarations (`tools`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<GeminiTool>>,
    /// Optional function calling configuration (`toolConfig`).
    #[serde(
        default,
        rename = "toolConfig",
        skip_serializing_if = "Option::is_none"
    )]
    pub tool_config: Option<GeminiToolConfig>,
    /// Optional generation, structured output, and thinking configuration (`generationConfig`).
    #[serde(
        default,
        rename = "generationConfig",
        skip_serializing_if = "Option::is_none"
    )]
    pub generation_config: Option<GeminiGenerationConfig>,
}

impl GeminiGenerateRequestBody {
    /// Create a request body from explicit conversational `contents`.
    #[must_use]
    pub fn new(contents: Vec<GeminiContent>) -> Self {
        Self {
            system_instruction: None,
            contents,
            tools: None,
            tool_config: None,
            generation_config: None,
        }
    }

    /// Create a single-turn user text request body.
    #[must_use]
    pub fn from_user_text(text: impl Into<String>) -> Self {
        Self::new(vec![GeminiContent::user_text(text)])
    }

    /// Attach a `systemInstruction`.
    #[must_use]
    pub fn with_system_instruction(mut self, instruction: GeminiSystemInstruction) -> Self {
        self.system_instruction = Some(instruction);
        self
    }

    /// Attach native `functionDeclarations` under `tools`.
    #[must_use]
    pub fn with_tools(mut self, tools: Vec<GeminiTool>) -> Self {
        self.tools = Some(tools);
        self
    }

    /// Attach `toolConfig`.
    #[must_use]
    pub fn with_tool_config(mut self, tool_config: GeminiToolConfig) -> Self {
        self.tool_config = Some(tool_config);
        self
    }

    /// Attach `generationConfig`.
    #[must_use]
    pub fn with_generation_config(mut self, config: GeminiGenerationConfig) -> Self {
        self.generation_config = Some(config);
        self
    }

    /// Set `generationConfig.thinkingConfig`, creating `generationConfig` if absent.
    #[must_use]
    pub fn with_thinking_config(mut self, thinking: ThinkingConfig) -> Self {
        let cfg = self
            .generation_config
            .get_or_insert_with(GeminiGenerationConfig::default);
        cfg.thinking_config = Some(thinking);
        self
    }

    /// Set structured output (`responseMimeType` + `responseSchema`) under `generationConfig`.
    #[must_use]
    pub fn with_structured_output(
        mut self,
        mime_type: impl Into<String>,
        schema: Option<Value>,
    ) -> Self {
        let cfg = self
            .generation_config
            .get_or_insert_with(GeminiGenerationConfig::default);
        cfg.response_mime_type = Some(mime_type.into());
        cfg.response_schema = schema;
        self
    }

    /// Extract tool contracts (`name -> JSON Schema`) for local `GeminiStream` validation.
    ///
    /// Declarations without an explicit `parameters` schema default to `{"type": "object"}`.
    #[must_use]
    pub fn tool_contracts(&self) -> BTreeMap<String, Value> {
        let mut contracts = BTreeMap::new();
        if let Some(tools) = &self.tools {
            for tool in tools {
                for decl in &tool.function_declarations {
                    let schema = decl
                        .parameters
                        .clone()
                        .unwrap_or_else(|| json!({"type": "object"}));
                    contracts.insert(decl.name.clone(), schema);
                }
            }
        }
        contracts
    }

    /// Validate bounds, explicit parts, and declared tool schemas prior to serialization.
    ///
    /// # Errors
    /// Returns [`StreamError::LimitExceeded`] when bounds are exceeded or
    /// [`StreamError::InvalidContract`] when required fields or schemas are invalid.
    pub fn validate(&self) -> Result<(), StreamError> {
        if self.contents.is_empty() {
            return Err(StreamError::InvalidContract);
        }
        if self.contents.len() > MAX_GEMINI_CONTENTS {
            return Err(StreamError::LimitExceeded);
        }
        if let Some(sys) = &self.system_instruction {
            if sys.parts.is_empty() {
                return Err(StreamError::InvalidContract);
            }
            if sys.parts.len() > MAX_GEMINI_PARTS_PER_CONTENT {
                return Err(StreamError::LimitExceeded);
            }
            for part in &sys.parts {
                validate_request_part(part)?;
            }
        }
        for content in &self.contents {
            if content.parts.is_empty() {
                return Err(StreamError::InvalidContract);
            }
            if content.parts.len() > MAX_GEMINI_PARTS_PER_CONTENT {
                return Err(StreamError::LimitExceeded);
            }
            for part in &content.parts {
                validate_request_part(part)?;
            }
        }
        let mut total_decls = 0_usize;
        if let Some(tools) = &self.tools {
            for tool in tools {
                total_decls = total_decls.saturating_add(tool.function_declarations.len());
                if total_decls > MAX_TOOLS {
                    return Err(StreamError::LimitExceeded);
                }
                for decl in &tool.function_declarations {
                    if decl.name.trim().is_empty() || decl.name.len() > 256 {
                        return Err(StreamError::InvalidContract);
                    }
                    if let Some(schema) = &decl.parameters {
                        let _ = jsonschema::validator_for(schema)
                            .map_err(|_| StreamError::InvalidContract)?;
                    }
                }
            }
        }
        if let Some(cfg) = &self.tool_config
            && let Some(allowed) = &cfg.function_calling_config.allowed_function_names
        {
            if allowed.len() > MAX_TOOLS {
                return Err(StreamError::LimitExceeded);
            }
            if allowed.iter().any(|name| name.trim().is_empty()) {
                return Err(StreamError::InvalidContract);
            }
        }
        if let Some(gen_cfg) = &self.generation_config
            && let Some(mime) = &gen_cfg.response_mime_type
            && mime.trim().is_empty()
        {
            return Err(StreamError::InvalidContract);
        }
        let encoded = serde_json::to_vec(self).map_err(|_| StreamError::InvalidContract)?;
        if encoded.len() > MAX_GEMINI_REQUEST_BYTES {
            return Err(StreamError::LimitExceeded);
        }
        Ok(())
    }

    /// Validate and serialize this request body to a canonical `serde_json::Value`.
    ///
    /// # Errors
    /// Propagates validation or serialization errors.
    pub fn to_json_value(&self) -> Result<Value, StreamError> {
        self.validate()?;
        serde_json::to_value(self).map_err(|_| StreamError::InvalidContract)
    }
}

fn validate_request_part(part: &GeminiPart) -> Result<(), StreamError> {
    match part {
        GeminiPart::Text {
            thought_signature, ..
        } => {
            if let Some(sig) = thought_signature
                && (sig.is_empty() || sig.len() > MAX_GEMINI_SIGNATURE_BYTES)
            {
                return Err(StreamError::InvalidContract);
            }
        }
        GeminiPart::InlineData(inline) => {
            if inline.mime_type.trim().is_empty() || inline.data.is_empty() {
                return Err(StreamError::InvalidContract);
            }
        }
        GeminiPart::Thought {
            text,
            thought_signature,
        } => {
            if text.is_none() && thought_signature.is_none() {
                return Err(StreamError::InvalidContract);
            }
            if let Some(sig) = thought_signature
                && (sig.is_empty() || sig.len() > MAX_GEMINI_SIGNATURE_BYTES)
            {
                return Err(StreamError::InvalidContract);
            }
        }
        GeminiPart::FunctionCall {
            call,
            thought_signature,
        } => {
            if call.name.trim().is_empty() || !call.args.is_object() {
                return Err(StreamError::InvalidContract);
            }
            if let Some(sig) = thought_signature
                && (sig.is_empty() || sig.len() > MAX_GEMINI_SIGNATURE_BYTES)
            {
                return Err(StreamError::InvalidContract);
            }
        }
        GeminiPart::FunctionResponse(resp) => {
            if resp.name.trim().is_empty() || !resp.response.is_object() {
                return Err(StreamError::InvalidContract);
            }
        }
    }
    Ok(())
}

/// Token usage reported by Gemini `usageMetadata`; absent counters remain `None` (never fabricated
/// as zero).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GeminiUsage {
    /// Prompt tokens (`promptTokenCount`).
    pub prompt_tokens: Option<u64>,
    /// Candidate output tokens (`candidatesTokenCount`).
    pub candidates_tokens: Option<u64>,
    /// Cached content tokens (`cachedContentTokenCount`).
    pub cached_content_tokens: Option<u64>,
    /// Thinking/reasoning tokens (`thoughtsTokenCount`).
    pub thoughts_tokens: Option<u64>,
    /// Total tokens (`totalTokenCount`).
    pub total_tokens: Option<u64>,
}

impl GeminiUsage {
    fn update(&mut self, wire: &WireUsageMetadata) -> Result<(), StreamError> {
        fn monotonic(old: &mut Option<u64>, new: Option<u64>) -> Result<(), StreamError> {
            if let Some(value) = new {
                if old.is_some_and(|prev| value < prev) {
                    return Err(StreamError::InvalidEvent);
                }
                *old = Some(value);
            }
            Ok(())
        }
        let mut next = self.clone();
        monotonic(&mut next.prompt_tokens, wire.prompt)?;
        monotonic(&mut next.candidates_tokens, wire.candidates)?;
        monotonic(&mut next.cached_content_tokens, wire.cached_content)?;
        monotonic(&mut next.thoughts_tokens, wire.thoughts)?;
        monotonic(&mut next.total_tokens, wire.total)?;
        *self = next;
        Ok(())
    }
}

/// Closed refusal reasons reported by Gemini candidates or `promptFeedback.blockReason`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GeminiRefusalReason {
    /// Candidate blocked by safety filters (`SAFETY`).
    Safety,
    /// Candidate blocked for recitation (`RECITATION`).
    Recitation,
    /// Candidate blocked for forbidden terms (`BLOCKLIST`).
    Blocklist,
    /// Candidate blocked for prohibited content (`PROHIBITED_CONTENT`).
    ProhibitedContent,
    /// Candidate blocked for sensitive personally identifiable information (`SPII`).
    Spii,
    /// Candidate blocked by image safety (`IMAGE_SAFETY`).
    ImageSafety,
    /// Prompt rejected before generation (`promptFeedback.blockReason`).
    PromptBlocked {
        /// Exact `blockReason` string reported by Gemini.
        block_reason: String,
    },
}

/// Explicit terminal outcome of a Gemini generation stream or non-streaming response.
#[derive(Debug, Clone, PartialEq)]
pub enum GeminiOutcome {
    /// Completed generation (`finishReason == "STOP"`) with validated tool proposals.
    Complete {
        /// Final assistant text in part order (excludes thought summaries).
        text: String,
        /// Schema-validated tool proposals (require separate broker authorization).
        tool_calls: Vec<ToolProposal>,
        /// Captured opaque `thoughtSignature` tokens for multi-tool turn replay.
        thought_signatures: Vec<GeminiThoughtSignature>,
        /// Observed cumulative usage metadata.
        usage: GeminiUsage,
        /// Reported `modelVersion`, if present.
        model_version: Option<String>,
    },
    /// Truncated generation (`finishReason == "MAX_TOKENS"`).
    Truncated {
        /// Partial assistant text emitted before truncation.
        text: String,
        /// Schema-validated tool proposals emitted before truncation.
        tool_calls: Vec<ToolProposal>,
        /// Captured opaque `thoughtSignature` tokens emitted before truncation.
        thought_signatures: Vec<GeminiThoughtSignature>,
        /// Observed cumulative usage metadata.
        usage: GeminiUsage,
        /// Reported `modelVersion`, if present.
        model_version: Option<String>,
    },
    /// Generation refused by candidate safety/policy filter or `promptFeedback.blockReason`.
    Refusal {
        /// Closed refusal classification.
        reason: GeminiRefusalReason,
        /// Observed usage metadata, if present.
        usage: GeminiUsage,
        /// Reported `modelVersion`, if present.
        model_version: Option<String>,
    },
    /// Model emitted `MALFORMED_FUNCTION_CALL` or tool arguments failed local JSON Schema check.
    InvalidSchema {
        /// Closed diagnostic detail (contains no secrets).
        detail: String,
        /// Observed usage metadata, if present.
        usage: GeminiUsage,
        /// Reported `modelVersion`, if present.
        model_version: Option<String>,
    },
}

/// Incremental delta observed while streaming a Gemini SSE response.
#[derive(Debug, Clone, PartialEq)]
pub enum GeminiStreamDelta {
    /// Assistant answer text fragment.
    Text(String),
    /// Model thought/reasoning text fragment (`thought: true`).
    Thought(String),
    /// Opaque `thoughtSignature` observed on a thought, text, or `functionCall` part.
    ThoughtSignature(GeminiThoughtSignature),
    /// Function call proposed by the model (validated before terminal release).
    FunctionCall(ToolProposal),
    /// Updated cumulative usage snapshot from `usageMetadata`.
    Usage(GeminiUsage),
}

fn empty_json_object() -> Value {
    Value::Object(serde_json::Map::new())
}

#[derive(Debug, Deserialize)]
struct WireUsageMetadata {
    #[serde(default, rename = "promptTokenCount")]
    prompt: Option<u64>,
    #[serde(default, rename = "candidatesTokenCount")]
    candidates: Option<u64>,
    #[serde(default, rename = "cachedContentTokenCount")]
    cached_content: Option<u64>,
    #[serde(default, rename = "thoughtsTokenCount")]
    thoughts: Option<u64>,
    #[serde(default, rename = "totalTokenCount")]
    total: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct WirePromptFeedback {
    #[serde(default, rename = "blockReason")]
    block_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WireFunctionCall {
    name: String,
    #[serde(default = "empty_json_object")]
    args: Value,
    #[serde(default)]
    id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WirePart {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thought: Option<bool>,
    #[serde(default, rename = "thoughtSignature")]
    thought_signature: Option<String>,
    #[serde(default, rename = "functionCall")]
    function_call: Option<WireFunctionCall>,
}

#[derive(Debug, Deserialize)]
struct WireContent {
    #[serde(default)]
    parts: Vec<WirePart>,
}

#[derive(Debug, Deserialize)]
struct WireCandidate {
    #[serde(default)]
    content: Option<WireContent>,
    #[serde(default, rename = "finishReason")]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WireGenerateContentResponse {
    #[serde(default)]
    candidates: Vec<WireCandidate>,
    #[serde(default, rename = "promptFeedback")]
    prompt_feedback: Option<WirePromptFeedback>,
    #[serde(default, rename = "usageMetadata")]
    usage_metadata: Option<WireUsageMetadata>,
    #[serde(default, rename = "modelVersion")]
    model_version: Option<String>,
    #[serde(default, rename = "responseId")]
    response_id: Option<String>,
}

fn compile_gemini_contracts(
    contracts: BTreeMap<String, Value>,
) -> Result<BTreeMap<String, jsonschema::Validator>, StreamError> {
    if contracts.len() > MAX_TOOLS {
        return Err(StreamError::LimitExceeded);
    }
    let mut schemas = BTreeMap::new();
    for (name, schema) in contracts {
        if name.trim().is_empty() || name.len() > 1024 {
            return Err(StreamError::InvalidContract);
        }
        let validator =
            jsonschema::validator_for(&schema).map_err(|_| StreamError::InvalidContract)?;
        schemas.insert(name, validator);
    }
    Ok(schemas)
}

fn is_valid_response_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= MAX_RESPONSE_ID_LEN && !id.chars().any(char::is_control)
}

/// Bounded SSE stream decoder for Google Gemini `:streamGenerateContent?alt=sse`.
#[derive(Debug)]
pub struct GeminiStream {
    decoder: SseDecoder,
    schemas: BTreeMap<String, jsonschema::Validator>,
    text: String,
    thoughts: String,
    tool_calls: Vec<ToolProposal>,
    thought_signatures: Vec<GeminiThoughtSignature>,
    schema_violation: Option<String>,
    usage: GeminiUsage,
    has_usage: bool,
    model_version: Option<String>,
    response_id: Option<String>,
    terminal: bool,
    pending: Option<GeminiOutcome>,
    failed: bool,
}

impl GeminiStream {
    /// Create a bounded Gemini SSE decoder with compiled JSON Schema tool contracts.
    ///
    /// # Errors
    /// Returns [`StreamError::LimitExceeded`] if more than 64 tool contracts are supplied,
    /// or [`StreamError::InvalidContract`] if any tool name or JSON Schema is invalid.
    pub fn new(contracts: BTreeMap<String, Value>) -> Result<Self, StreamError> {
        Ok(Self {
            decoder: SseDecoder::new(),
            schemas: compile_gemini_contracts(contracts)?,
            text: String::new(),
            thoughts: String::new(),
            tool_calls: Vec::new(),
            thought_signatures: Vec::new(),
            schema_violation: None,
            usage: GeminiUsage::default(),
            has_usage: false,
            model_version: None,
            response_id: None,
            terminal: false,
            pending: None,
            failed: false,
        })
    }

    /// Reported `modelVersion`, once observed and validated.
    #[must_use]
    pub fn reported_model(&self) -> Option<&str> {
        self.model_version.as_deref()
    }

    /// Reported `responseId`, once observed and validated.
    #[must_use]
    pub fn response_id(&self) -> Option<&str> {
        self.response_id.as_deref()
    }

    /// Last fully validated `usageMetadata` snapshot; absent counters stay `None`.
    #[must_use]
    pub fn observed_usage(&self) -> Option<GeminiUsage> {
        self.has_usage.then(|| self.usage.clone())
    }

    /// Accumulated thought summary text observed so far (distinct from final answer text).
    #[must_use]
    pub fn accumulated_thoughts(&self) -> &str {
        &self.thoughts
    }

    /// Captured opaque `thoughtSignature` tokens observed so far.
    #[must_use]
    pub fn thought_signatures(&self) -> &[GeminiThoughtSignature] {
        &self.thought_signatures
    }

    /// Whether nonempty assistant text has been observed on a non-failed stream.
    #[must_use]
    pub fn observed_content(&self) -> bool {
        !self.failed && !self.text.is_empty()
    }

    /// Feed one bounded byte chunk of an SSE stream and return incremental deltas.
    ///
    /// # Errors
    /// Invalid UTF-8, framing violations, unsupported finish reasons, contradictory events, or
    /// exceeded bounds poison the decoder permanently.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<GeminiStreamDelta>, StreamError> {
        if self.failed {
            return Err(StreamError::InvalidEvent);
        }
        let result = self.push_inner(bytes);
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    fn push_inner(&mut self, bytes: &[u8]) -> Result<Vec<GeminiStreamDelta>, StreamError> {
        if bytes.len() > MAX_CHUNK {
            return Err(StreamError::LimitExceeded);
        }
        let mut deltas = Vec::new();
        for segment in bytes.split_inclusive(|b| *b == b'\r' || *b == b'\n') {
            for raw in self.decoder.push(segment)? {
                if self.terminal {
                    return Err(StreamError::InvalidEvent);
                }
                let wire: WireGenerateContentResponse =
                    serde_json::from_str(&raw.data).map_err(|_| StreamError::InvalidEvent)?;
                self.apply_response(wire, &mut deltas)?;
            }
        }
        Ok(deltas)
    }

    fn apply_response(
        &mut self,
        wire: WireGenerateContentResponse,
        deltas: &mut Vec<GeminiStreamDelta>,
    ) -> Result<(), StreamError> {
        if let Some(version) = wire.model_version {
            if !is_valid_reported_model(&version) {
                return Err(StreamError::InvalidEvent);
            }
            self.model_version = Some(version);
        }
        if let Some(resp_id) = wire.response_id {
            if !is_valid_response_id(&resp_id) {
                return Err(StreamError::InvalidEvent);
            }
            self.response_id = Some(resp_id);
        }
        if let Some(usage_meta) = &wire.usage_metadata {
            self.usage.update(usage_meta)?;
            self.has_usage = true;
            deltas.push(GeminiStreamDelta::Usage(self.usage.clone()));
        }
        if let Some(feedback) = wire.prompt_feedback
            && let Some(block_reason) = feedback.block_reason
            && !block_reason.trim().is_empty()
            && block_reason != "BLOCK_REASON_UNSPECIFIED"
        {
            self.pending = Some(GeminiOutcome::Refusal {
                reason: GeminiRefusalReason::PromptBlocked { block_reason },
                usage: self.usage.clone(),
                model_version: self.model_version.clone(),
            });
            self.terminal = true;
            return Ok(());
        }
        if wire.candidates.len() > 1 {
            return Err(StreamError::InvalidEvent);
        }
        if let Some(candidate) = wire.candidates.into_iter().next() {
            if let Some(content) = candidate.content {
                for part in content.parts {
                    self.apply_part(part, deltas)?;
                }
            }
            if let Some(reason) = candidate.finish_reason
                && !reason.trim().is_empty()
                && reason != "FINISH_REASON_UNSPECIFIED"
            {
                let outcome = self.finalize_reason(&reason)?;
                self.pending = Some(outcome);
                self.terminal = true;
            }
        }
        Ok(())
    }

    fn apply_part(
        &mut self,
        part: WirePart,
        deltas: &mut Vec<GeminiStreamDelta>,
    ) -> Result<(), StreamError> {
        if let Some(call) = part.function_call {
            return self.apply_function_call(call, part.thought_signature, deltas);
        }

        let is_thought = part.thought == Some(true);
        if is_thought {
            if let Some(thought_text) = part.text {
                if self.thoughts.len().saturating_add(thought_text.len()) > MAX_EVENT {
                    return Err(StreamError::LimitExceeded);
                }
                self.thoughts.push_str(&thought_text);
                deltas.push(GeminiStreamDelta::Thought(thought_text));
            }
            if let Some(sig) = part.thought_signature {
                self.record_signature(None, sig, deltas)?;
            }
            return Ok(());
        }

        if let Some(text) = part.text {
            if self.text.len().saturating_add(text.len()) > MAX_EVENT {
                return Err(StreamError::LimitExceeded);
            }
            self.text.push_str(&text);
            deltas.push(GeminiStreamDelta::Text(text));
        }

        if let Some(sig) = part.thought_signature {
            self.record_signature(None, sig, deltas)?;
        }

        Ok(())
    }

    fn apply_function_call(
        &mut self,
        call: WireFunctionCall,
        thought_signature: Option<String>,
        deltas: &mut Vec<GeminiStreamDelta>,
    ) -> Result<(), StreamError> {
        if self.tool_calls.len() >= MAX_TOOLS {
            return Err(StreamError::LimitExceeded);
        }
        if call.name.trim().is_empty() || call.name.len() > 1024 {
            return Err(StreamError::InvalidEvent);
        }
        let serialized_args_len = serde_json::to_vec(&call.args)
            .map_err(|_| StreamError::InvalidEvent)?
            .len();
        if serialized_args_len > MAX_ARGUMENTS {
            return Err(StreamError::LimitExceeded);
        }

        let call_index = self.tool_calls.len();
        if let Some(sig) = thought_signature {
            self.record_signature(Some(call_index), sig, deltas)?;
        }

        if !call.args.is_object() {
            if self.schema_violation.is_none() {
                self.schema_violation = Some(format!(
                    "functionCall '{}' arguments must be a JSON object",
                    call.name
                ));
            }
        } else if let Some(validator) = self.schemas.get(&call.name) {
            if !validator.is_valid(&call.args) && self.schema_violation.is_none() {
                self.schema_violation = Some(format!(
                    "functionCall '{}' arguments failed JSON Schema validation",
                    call.name
                ));
            }
        } else if self.schema_violation.is_none() {
            self.schema_violation = Some(format!(
                "functionCall '{}' is not declared in tool contracts",
                call.name
            ));
        }

        let id = match call.id {
            Some(id) if !id.trim().is_empty() && id.len() <= 1024 => id,
            Some(_) => return Err(StreamError::InvalidEvent),
            None => format!("gemini_call_{call_index}"),
        };
        let proposal = ToolProposal {
            id,
            name: call.name,
            arguments: call.args,
        };
        deltas.push(GeminiStreamDelta::FunctionCall(proposal.clone()));
        self.tool_calls.push(proposal);
        Ok(())
    }

    fn record_signature(
        &mut self,
        tool_call_index: Option<usize>,
        signature: String,
        deltas: &mut Vec<GeminiStreamDelta>,
    ) -> Result<(), StreamError> {
        if signature.is_empty() {
            return Err(StreamError::InvalidEvent);
        }
        if self.thought_signatures.len() >= MAX_GEMINI_THOUGHT_SIGNATURES
            || signature.len() > MAX_GEMINI_SIGNATURE_BYTES
        {
            return Err(StreamError::LimitExceeded);
        }
        let entry = GeminiThoughtSignature {
            tool_call_index,
            signature,
        };
        deltas.push(GeminiStreamDelta::ThoughtSignature(entry.clone()));
        self.thought_signatures.push(entry);
        Ok(())
    }

    fn finalize_reason(&self, reason: &str) -> Result<GeminiOutcome, StreamError> {
        let usage = self.usage.clone();
        let model_version = self.model_version.clone();
        match reason {
            "STOP" => {
                if let Some(detail) = &self.schema_violation {
                    return Ok(GeminiOutcome::InvalidSchema {
                        detail: detail.clone(),
                        usage,
                        model_version,
                    });
                }
                Ok(GeminiOutcome::Complete {
                    text: self.text.clone(),
                    tool_calls: self.tool_calls.clone(),
                    thought_signatures: self.thought_signatures.clone(),
                    usage,
                    model_version,
                })
            }
            "MAX_TOKENS" => {
                if let Some(detail) = &self.schema_violation {
                    return Ok(GeminiOutcome::InvalidSchema {
                        detail: detail.clone(),
                        usage,
                        model_version,
                    });
                }
                Ok(GeminiOutcome::Truncated {
                    text: self.text.clone(),
                    tool_calls: self.tool_calls.clone(),
                    thought_signatures: self.thought_signatures.clone(),
                    usage,
                    model_version,
                })
            }
            "SAFETY" => Ok(GeminiOutcome::Refusal {
                reason: GeminiRefusalReason::Safety,
                usage,
                model_version,
            }),
            "RECITATION" => Ok(GeminiOutcome::Refusal {
                reason: GeminiRefusalReason::Recitation,
                usage,
                model_version,
            }),
            "BLOCKLIST" => Ok(GeminiOutcome::Refusal {
                reason: GeminiRefusalReason::Blocklist,
                usage,
                model_version,
            }),
            "PROHIBITED_CONTENT" => Ok(GeminiOutcome::Refusal {
                reason: GeminiRefusalReason::ProhibitedContent,
                usage,
                model_version,
            }),
            "SPII" => Ok(GeminiOutcome::Refusal {
                reason: GeminiRefusalReason::Spii,
                usage,
                model_version,
            }),
            "IMAGE_SAFETY" => Ok(GeminiOutcome::Refusal {
                reason: GeminiRefusalReason::ImageSafety,
                usage,
                model_version,
            }),
            "MALFORMED_FUNCTION_CALL" => Ok(GeminiOutcome::InvalidSchema {
                detail: "MALFORMED_FUNCTION_CALL".to_owned(),
                usage,
                model_version,
            }),
            _ => Err(StreamError::InvalidEvent),
        }
    }

    /// Declare real transport EOF and take the validated terminal outcome at most once.
    ///
    /// # Errors
    /// Returns [`StreamError::Interrupted`] if the stream ended without a terminal `finishReason`
    /// or `promptFeedback.blockReason` (never fabricated as [`GeminiOutcome::Complete`]), or
    /// [`StreamError::InvalidEvent`] if a prior error poisoned the stream.
    pub fn finish(&mut self) -> Result<Option<GeminiOutcome>, StreamError> {
        if self.failed {
            return Err(StreamError::InvalidEvent);
        }
        if let Err(error) = self.decoder.finish() {
            self.failed = true;
            return Err(error);
        }
        if !self.terminal {
            self.failed = true;
            return Err(StreamError::Interrupted);
        }
        Ok(self.pending.take())
    }
}

/// Decode a single non-streaming Gemini `:generateContent` JSON response body.
///
/// Reuses the exact same bounded part parsing, `thoughtSignature` capture, `usageMetadata`
/// extraction, refusal mapping, and local JSON Schema validation as [`GeminiStream`].
///
/// # Errors
/// Returns [`StreamError::LimitExceeded`] if `body` exceeds the 1 MiB event ceiling,
/// [`StreamError::InvalidEvent`] on malformed JSON or unsupported finish reason,
/// [`StreamError::Interrupted`] if no terminal `finishReason` / `promptFeedback.blockReason`
/// is present, or [`StreamError::InvalidContract`] if `contracts` are invalid.
pub fn decode_generate_content_response(
    body: &[u8],
    contracts: BTreeMap<String, Value>,
) -> Result<(GeminiOutcome, Option<String>, Option<String>), StreamError> {
    if body.len() > MAX_EVENT {
        return Err(StreamError::LimitExceeded);
    }
    let text = std::str::from_utf8(body).map_err(|_| StreamError::InvalidEvent)?;
    let wire: WireGenerateContentResponse =
        serde_json::from_str(text).map_err(|_| StreamError::InvalidEvent)?;
    let mut stream = GeminiStream::new(contracts)?;
    let mut deltas = Vec::new();
    stream.apply_response(wire, &mut deltas)?;
    let reported_model = stream.reported_model().map(str::to_owned);
    let response_id = stream.response_id().map(str::to_owned);
    let outcome = stream.finish()?.ok_or(StreamError::Interrupted)?;
    Ok((outcome, reported_model, response_id))
}
