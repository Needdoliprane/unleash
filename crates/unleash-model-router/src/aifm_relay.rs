// SPDX-License-Identifier: Apache-2.0
//! Standalone-safe `aifm_c14_relay` backend for Worker Zero-Secret LLM relay (`ADR-25` Lot 1).
//!
//! Single canonical Rust source of truth for `POST /internal/v1/worker-missions/llm-relay`
//! aligned 1:1 with `ovpt-aifm/infra/orchestration/worker-missions-v2.openapi.yaml`
//! (`aifm.worker.llm-relay.request.v2` / `aifm.worker.llm-relay.response.v2`).
//!
//! This module lives in `unleash-model-router` and depends ONLY on standard HTTP/TLS crates plus
//! `unleash-domain` / `unleash-platform` / `unleash-protocol` — never on `unleash-aifm-bootstrap`.
//! Callers in opt-in worker mode inject `AifmRelayTokenProvider` so a fresh projected bearer
//! token is reread on every `POST /internal/v1/worker-missions/llm-relay`.

#![forbid(unsafe_code)]

use std::fmt::{self, Write as _};
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{
    ACCEPT, AUTHORIZATION, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderValue,
    RETRY_AFTER,
};
use reqwest::{Certificate, Client, Identity, StatusCode, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use unleash_domain::{DataLocality, ModelPolicy};
use unleash_platform::redact_url_for_audit;
use unleash_protocol::from_json_str_strict;
use uuid::Uuid;
use zeroize::Zeroizing;

/// Canonical schema identifier for `POST /internal/v1/worker-missions/llm-relay` requests.
pub const SCHEMA_LLM_RELAY_REQUEST_V2: &str = "aifm.worker.llm-relay.request.v2";

/// Canonical schema identifier for `POST /internal/v1/worker-missions/llm-relay` responses.
pub const SCHEMA_LLM_RELAY_RESPONSE_V2: &str = "aifm.worker.llm-relay.response.v2";

/// HTTP path appended to the AIFM base URL for C14 LLM relay requests.
pub const LLM_RELAY_PATH: &str = "/internal/v1/worker-missions/llm-relay";

/// Mandatory v2 request/response correlation UUID header.
pub const HEADER_CORRELATION_ID: &str = "X-Correlation-Id";

/// Mandatory v2 idempotency key header (`^[!-~]{1,128}$`).
pub const HEADER_IDEMPOTENCY_KEY: &str = "Idempotency-Key";

/// Mandatory v2 request digest header (`^sha256:[0-9a-f]{64}$`).
pub const HEADER_REQUEST_DIGEST: &str = "X-Request-Digest";

/// Versioned request digest mode header (`raw-bytes-v1` per arbitrage A14 = B / `AUD-X-010`).
pub const HEADER_REQUEST_DIGEST_MODE: &str = "X-Request-Digest-Mode";

/// Canonical value of [`HEADER_REQUEST_DIGEST_MODE`] hashing the exact transmitted body bytes.
pub const REQUEST_DIGEST_MODE_RAW_BYTES_V1: &str = "raw-bytes-v1";

/// Mandatory v2 receipt SHA-256 header emitted on all 2xx responses (`^sha256:[0-9a-f]{64}$`).
pub const HEADER_RECEIPT_SHA256: &str = "X-AIFM-Receipt-SHA256";

/// Canonical OVPT data workspace scope header (`ovpt.workspaces.v1`, Mandat 55).
pub const HEADER_OVPT_WORKSPACE_ID: &str = "X-OVPT-Workspace-Id";

/// Default TCP/TLS connect timeout for relay calls.
pub const DEFAULT_RELAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// Default end-to-end request timeout for relay calls.
pub const DEFAULT_RELAY_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum size in bytes of an outbound serialized JSON request body (256 KiB).
pub const MAX_RELAY_REQUEST_BYTES: usize = 256 * 1024;

/// Maximum size in bytes of an inbound JSON response body (1 MiB).
pub const MAX_RELAY_RESPONSE_BYTES: usize = 1024 * 1024;

/// Maximum size in bytes of a structured non-200 error body (16 KiB).
const MAX_RELAY_ERROR_BYTES: usize = 16 * 1024;

/// `OpenAPI` character ceiling. The C12/C14 byte limit depends on the capability.
pub const MAX_RELAY_PROMPT_CHARS: usize = 32_768;

/// Maximum number of documents for `rerank` capability (`1..=32`).
pub const MAX_RELAY_DOCUMENTS: usize = 32;

/// Maximum document length in Unicode characters for `rerank` (`1..=4096`).
pub const MAX_RELAY_DOCUMENT_CHARS: usize = 4_096;

/// Maximum allowed `max_output_tokens` ceiling (`1..=8192`).
pub const MAX_RELAY_OUTPUT_TOKENS: u32 = 8_192;

/// Maximum output text length in Unicode characters (`<= 65536`).
pub const MAX_RELAY_OUTPUT_TEXT_CHARS: usize = 65_536;

/// Maximum embedding vector length (`1..=4096`).
pub const MAX_RELAY_EMBEDDING_DIMS: usize = 4_096;

/// Maximum rerank score vector length (`1..=32`).
pub const MAX_RELAY_SCORES: usize = 32;

const MAX_ERROR_CODE_LEN: usize = 64;
const MAX_ERROR_MESSAGE_LEN: usize = 512;

/// Closed inference capability requested through `POST /internal/v1/worker-missions/llm-relay`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmRelayCapability {
    /// Text generation (`max_output_tokens` required, returns `output_text`).
    Generate,
    /// Vector embedding generation (returns `embedding` + `embedding_space_id`).
    Embed,
    /// Document reranking (`documents` required, returns `scores`).
    Rerank,
    /// Evaluation / judgement generation (`max_output_tokens` required, returns `output_text`).
    JudgeJev,
}

/// Closed egress class reported by `AIFM C14` on `/llm-relay` responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmRelayEgressClass {
    /// Strictly local execution inside the customer/tenant boundary.
    Local,
    /// Customer-managed BYOM endpoint.
    ClientByom,
    /// External cloud provider relayed by `C14`.
    ExternalCloud,
}

/// Closed token accounting status returned by `C11`/`C14`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LlmRelayAccountingStatus {
    /// Exact `input_tokens` and `output_tokens` observed and required.
    Observed,
    /// Metering unavailable (`input_tokens` and `output_tokens` must be omitted).
    Unknown,
}

/// Closed request DTO sent to `POST /internal/v1/worker-missions/llm-relay`.
///
/// Aligns 1:1 with `LlmRelayRequest` in `worker-missions-v2.openapi.yaml`
/// (`Idempotency-Key`, `X-Correlation-Id`, and `X-Request-Digest` are carried in HTTP headers).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AifmLlmRelayRequest {
    /// Contract schema identifier (`aifm.worker.llm-relay.request.v2`).
    pub schema_version: String,
    /// Canonical lowercase UUID of the assigned AIFM mission.
    pub mission_id: String,
    /// Canonical lowercase UUID of the assigned AIFM attempt.
    pub attempt_id: String,
    /// Logical step identifier (`^[a-z0-9][a-z0-9._-]{0,63}$`).
    pub step_id: String,
    /// Closed inference capability (`generate`, `embed`, `rerank`, `judge_jev`).
    pub capability: LlmRelayCapability,
    /// Prompt text subject to per-capability UTF-8 byte limits, redacted from `Debug`.
    pub prompt: String,
    /// Documents (up to 8 for `embed`, 32 for `rerank`, 4096 UTF-8 bytes each).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub documents: Option<Vec<String>>,
    /// Maximum generation output tokens (`1..=8192`; required for `generate` and `judge_jev`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    /// Optional C14 provider selector (`^[a-z0-9][a-z0-9._-]{0,63}$`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    /// Optional canonical non-nil OVPT data workspace UUID (`ovpt.workspaces.v1`, Mandat 55).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    /// Must be `true` to allow remote C14 relay dispatch; `false` forces local-only refusal.
    pub allow_external: bool,
}

impl fmt::Debug for AifmLlmRelayRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AifmLlmRelayRequest")
            .field("schema_version", &self.schema_version)
            .field("mission_id", &self.mission_id)
            .field("attempt_id", &self.attempt_id)
            .field("step_id", &self.step_id)
            .field("capability", &self.capability)
            .field("prompt", &"[REDACTED]")
            .field("prompt_len", &self.prompt.len())
            .field("documents_count", &self.documents.as_ref().map(Vec::len))
            .field("max_output_tokens", &self.max_output_tokens)
            .field("provider_id", &self.provider_id)
            .field("workspace_id", &self.workspace_id)
            .field("allow_external", &self.allow_external)
            .finish()
    }
}

impl AifmLlmRelayRequest {
    /// Construct and validate a closed `/llm-relay` request.
    ///
    /// # Errors
    /// Returns [`AifmRelayError::InvalidRequest`] if any field or conditional constraint fails.
    #[expect(
        clippy::too_many_arguments,
        reason = "Closed OpenAPI LlmRelayRequest constructor with 9 domain parameters"
    )]
    pub fn new(
        mission_id: Uuid,
        attempt_id: Uuid,
        step_id: String,
        capability: LlmRelayCapability,
        prompt: String,
        documents: Option<Vec<String>>,
        max_output_tokens: Option<u32>,
        provider_id: Option<String>,
        allow_external: bool,
    ) -> Result<Self, AifmRelayError> {
        let req = Self {
            schema_version: String::from(SCHEMA_LLM_RELAY_REQUEST_V2),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            step_id,
            capability,
            prompt,
            documents,
            max_output_tokens,
            provider_id,
            workspace_id: None,
            allow_external,
        };
        req.validate()?;
        Ok(req)
    }

    /// Attach a canonical non-nil OVPT data workspace UUID to this relay request (`ovpt.workspaces.v1`).
    ///
    /// # Errors
    /// Returns [`AifmRelayError::InvalidRequest`] if `workspace_id` is nil.
    pub fn with_workspace_id(mut self, workspace_id: Uuid) -> Result<Self, AifmRelayError> {
        if workspace_id.is_nil() {
            return Err(AifmRelayError::InvalidRequest {
                reason: String::from("workspace_id must be a non-nil canonical UUID"),
            });
        }
        self.workspace_id = Some(workspace_id.hyphenated().to_string());
        self.validate()?;
        Ok(self)
    }

    /// Construct and validate a `generate` request targeting `POST /llm-relay`.
    ///
    /// # Errors
    /// Returns [`AifmRelayError::InvalidRequest`] if any field violates schema bounds.
    pub fn generate(
        mission_id: Uuid,
        attempt_id: Uuid,
        step_id: String,
        prompt: String,
        max_output_tokens: u32,
        provider_id: Option<String>,
        allow_external: bool,
    ) -> Result<Self, AifmRelayError> {
        Self::new(
            mission_id,
            attempt_id,
            step_id,
            LlmRelayCapability::Generate,
            prompt,
            None,
            Some(max_output_tokens),
            provider_id,
            allow_external,
        )
    }

    /// Validate closed schema version, identifiers, conditional fields, and 256 KiB ceiling.
    ///
    /// # Errors
    /// Returns [`AifmRelayError::InvalidRequest`] if any required field or bound is invalid.
    pub fn validate(&self) -> Result<(), AifmRelayError> {
        if self.schema_version != SCHEMA_LLM_RELAY_REQUEST_V2 {
            return Err(AifmRelayError::InvalidRequest {
                reason: String::from("unexpected schema_version on AifmLlmRelayRequest"),
            });
        }
        if !is_canonical_lowercase_uuid(&self.mission_id) {
            return Err(AifmRelayError::InvalidRequest {
                reason: String::from("mission_id must be a canonical lowercase UUID"),
            });
        }
        if !is_canonical_lowercase_uuid(&self.attempt_id) {
            return Err(AifmRelayError::InvalidRequest {
                reason: String::from("attempt_id must be a canonical lowercase UUID"),
            });
        }
        if !is_valid_step_or_provider_id(&self.step_id) {
            return Err(AifmRelayError::InvalidRequest {
                reason: String::from("step_id must match ^[a-z0-9][a-z0-9._-]{0,63}$"),
            });
        }
        // C12 checks UTF-8 bytes. C14 embeds the prompt only when no texts were supplied.
        let max_prompt_bytes = match self.capability {
            LlmRelayCapability::Generate => 16_384,
            LlmRelayCapability::JudgeJev => 4_096,
            LlmRelayCapability::Rerank => 2_048,
            LlmRelayCapability::Embed if self.documents.is_none() => 4_096,
            LlmRelayCapability::Embed => 32_768,
        };
        if self.prompt.is_empty() || self.prompt.len() > max_prompt_bytes {
            return Err(AifmRelayError::InvalidRequest {
                reason: format!("prompt must contain 1..={max_prompt_bytes} UTF-8 bytes"),
            });
        }
        if let Some(ref provider) = self.provider_id
            && !is_valid_step_or_provider_id(provider)
        {
            return Err(AifmRelayError::InvalidRequest {
                reason: String::from("provider_id must match ^[a-z0-9][a-z0-9._-]{0,63}$"),
            });
        }
        if let Some(ref workspace_id) = self.workspace_id
            && !is_canonical_non_nil_uuid(workspace_id)
        {
            return Err(AifmRelayError::InvalidRequest {
                reason: String::from("workspace_id must be a canonical lowercase non-nil UUID"),
            });
        }
        match self.max_output_tokens {
            Some(tokens) if tokens == 0 || tokens > MAX_RELAY_OUTPUT_TOKENS => {
                return Err(AifmRelayError::InvalidRequest {
                    reason: String::from("max_output_tokens outside 1..=8192"),
                });
            }
            None if matches!(
                self.capability,
                LlmRelayCapability::Generate | LlmRelayCapability::JudgeJev
            ) =>
            {
                return Err(AifmRelayError::InvalidRequest {
                    reason: String::from(
                        "max_output_tokens is required for generate and judge_jev capabilities",
                    ),
                });
            }
            _ => {}
        }
        self.validate_documents()?;

        let canonical = canonical_utf8_json_bytes_for(self)?;
        if canonical.len() > MAX_RELAY_REQUEST_BYTES {
            return Err(AifmRelayError::InvalidRequest {
                reason: String::from("serialized relay request exceeds 256 KiB"),
            });
        }
        Ok(())
    }

    fn validate_documents(&self) -> Result<(), AifmRelayError> {
        match &self.documents {
            Some(docs) => {
                let max_docs = if self.capability == LlmRelayCapability::Embed {
                    8
                } else {
                    MAX_RELAY_DOCUMENTS
                };
                if docs.is_empty() || docs.len() > max_docs {
                    return Err(AifmRelayError::InvalidRequest {
                        reason: format!("documents count outside 1..={max_docs}"),
                    });
                }
                for doc in docs {
                    let too_long = match self.capability {
                        LlmRelayCapability::Embed | LlmRelayCapability::Rerank => doc.len() > 4_096,
                        _ => doc.chars().count() > MAX_RELAY_DOCUMENT_CHARS,
                    };
                    if doc.is_empty() || too_long {
                        return Err(AifmRelayError::InvalidRequest {
                            reason: String::from("document empty or over capability limit"),
                        });
                    }
                }
                Ok(())
            }
            None if self.capability == LlmRelayCapability::Rerank => {
                Err(AifmRelayError::InvalidRequest {
                    reason: String::from("documents is required for rerank capability"),
                })
            }
            None => Ok(()),
        }
    }
}

/// Closed response DTO returned by `POST /internal/v1/worker-missions/llm-relay`.
///
/// Aligns 1:1 with `LlmRelayResponse` in `worker-missions-v2.openapi.yaml`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AifmLlmRelayResponse {
    /// Contract schema identifier (`aifm.worker.llm-relay.response.v2`).
    pub schema_version: String,
    /// Canonical lowercase correlation UUID echoed by C12.
    pub correlation_id: String,
    /// Correlated mission UUID matching the request.
    pub mission_id: String,
    /// Correlated attempt UUID matching the request.
    pub attempt_id: String,
    /// Correlated step identifier matching the request.
    pub step_id: String,
    /// Correlated inference capability matching the request.
    pub capability: LlmRelayCapability,
    /// Provider identifier executed by C14 (`^[a-z0-9][a-z0-9._-]{0,63}$`).
    pub provider_id: String,
    /// Effective egress classification (`local`, `client_byom`, `external_cloud`).
    pub egress_class: LlmRelayEgressClass,
    /// Token accounting status (`OBSERVED` or `UNKNOWN`).
    pub accounting_status: LlmRelayAccountingStatus,
    /// Input tokens metered by C14 (required iff `OBSERVED`, forbidden iff `UNKNOWN`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    /// Output tokens metered by C14 (required iff `OBSERVED`, forbidden iff `UNKNOWN`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    /// Durable C11 usage receipt UUID.
    pub receipt_id: String,
    /// Generated output text for `generate`/`judge_jev` (redacted from `Debug`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_text: Option<String>,
    /// Embedding vector for `embed` (redacted from `Debug`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding: Option<Vec<f64>>,
    /// Embedding vector space identifier for `embed` (`^[a-z0-9][a-z0-9._:-]{0,127}$`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_space_id: Option<String>,
    /// Rerank relevance scores for `rerank`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scores: Option<Vec<f64>>,
}

impl fmt::Debug for AifmLlmRelayResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AifmLlmRelayResponse")
            .field("schema_version", &self.schema_version)
            .field("correlation_id", &self.correlation_id)
            .field("mission_id", &self.mission_id)
            .field("attempt_id", &self.attempt_id)
            .field("step_id", &self.step_id)
            .field("capability", &self.capability)
            .field("provider_id", &self.provider_id)
            .field("egress_class", &self.egress_class)
            .field("accounting_status", &self.accounting_status)
            .field("input_tokens", &self.input_tokens)
            .field("output_tokens", &self.output_tokens)
            .field("receipt_id", &self.receipt_id)
            .field(
                "output_text",
                &self.output_text.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "output_text_len",
                &self.output_text.as_ref().map(String::len),
            )
            .field("embedding_len", &self.embedding.as_ref().map(Vec::len))
            .field("embedding_space_id", &self.embedding_space_id)
            .field("scores_len", &self.scores.as_ref().map(Vec::len))
            .finish()
    }
}

impl AifmLlmRelayResponse {
    /// Validate closed schema bounds and conditional fields independently of a request.
    ///
    /// # Errors
    /// Returns [`AifmRelayError::MalformedResponse`] if any contract invariant is violated.
    pub fn validate(&self) -> Result<(), AifmRelayError> {
        if self.schema_version != SCHEMA_LLM_RELAY_RESPONSE_V2 {
            return Err(AifmRelayError::MalformedResponse {
                reason: String::from("unexpected response schema_version"),
            });
        }
        if !is_canonical_non_nil_uuid(&self.correlation_id)
            || !is_canonical_lowercase_uuid(&self.mission_id)
            || !is_canonical_lowercase_uuid(&self.attempt_id)
            || !is_canonical_lowercase_uuid(&self.receipt_id)
        {
            return Err(AifmRelayError::MalformedResponse {
                reason: String::from(
                    "correlation_id must be a non-nil canonical lowercase UUID and mission_id, attempt_id, and receipt_id must be canonical lowercase UUIDs",
                ),
            });
        }
        if !is_valid_step_or_provider_id(&self.step_id)
            || !is_valid_step_or_provider_id(&self.provider_id)
        {
            return Err(AifmRelayError::MalformedResponse {
                reason: String::from("invalid step_id or provider_id in relay response"),
            });
        }
        match self.accounting_status {
            LlmRelayAccountingStatus::Observed => {
                if self.input_tokens.is_none() || self.output_tokens.is_none() {
                    return Err(AifmRelayError::MalformedResponse {
                        reason: String::from(
                            "OBSERVED accounting_status requires input_tokens and output_tokens",
                        ),
                    });
                }
            }
            LlmRelayAccountingStatus::Unknown => {
                if self.input_tokens.is_some() || self.output_tokens.is_some() {
                    return Err(AifmRelayError::MalformedResponse {
                        reason: String::from(
                            "UNKNOWN accounting_status forbids input_tokens and output_tokens",
                        ),
                    });
                }
            }
        }
        match self.capability {
            LlmRelayCapability::Generate | LlmRelayCapability::JudgeJev => {
                let Some(ref text) = self.output_text else {
                    return Err(AifmRelayError::MalformedResponse {
                        reason: String::from(
                            "output_text is required for generate and judge_jev responses",
                        ),
                    });
                };
                if text.chars().count() > MAX_RELAY_OUTPUT_TEXT_CHARS {
                    return Err(AifmRelayError::MalformedResponse {
                        reason: String::from("output_text exceeds 65536 character limit"),
                    });
                }
            }
            LlmRelayCapability::Embed => {
                let Some(ref emb) = self.embedding else {
                    return Err(AifmRelayError::MalformedResponse {
                        reason: String::from("embedding is required for embed responses"),
                    });
                };
                if emb.is_empty()
                    || emb.len() > MAX_RELAY_EMBEDDING_DIMS
                    || !emb.iter().all(|v| v.is_finite())
                {
                    return Err(AifmRelayError::MalformedResponse {
                        reason: String::from("embedding must contain 1..=4096 finite numbers"),
                    });
                }
                let Some(ref space_id) = self.embedding_space_id else {
                    return Err(AifmRelayError::MalformedResponse {
                        reason: String::from("embedding_space_id is required for embed responses"),
                    });
                };
                if !is_valid_embedding_space_id(space_id) {
                    return Err(AifmRelayError::MalformedResponse {
                        reason: String::from("embedding_space_id violates schema pattern"),
                    });
                }
            }
            LlmRelayCapability::Rerank => {
                let Some(ref scores) = self.scores else {
                    return Err(AifmRelayError::MalformedResponse {
                        reason: String::from("scores is required for rerank responses"),
                    });
                };
                if scores.is_empty()
                    || scores.len() > MAX_RELAY_SCORES
                    || !scores.iter().all(|v| v.is_finite())
                {
                    return Err(AifmRelayError::MalformedResponse {
                        reason: String::from("scores must contain 1..=32 finite numbers"),
                    });
                }
            }
        }
        Ok(())
    }

    /// Validate response contract and domain bindings against the sent request & correlation UUID.
    ///
    /// On cross-process idempotent replays (`_lookup_idempotency` in AIFM C12), C12 returns the
    /// cached original JSON body verbatim (preserving the original non-nil canonical
    /// `correlation_id`) while echoing the current request's `X-Correlation-Id` in the HTTP
    /// response header (strictly verified by `validate_v2_response_headers`). Therefore a valid
    /// non-nil canonical cached `self.correlation_id` is accepted while all domain bindings
    /// (`mission_id`, `attempt_id`, `step_id`, `capability`, `egress_class`) remain strictly enforced.
    ///
    /// # Errors
    /// Returns [`AifmRelayError::MalformedResponse`] on any schema or domain correlation mismatch.
    pub fn validate_against_request(
        &self,
        req: &AifmLlmRelayRequest,
        expected_correlation_id: &str,
    ) -> Result<(), AifmRelayError> {
        self.validate()?;
        if !is_canonical_non_nil_uuid(expected_correlation_id) {
            return Err(AifmRelayError::MalformedResponse {
                reason: String::from("expected_correlation_id must be a non-nil canonical UUID"),
            });
        }
        if self.mission_id != req.mission_id
            || self.attempt_id != req.attempt_id
            || self.step_id != req.step_id
            || self.capability != req.capability
        {
            return Err(AifmRelayError::MalformedResponse {
                reason: String::from("relay response correlation fields mismatch request"),
            });
        }
        if !req.allow_external && self.egress_class == LlmRelayEgressClass::ExternalCloud {
            return Err(AifmRelayError::MalformedResponse {
                reason: String::from("external_cloud egress returned despite allow_external=false"),
            });
        }
        Ok(())
    }
}

/// Closed `ErrorResponse` DTO returned by all 9 `worker-missions.v2` routes on non-2xx statuses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AifmV2ErrorResponse {
    /// Closed error code (`1..=64`).
    pub code: String,
    /// Human-readable error message without secret material (`1..=512`).
    pub message: String,
    /// Canonical lowercase correlation UUID.
    pub correlation_id: String,
    /// Explicit server-side retryability indicator.
    pub retryable: bool,
}

impl AifmV2ErrorResponse {
    /// Strictly decode and validate a closed v2 `ErrorResponse` JSON payload.
    ///
    /// # Errors
    /// Returns [`AifmRelayError::MalformedResponse`] if the payload violates `ErrorResponse`.
    pub fn decode_strict(raw: &str) -> Result<Self, AifmRelayError> {
        let env: Self =
            from_json_str_strict(raw).map_err(|_| AifmRelayError::MalformedResponse {
                reason: String::from("v2 ErrorResponse JSON failed strict schema decoding"),
            })?;
        if !is_valid_v2_error_code(&env.code)
            || env.message.is_empty()
            || env.message.chars().count() > MAX_ERROR_MESSAGE_LEN
            || !is_canonical_lowercase_uuid(&env.correlation_id)
        {
            return Err(AifmRelayError::MalformedResponse {
                reason: String::from("v2 ErrorResponse field bounds violated"),
            });
        }
        Ok(env)
    }
}

/// Provider trait injected by opt-in callers (e.g. reading projected pod token file) so
/// `unleash-model-router` stays completely decoupled from `unleash-aifm-bootstrap`.
pub trait AifmRelayTokenProvider: Send + Sync {
    /// Reread a fresh bearer token immediately before dispatching a relay `POST`.
    ///
    /// # Errors
    /// Returns [`AifmRelayError::TokenUnavailable`] if the token cannot be read or is empty.
    fn read_bearer_token(&self) -> Result<Zeroizing<String>, AifmRelayError>;
}

/// Validated mTLS transport configuration for [`AifmC14RelayTransport`].
///
/// Contains strictly mTLS peer verification and client identity material — never LLM API keys
/// or OAuth credentials. Private keys are zeroized on drop and redacted from `Debug`/`Display`.
#[derive(Clone)]
pub struct AifmC14RelayConfig {
    base_url: String,
    ca_pem: Vec<u8>,
    client_identity_pem: Zeroizing<Vec<u8>>,
    connect_timeout: Duration,
    request_timeout: Duration,
    max_response_bytes: usize,
    locked_workspace_id: Option<Uuid>,
    allow_public_workspace_read: bool,
    public_workspace_id: Option<Uuid>,
}

impl fmt::Debug for AifmC14RelayConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AifmC14RelayConfig")
            .field("base_url", &redact_url_for_audit(&self.base_url))
            .field("has_ca_pem", &(!self.ca_pem.is_empty()))
            .field(
                "client_identity_pem",
                if self.client_identity_pem.is_empty() {
                    &"<empty>"
                } else {
                    &"[REDACTED]"
                },
            )
            .field("connect_timeout", &self.connect_timeout)
            .field("request_timeout", &self.request_timeout)
            .field("max_response_bytes", &self.max_response_bytes)
            .field("locked_workspace_id", &self.locked_workspace_id)
            .field(
                "allow_public_workspace_read",
                &self.allow_public_workspace_read,
            )
            .field("public_workspace_id", &self.public_workspace_id)
            .finish()
    }
}

impl fmt::Display for AifmC14RelayConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "AifmC14RelayConfig(base_url={}, client_identity=[REDACTED], connect_timeout_ms={}, request_timeout_ms={}, max_response_bytes={})",
            redact_url_for_audit(&self.base_url),
            self.connect_timeout.as_millis(),
            self.request_timeout.as_millis(),
            self.max_response_bytes,
        )
    }
}

impl AifmC14RelayConfig {
    /// Create a new mTLS configuration targeting `base_url` with pinned `ca_pem` and `client_identity_pem`.
    #[must_use]
    pub fn new(
        base_url: impl Into<String>,
        ca_pem: Vec<u8>,
        client_identity_pem: Zeroizing<Vec<u8>>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            ca_pem,
            client_identity_pem,
            connect_timeout: DEFAULT_RELAY_CONNECT_TIMEOUT,
            request_timeout: DEFAULT_RELAY_REQUEST_TIMEOUT,
            max_response_bytes: MAX_RELAY_RESPONSE_BYTES,
            locked_workspace_id: None,
            allow_public_workspace_read: false,
            public_workspace_id: None,
        }
    }

    /// Lock this C14 relay transport to a single OVPT data workspace (`ovpt.workspaces.v1`).
    ///
    /// Any request attempting to target a different workspace (outside `public_workspace_id` when
    /// `allow_public_workspace_read` is `true`) is rejected locally before any network I/O.
    #[must_use]
    pub const fn with_locked_workspace_scope(
        mut self,
        workspace_id: Uuid,
        allow_public_workspace_read: bool,
        public_workspace_id: Option<Uuid>,
    ) -> Self {
        self.locked_workspace_id = Some(workspace_id);
        self.allow_public_workspace_read = allow_public_workspace_read;
        self.public_workspace_id = public_workspace_id;
        self
    }

    /// Override the TCP/TLS connect timeout.
    #[must_use]
    pub const fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// Override the end-to-end request timeout.
    #[must_use]
    pub const fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Override the maximum response body size in bytes.
    #[must_use]
    pub const fn with_max_response_bytes(mut self, max_bytes: usize) -> Self {
        self.max_response_bytes = max_bytes;
        self
    }

    /// Validate URL scheme, TLS material, and timeout bounds before building a client.
    ///
    /// # Errors
    /// Returns [`AifmRelayError::InvalidConfig`] if any field violates transport constraints.
    pub fn validate(&self) -> Result<(Url, Vec<Certificate>, Identity), AifmRelayError> {
        let endpoint = validate_relay_base_url(&self.base_url)?;
        if self.connect_timeout.is_zero() || self.request_timeout.is_zero() {
            return Err(AifmRelayError::InvalidConfig {
                reason: String::from("relay timeouts must be positive"),
            });
        }
        if self.connect_timeout > self.request_timeout {
            return Err(AifmRelayError::InvalidConfig {
                reason: String::from("connect_timeout must not exceed request_timeout"),
            });
        }
        if self.max_response_bytes == 0 || self.max_response_bytes > MAX_RELAY_RESPONSE_BYTES {
            return Err(AifmRelayError::InvalidConfig {
                reason: String::from("max_response_bytes outside 1..=1MiB"),
            });
        }
        if self.ca_pem.is_empty() {
            return Err(AifmRelayError::InvalidConfig {
                reason: String::from("pinned server CA PEM cannot be empty"),
            });
        }
        let ca_certs = Certificate::from_pem_bundle(&self.ca_pem).map_err(|_| {
            AifmRelayError::InvalidConfig {
                reason: String::from("invalid server CA PEM bundle"),
            }
        })?;
        if ca_certs.is_empty() {
            return Err(AifmRelayError::InvalidConfig {
                reason: String::from("server CA PEM bundle contained no certificates"),
            });
        }
        if self.client_identity_pem.is_empty() {
            return Err(AifmRelayError::InvalidConfig {
                reason: String::from("mTLS client identity PEM cannot be empty"),
            });
        }
        if let Some(ws_id) = self.locked_workspace_id
            && ws_id.is_nil()
        {
            return Err(AifmRelayError::InvalidConfig {
                reason: String::from("locked_workspace_id cannot be a nil UUID"),
            });
        }
        if let Some(pub_id) = self.public_workspace_id
            && pub_id.is_nil()
        {
            return Err(AifmRelayError::InvalidConfig {
                reason: String::from("public_workspace_id cannot be a nil UUID"),
            });
        }
        let identity = Identity::from_pem(&self.client_identity_pem).map_err(|_| {
            AifmRelayError::InvalidConfig {
                reason: String::from("invalid mTLS client identity PEM"),
            }
        })?;
        Ok((endpoint, ca_certs, identity))
    }
}

/// Closed, non-leaking errors emitted by [`AifmC14RelayTransport`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AifmRelayError {
    /// Relay configuration or TLS material is invalid.
    #[error("invalid AIFM C14 relay config: {reason}")]
    InvalidConfig {
        /// Human-readable static reason without secrets.
        reason: String,
    },
    /// Outbound relay request failed schema, header, or size validation prior to network I/O.
    #[error("invalid AIFM C14 relay request: {reason}")]
    InvalidRequest {
        /// Human-readable static reason without prompt text.
        reason: String,
    },
    /// Caller's `ModelPolicy::Forbidden` blocked inference before token read or network I/O.
    #[error("model inference forbidden by ModelPolicy::Forbidden")]
    PolicyForbidden,
    /// `DataLocality::LocalOnly` or `allow_external=false` blocked cloud relay before network I/O.
    #[error("local-only data locality or allow_external=false blocks AIFM C14 relay")]
    LocalOnlyBlocksCloudRelay,
    /// Attempted cross-workspace override blocked locally before network I/O (`ovpt.workspaces.v1`).
    #[error("AIFM C14 workspace least-privilege violation: {reason}")]
    WorkspaceScopeViolation {
        /// Static non-secret description of the blocked workspace override.
        reason: String,
    },
    /// Token provider failed or returned an unusable bearer token.
    #[error("AIFM relay bearer token unavailable: {reason}")]
    TokenUnavailable {
        /// Redacted token failure description.
        reason: String,
    },
    /// Connection failed cleanly prior to sending HTTP request bytes.
    #[error("failed to connect to AIFM C14 relay: {reason}")]
    ConnectFailed {
        /// Redacted connectivity description.
        reason: String,
    },
    /// Transport timeout or stream interruption after HTTP request transmission.
    ///
    /// Never treated as success and never automatically retried.
    #[error("AIFM C14 relay outcome unknown after transmission: {reason}")]
    OutcomeUnknown {
        /// Redacted interruption description.
        reason: String,
    },
    /// Relay returned a malformed response, invalid headers/digest, unexpected schema, or mismatch.
    #[error("malformed AIFM C14 relay response: {reason}")]
    MalformedResponse {
        /// Description without response payload contents.
        reason: String,
    },
    /// Relay rejected authentication (`401`).
    #[error("AIFM C14 relay unauthorized (HTTP {status}, code={code})")]
    Unauthorized {
        /// HTTP status code.
        status: u16,
        /// Closed error code.
        code: String,
    },
    /// Relay signaled that this mission or subject has been durably revoked.
    #[error("AIFM mission revoked (HTTP {status}, code={code})")]
    MissionRevoked {
        /// HTTP status code.
        status: u16,
        /// Closed error code.
        code: String,
    },
    /// Relay rejected authorization (`403`, non-revocation).
    #[error("AIFM C14 relay forbidden (HTTP {status}, code={code})")]
    Forbidden {
        /// HTTP status code.
        status: u16,
        /// Closed error code.
        code: String,
    },
    /// C11 budget exhausted or exceeded (`402`, or explicit budget codes on `403`/`429`).
    #[error("AIFM C11 budget exceeded (HTTP {status}, code={code})")]
    BudgetExceeded {
        /// HTTP status code.
        status: u16,
        /// Closed error code.
        code: String,
    },
    /// Relay returned `429 Too Many Requests` (non-retryable by transport).
    #[error("AIFM C14 relay rate limited (code={code}, retry_after_s={retry_after_s:?})")]
    RateLimited {
        /// Parsed `Retry-After` header in integer seconds, when present.
        retry_after_s: Option<u64>,
        /// Closed error code.
        code: String,
    },
    /// Relay returned another non-200 error status.
    #[error("AIFM C14 relay rejected request (HTTP {status}, code={code})")]
    Rejected {
        /// HTTP status code.
        status: u16,
        /// Closed error code.
        code: String,
        /// Explicit server `retryable` flag (`false` unless server states otherwise).
        retryable: bool,
    },
}

impl AifmRelayError {
    /// Indicates whether a higher-level orchestrator might retry an identical idempotent request.
    ///
    /// Always `false` for `PolicyForbidden`, `LocalOnlyBlocksCloudRelay`, `OutcomeUnknown`,
    /// `Unauthorized`, `MissionRevoked`, `Forbidden`, `BudgetExceeded`, `RateLimited`,
    /// `InvalidConfig`, `InvalidRequest`, and `MalformedResponse`.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::Rejected {
                retryable: true,
                ..
            }
        )
    }
}

/// Strictly pinned mTLS HTTPS transport to AIFM C14 (`POST /internal/v1/worker-missions/llm-relay`).
pub struct AifmC14RelayTransport {
    config: AifmC14RelayConfig,
    relay_url: Url,
    client: Client,
    token_provider: Arc<dyn AifmRelayTokenProvider>,
}

impl fmt::Debug for AifmC14RelayTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AifmC14RelayTransport")
            .field("config", &self.config)
            .field("relay_url", &redact_url_for_audit(self.relay_url.as_str()))
            .field("token_provider", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl AifmC14RelayTransport {
    /// Construct the mTLS relay transport with pinned server CA, client identity, no proxy,
    /// no redirects, and zero automatic retries.
    ///
    /// # Errors
    /// Returns [`AifmRelayError::InvalidConfig`] if TLS material, URL, or bounds are invalid.
    pub fn new(
        config: AifmC14RelayConfig,
        token_provider: Arc<dyn AifmRelayTokenProvider>,
    ) -> Result<Self, AifmRelayError> {
        let (base, ca_certs, identity) = config.validate()?;
        let relay_url = append_relay_path(&base)?;
        let client = Client::builder()
            .tls_backend_rustls()
            .https_only(true)
            .min_tls_version(reqwest::tls::Version::TLS_1_2)
            .tls_certs_only(ca_certs)
            .identity(identity)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .retry(reqwest::retry::never())
            .dns_resolver(Arc::new(AifmRelayDnsResolver))
            .connect_timeout(config.connect_timeout)
            .read_timeout(config.request_timeout)
            .timeout(config.request_timeout)
            .build()
            .map_err(|_| AifmRelayError::InvalidConfig {
                reason: String::from("failed to build rustls mTLS relay HTTP client"),
            })?;

        Ok(Self {
            config,
            relay_url,
            client,
            token_provider,
        })
    }

    /// Execute one non-retried relay inference call with a fresh correlation UUID and mandatory
    /// `worker-missions.v2` headers (`X-Correlation-Id`, `Idempotency-Key`, `X-Request-Digest`).
    ///
    /// # Errors
    /// Refuses locally with zero HTTP traffic when policy or locality forbids cloud relay, or
    /// returns typed [`AifmRelayError`] values (`OutcomeUnknown` on post-send drop/timeout).
    pub async fn relay(
        &self,
        model_policy: ModelPolicy,
        data_locality: DataLocality,
        idempotency_key: &str,
        request: &AifmLlmRelayRequest,
    ) -> Result<AifmLlmRelayResponse, AifmRelayError> {
        self.relay_with_correlation(
            model_policy,
            data_locality,
            idempotency_key,
            Uuid::new_v4(),
            request,
        )
        .await
    }

    fn resolve_effective_workspace_id(
        &self,
        request: &AifmLlmRelayRequest,
    ) -> Result<Option<String>, AifmRelayError> {
        let Some(locked_id) = self.config.locked_workspace_id else {
            return Ok(request.workspace_id.clone());
        };
        let locked_str = locked_id.hyphenated().to_string();
        let public_str = self
            .config
            .public_workspace_id
            .map(|id| id.hyphenated().to_string());
        match request.workspace_id.as_deref() {
            None => Ok(Some(locked_str)),
            Some(req_ws) if req_ws == locked_str => Ok(Some(locked_str)),
            Some(req_ws)
                if self.config.allow_public_workspace_read
                    && public_str.as_deref() == Some(req_ws) =>
            {
                Ok(Some(req_ws.to_owned()))
            }
            Some(req_ws) => Err(AifmRelayError::WorkspaceScopeViolation {
                reason: format!(
                    "requested workspace_id `{req_ws}` is outside locked worker workspace `{locked_str}`"
                ),
            }),
        }
    }

    fn serialize_scoped_request_body(
        request: &AifmLlmRelayRequest,
        effective_workspace_id: Option<&str>,
    ) -> Result<Vec<u8>, AifmRelayError> {
        let body_bytes = if request.workspace_id.as_deref() == effective_workspace_id {
            canonical_utf8_json_bytes_for(request)?
        } else {
            let mut cloned = request.clone();
            cloned.workspace_id = effective_workspace_id.map(str::to_owned);
            cloned.validate()?;
            canonical_utf8_json_bytes_for(&cloned)?
        };
        if body_bytes.len() > MAX_RELAY_REQUEST_BYTES {
            return Err(AifmRelayError::InvalidRequest {
                reason: String::from("serialized relay request exceeds 256 KiB"),
            });
        }
        Ok(body_bytes)
    }

    /// Execute one non-retried relay inference call with an explicit correlation UUID.
    ///
    /// # Errors
    /// Refuses locally with zero HTTP traffic when policy or locality forbids cloud relay, or
    /// returns typed [`AifmRelayError`] values.
    pub async fn relay_with_correlation(
        &self,
        model_policy: ModelPolicy,
        data_locality: DataLocality,
        idempotency_key: &str,
        correlation_id: Uuid,
        request: &AifmLlmRelayRequest,
    ) -> Result<AifmLlmRelayResponse, AifmRelayError> {
        if model_policy == ModelPolicy::Forbidden {
            return Err(AifmRelayError::PolicyForbidden);
        }
        if data_locality == DataLocality::LocalOnly || !request.allow_external {
            return Err(AifmRelayError::LocalOnlyBlocksCloudRelay);
        }
        validate_idempotency_key_header(idempotency_key)?;
        request.validate()?;

        // Defense-in-depth workspace least-privilege check BEFORE any token read or network I/O.
        let effective_workspace_id = self.resolve_effective_workspace_id(request)?;
        let body_bytes =
            Self::serialize_scoped_request_body(request, effective_workspace_id.as_deref())?;
        let content_len = body_bytes.len();
        let request_digest = prefixed_sha256_bytes(&body_bytes);
        let correlation_str = correlation_id.hyphenated().to_string();

        // Reread projected bearer token fresh on EVERY POST (ADR-24 / ADR-25).
        let token = self.read_fresh_token().await?;
        let body_text =
            std::str::from_utf8(&body_bytes).map_err(|_| AifmRelayError::InvalidRequest {
                reason: String::from("serialized relay request is not UTF-8"),
            })?;
        if !token.is_empty() && body_text.contains(token.as_str()) {
            return Err(AifmRelayError::InvalidRequest {
                reason: String::from("relay request payload must never contain bearer token"),
            });
        }
        let auth_header = build_sensitive_bearer_header(&token)?;

        let redacted_url = redact_url_for_audit(self.relay_url.as_str());
        let fut = async {
            let mut req_builder = self
                .client
                .post(self.relay_url.clone())
                .header(ACCEPT, "application/json")
                .header(CONTENT_TYPE, "application/json")
                .header(CONTENT_LENGTH, content_len)
                .header(AUTHORIZATION, auth_header)
                .header(HEADER_CORRELATION_ID, correlation_str.as_str())
                .header(HEADER_IDEMPOTENCY_KEY, idempotency_key)
                .header(HEADER_REQUEST_DIGEST, request_digest.as_str())
                .header(HEADER_REQUEST_DIGEST_MODE, REQUEST_DIGEST_MODE_RAW_BYTES_V1);
            if let Some(ref ws_id) = effective_workspace_id {
                req_builder = req_builder.header(HEADER_OVPT_WORKSPACE_ID, ws_id.as_str());
            }
            if let Some(trace_ctx) = unleash_platform::logging::current_trace_context() {
                req_builder = req_builder
                    .header("x-request-id", trace_ctx.request_id.as_str())
                    .header("traceparent", trace_ctx.traceparent());
            }
            let mut response = req_builder
                .body(body_bytes)
                .send()
                .await
                .map_err(|err| map_send_error(&err, &redacted_url))?;

            let status = response.status();
            if status.is_redirection() {
                return Err(AifmRelayError::MalformedResponse {
                    reason: format!("unexpected HTTP redirection {}", status.as_u16()),
                });
            }

            let headers = response.headers().clone();
            if status == StatusCode::OK {
                validate_json_content_type(&headers)?;
                validate_v2_response_headers(&headers, &correlation_str)?;
                let raw = read_bounded_bytes(&mut response, self.config.max_response_bytes, false)
                    .await?;
                verify_receipt_sha256_header(&headers, &raw)?;
                let text =
                    String::from_utf8(raw).map_err(|_| AifmRelayError::MalformedResponse {
                        reason: String::from("relay response body is not valid UTF-8"),
                    })?;
                let parsed: AifmLlmRelayResponse =
                    from_json_str_strict(&text).map_err(|_| AifmRelayError::MalformedResponse {
                        reason: String::from("relay response JSON failed strict schema decoding"),
                    })?;
                parsed.validate_against_request(request, &correlation_str)?;
                return Ok(parsed);
            }

            let err_bytes = read_bounded_bytes(&mut response, MAX_RELAY_ERROR_BYTES, true)
                .await
                .unwrap_or_default();
            let err_text = String::from_utf8(err_bytes).unwrap_or_default();
            Err(classify_error_reply(status, &headers, &err_text))
        };

        tokio::time::timeout(self.config.request_timeout, fut)
            .await
            .map_err(|_| AifmRelayError::OutcomeUnknown {
                reason: format!("request timed out talking to {redacted_url}"),
            })?
    }

    async fn read_fresh_token(&self) -> Result<Zeroizing<String>, AifmRelayError> {
        let provider = Arc::clone(&self.token_provider);
        let token = tokio::task::spawn_blocking(move || provider.read_bearer_token())
            .await
            .map_err(|err| AifmRelayError::TokenUnavailable {
                reason: format!("token reader task failed: {err}"),
            })??;
        if token.trim().is_empty() || token.bytes().any(|b| b.is_ascii_control()) {
            return Err(AifmRelayError::TokenUnavailable {
                reason: String::from("bearer token is empty or contains control characters"),
            });
        }
        Ok(token)
    }
}

/// Validate `Idempotency-Key` header value against `OpenAPI` grammar `^[!-~]{1,128}$`.
///
/// # Errors
/// Returns [`AifmRelayError::InvalidRequest`] if empty, longer than 128 bytes, or non-printable.
pub fn validate_idempotency_key_header(key: &str) -> Result<(), AifmRelayError> {
    if key.is_empty() || key.len() > 128 || !key.bytes().all(|b| matches!(b, 0x21..=0x7e)) {
        return Err(AifmRelayError::InvalidRequest {
            reason: String::from("Idempotency-Key header must match ^[!-~]{1,128}$"),
        });
    }
    Ok(())
}

/// Check canonical lowercase hyphenated UUID grammar (`^[0-9a-f]{8}-...-[0-9a-f]{12}$`).
#[must_use]
pub fn is_canonical_lowercase_uuid(raw: &str) -> bool {
    if raw.len() != 36 {
        return false;
    }
    let bytes = raw.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        let is_dash = matches!(idx, 8 | 13 | 18 | 23);
        if is_dash {
            if b != b'-' {
                return false;
            }
        } else if !matches!(b, b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
    }
    Uuid::parse_str(raw).is_ok()
}

/// Check canonical lowercase hyphenated non-nil UUID grammar.
#[must_use]
pub fn is_canonical_non_nil_uuid(raw: &str) -> bool {
    raw != "00000000-0000-0000-0000-000000000000" && is_canonical_lowercase_uuid(raw)
}

/// Check `StepId` / `ProviderId` / `ConnectorId` `OpenAPI` grammar (`^[a-z0-9][a-z0-9._-]{0,63}$`).
#[must_use]
pub fn is_valid_step_or_provider_id(raw: &str) -> bool {
    let mut bytes = raw.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    raw.len() <= 64
        && (first.is_ascii_lowercase() || first.is_ascii_digit())
        && bytes.all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

fn is_valid_embedding_space_id(raw: &str) -> bool {
    let mut bytes = raw.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    raw.len() <= 128
        && (first.is_ascii_lowercase() || first.is_ascii_digit())
        && bytes.all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b':' | b'-')
        })
}

fn is_valid_v2_error_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= MAX_ERROR_CODE_LEN
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Compute `sha256:<64-lowercase-hex>` digest over raw bytes.
#[must_use]
pub fn prefixed_sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("sha256:{}", hex::encode(hasher.finalize()))
}

/// Serialize a value to compact UTF-8 JSON bytes sorted by UTF-8 key order with `serde_json`/ryu
/// float representation (aligned with AIFM C12 Rust; `AUD-X-010`, arbitrage A14 = B uses
/// `X-Request-Digest-Mode: raw-bytes-v1` over the exact transmitted wire bytes).
///
/// # Errors
/// Returns [`AifmRelayError::InvalidRequest`] if serialization fails or contains non-finite numbers.
pub fn canonical_utf8_json_bytes_for<T: Serialize>(value: &T) -> Result<Vec<u8>, AifmRelayError> {
    let json_val = serde_json::to_value(value).map_err(|_| AifmRelayError::InvalidRequest {
        reason: String::from("failed to convert relay payload to JSON value"),
    })?;
    let mut out = String::new();
    write_canonical_utf8_json(&json_val, &mut out, 0)?;
    Ok(out.into_bytes())
}

fn write_canonical_utf8_json(
    value: &serde_json::Value,
    out: &mut String,
    depth: usize,
) -> Result<(), AifmRelayError> {
    if depth > 64 {
        return Err(AifmRelayError::InvalidRequest {
            reason: String::from("JSON nesting depth exceeds limit"),
        });
    }
    match value {
        serde_json::Value::Null => out.push_str("null"),
        serde_json::Value::Bool(true) => out.push_str("true"),
        serde_json::Value::Bool(false) => out.push_str("false"),
        serde_json::Value::Number(num) => {
            if let Some(i) = num.as_i64() {
                let _ = write!(out, "{i}");
            } else if let Some(u) = num.as_u64() {
                let _ = write!(out, "{u}");
            } else if let Some(f) = num.as_f64() {
                let ryu_num = serde_json::Number::from_f64(f).ok_or_else(|| {
                    AifmRelayError::InvalidRequest {
                        reason: String::from("non-finite float forbidden in canonical JSON"),
                    }
                })?;
                out.push_str(&ryu_num.to_string());
            } else {
                return Err(AifmRelayError::InvalidRequest {
                    reason: String::from("unsupported JSON number"),
                });
            }
        }
        serde_json::Value::String(text) => {
            out.push('"');
            for ch in text.chars() {
                match ch {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\x08' => out.push_str("\\b"),
                    '\x0c' => out.push_str("\\f"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if (c as u32) < 0x20 => {
                        let _ = write!(out, "\\u{:04x}", c as u32);
                    }
                    c => out.push(c),
                }
            }
            out.push('"');
        }
        serde_json::Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_utf8_json(item, out, depth + 1)?;
            }
            out.push(']');
        }
        serde_json::Value::Object(map) => {
            let mut entries: Vec<(&str, &serde_json::Value)> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            entries.sort_by(|(a, _), (b, _)| a.cmp(b));
            out.push('{');
            for (idx, (key, val)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_utf8_json(
                    &serde_json::Value::String(key.to_owned()),
                    out,
                    depth + 1,
                )?;
                out.push(':');
                write_canonical_utf8_json(val, out, depth + 1)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

fn build_sensitive_bearer_header(token: &Zeroizing<String>) -> Result<HeaderValue, AifmRelayError> {
    let raw = Zeroizing::new(format!("Bearer {}", token.as_str()));
    let mut header =
        HeaderValue::from_str(raw.as_str()).map_err(|_| AifmRelayError::TokenUnavailable {
            reason: String::from("bearer token cannot be represented as HTTP Authorization header"),
        })?;
    header.set_sensitive(true);
    Ok(header)
}

fn map_send_error(err: &reqwest::Error, redacted_url: &str) -> AifmRelayError {
    if err.is_connect() && !err.is_timeout() {
        AifmRelayError::ConnectFailed {
            reason: format!("mTLS connect refused or unreachable for {redacted_url}"),
        }
    } else if err.is_timeout() {
        AifmRelayError::OutcomeUnknown {
            reason: format!("HTTP timeout waiting for {redacted_url}"),
        }
    } else {
        AifmRelayError::OutcomeUnknown {
            reason: format!("connection dropped or failed mid-exchange with {redacted_url}"),
        }
    }
}

fn validate_json_content_type(headers: &HeaderMap) -> Result<(), AifmRelayError> {
    let Some(raw) = headers.get(CONTENT_TYPE) else {
        return Err(AifmRelayError::MalformedResponse {
            reason: String::from("missing Content-Type header"),
        });
    };
    let Ok(ct) = raw.to_str() else {
        return Err(AifmRelayError::MalformedResponse {
            reason: String::from("non-ASCII Content-Type header"),
        });
    };
    let media = ct.split(';').next().unwrap_or("").trim();
    if media.eq_ignore_ascii_case("application/json")
        || media.to_ascii_lowercase().ends_with("+json")
    {
        Ok(())
    } else {
        Err(AifmRelayError::MalformedResponse {
            reason: String::from("non-JSON Content-Type rejected"),
        })
    }
}

fn single_ascii_header<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str, AifmRelayError> {
    let mut iter = headers.get_all(name).iter();
    let Some(first) = iter.next() else {
        return Err(AifmRelayError::MalformedResponse {
            reason: format!("missing mandatory {name} response header"),
        });
    };
    if iter.next().is_some() {
        return Err(AifmRelayError::MalformedResponse {
            reason: format!("duplicate {name} response header forbidden"),
        });
    }
    first
        .to_str()
        .map_err(|_| AifmRelayError::MalformedResponse {
            reason: format!("non-ASCII {name} response header"),
        })
}

fn validate_v2_response_headers(
    headers: &HeaderMap,
    expected_correlation_id: &str,
) -> Result<(), AifmRelayError> {
    let cache_ctrl = single_ascii_header(headers, CACHE_CONTROL.as_str())?;
    if cache_ctrl.trim() != "no-store" {
        return Err(AifmRelayError::MalformedResponse {
            reason: String::from("Cache-Control response header must be no-store"),
        });
    }
    let corr = single_ascii_header(headers, HEADER_CORRELATION_ID)?;
    if corr.trim() != expected_correlation_id {
        return Err(AifmRelayError::MalformedResponse {
            reason: String::from("X-Correlation-Id response header mismatch"),
        });
    }
    Ok(())
}

fn verify_receipt_sha256_header(headers: &HeaderMap, raw: &[u8]) -> Result<(), AifmRelayError> {
    let declared = single_ascii_header(headers, HEADER_RECEIPT_SHA256)?.trim();
    let actual = prefixed_sha256_bytes(raw);
    if declared != actual {
        return Err(AifmRelayError::MalformedResponse {
            reason: String::from("X-AIFM-Receipt-SHA256 header digest mismatch"),
        });
    }
    Ok(())
}

async fn read_bounded_bytes(
    response: &mut reqwest::Response,
    max_bytes: usize,
    allow_empty: bool,
) -> Result<Vec<u8>, AifmRelayError> {
    let max_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    if response
        .content_length()
        .is_some_and(|declared| declared > max_u64)
    {
        return Err(AifmRelayError::MalformedResponse {
            reason: format!("declared Content-Length exceeds {max_bytes} bytes"),
        });
    }

    let mut buf = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| AifmRelayError::OutcomeUnknown {
            reason: String::from("HTTP response body truncated or interrupted mid-stream"),
        })?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(AifmRelayError::MalformedResponse {
                reason: format!("response body exceeds {max_bytes} bytes"),
            });
        }
        buf.extend_from_slice(&chunk);
    }

    if buf.is_empty() && !allow_empty {
        return Err(AifmRelayError::MalformedResponse {
            reason: String::from("empty HTTP 200 relay response body"),
        });
    }
    Ok(buf)
}

fn classify_error_reply(status: StatusCode, headers: &HeaderMap, body: &str) -> AifmRelayError {
    let parsed = (!body.trim().is_empty())
        .then(|| AifmV2ErrorResponse::decode_strict(body).ok())
        .flatten();

    let code = parsed.as_ref().map_or_else(
        || format!("HTTP_{}", status.as_u16()),
        |env| env.code.clone(),
    );
    let retry_after_s = parse_retry_after_secs(headers);
    let status_u16 = status.as_u16();

    if code == "MISSION_REVOKED" || code == "SUBJECT_REVOKED" {
        return AifmRelayError::MissionRevoked {
            status: status_u16,
            code,
        };
    }

    match status {
        StatusCode::UNAUTHORIZED => AifmRelayError::Unauthorized {
            status: status_u16,
            code,
        },
        StatusCode::PAYMENT_REQUIRED => AifmRelayError::BudgetExceeded {
            status: status_u16,
            code,
        },
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
            if matches!(code.as_str(), "BUDGET_EXCEEDED" | "BUDGET_EXHAUSTED") =>
        {
            AifmRelayError::BudgetExceeded {
                status: status_u16,
                code,
            }
        }
        StatusCode::FORBIDDEN => AifmRelayError::Forbidden {
            status: status_u16,
            code,
        },
        StatusCode::TOO_MANY_REQUESTS => AifmRelayError::RateLimited {
            retry_after_s,
            code,
        },
        _ => AifmRelayError::Rejected {
            status: status_u16,
            code,
            retryable: parsed.is_some_and(|env| env.retryable),
        },
    }
}

fn parse_retry_after_secs(headers: &HeaderMap) -> Option<u64> {
    let mut values = headers.get_all(RETRY_AFTER).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    first.to_str().ok()?.trim().parse::<u64>().ok()
}

#[derive(Debug, Clone, Copy)]
struct AifmRelayDnsResolver;

impl reqwest::dns::Resolve for AifmRelayDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let trimmed = host.trim_start_matches('[').trim_end_matches(']');
            let candidates: Vec<std::net::SocketAddr> =
                if let Ok(ip) = trimmed.parse::<std::net::IpAddr>() {
                    vec![std::net::SocketAddr::new(ip, 0)]
                } else {
                    tokio::net::lookup_host((trimmed, 0)).await?.collect()
                };
            let allowed: Vec<std::net::SocketAddr> = candidates
                .into_iter()
                .filter(|addr| !unleash_protocol::is_forbidden_remote_ip(addr.ip()))
                .collect();
            if allowed.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "AIFM C14 relay endpoint resolved to a forbidden IMDS/link-local/unspecified IP",
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            let addrs: reqwest::dns::Addrs = Box::new(allowed.into_iter());
            Ok(addrs)
        })
    }
}

fn validate_relay_base_url(raw: &str) -> Result<Url, AifmRelayError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return Err(AifmRelayError::InvalidConfig {
            reason: String::from("relay base_url empty or contains control characters"),
        });
    }
    let url = Url::parse(trimmed).map_err(|_| AifmRelayError::InvalidConfig {
        reason: String::from("invalid relay base_url syntax"),
    })?;
    if url.cannot_be_a_base()
        || url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(AifmRelayError::InvalidConfig {
            reason: String::from(
                "relay base_url must be HTTPS without userinfo, query, or fragment",
            ),
        });
    }
    let Some(host) = url.host_str() else {
        return Err(AifmRelayError::InvalidConfig {
            reason: String::from("relay base_url missing host"),
        });
    };
    if host.is_empty()
        || url.port() == Some(0)
        || url.port_or_known_default().is_none_or(|p| p == 0)
    {
        return Err(AifmRelayError::InvalidConfig {
            reason: String::from("relay base_url host or port invalid"),
        });
    }
    let bare_host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare_host.parse::<std::net::IpAddr>()
        && unleash_protocol::is_forbidden_remote_ip(ip)
    {
        return Err(AifmRelayError::InvalidConfig {
            reason: String::from(
                "relay base_url forbids IMDS/link-local, unspecified, broadcast, or multicast IPs",
            ),
        });
    }
    Ok(url)
}

fn append_relay_path(base: &Url) -> Result<Url, AifmRelayError> {
    let mut url = base.clone();
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|()| AifmRelayError::InvalidConfig {
                reason: String::from("relay base_url cannot take path segments"),
            })?;
        segments.pop_if_empty();
        for seg in LLM_RELAY_PATH.trim_start_matches('/').split('/') {
            segments.push(seg);
        }
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    const M_UUID: &str = "11111111-1111-4111-8111-111111111111";
    const A_UUID: &str = "22222222-2222-4222-8222-222222222222";
    const C_UUID: &str = "33333333-3333-4333-8333-333333333333";
    const R_UUID: &str = "44444444-4444-4444-8444-444444444444";

    #[test]
    fn config_rejects_non_https_empty_pem_and_invalid_bounds() {
        let bad_http = AifmC14RelayConfig::new(
            "http://127.0.0.1:8443",
            b"ca".to_vec(),
            Zeroizing::new(b"id".to_vec()),
        );
        assert!(matches!(
            bad_http.validate(),
            Err(AifmRelayError::InvalidConfig { .. })
        ));

        let empty_ca = AifmC14RelayConfig::new(
            "https://127.0.0.1:8443",
            Vec::new(),
            Zeroizing::new(b"id".to_vec()),
        );
        assert!(matches!(
            empty_ca.validate(),
            Err(AifmRelayError::InvalidConfig { .. })
        ));

        let inverted_timeouts = AifmC14RelayConfig::new(
            "https://127.0.0.1:8443",
            b"invalid".to_vec(),
            Zeroizing::new(b"invalid".to_vec()),
        )
        .with_connect_timeout(Duration::from_secs(10))
        .with_request_timeout(Duration::from_secs(2));
        assert!(matches!(
            inverted_timeouts.validate(),
            Err(AifmRelayError::InvalidConfig { .. })
        ));

        let zero_bytes = AifmC14RelayConfig::new(
            "https://127.0.0.1:8443",
            b"invalid".to_vec(),
            Zeroizing::new(b"invalid".to_vec()),
        )
        .with_max_response_bytes(0);
        assert!(matches!(
            zero_bytes.validate(),
            Err(AifmRelayError::InvalidConfig { .. })
        ));
    }

    #[test]
    fn relay_matches_c14_utf8_input_limits() {
        use LlmRelayCapability::{Embed, Generate, JudgeJev, Rerank};
        let check = |capability, prompt: String, documents| {
            AifmLlmRelayRequest::new(
                Uuid::from_u128(1),
                Uuid::from_u128(2),
                String::from("step-1"),
                capability,
                prompt,
                documents,
                Some(32),
                None,
                true,
            )
        };
        for (capability, bytes) in [
            (Generate, 16_384),
            (JudgeJev, 4_096),
            (Rerank, 2_048),
            (Embed, 4_096),
        ] {
            let docs = (capability == Rerank).then(|| vec![String::from("document")]);
            let text = "é".repeat(bytes / 2);
            assert!(check(capability, text.clone(), docs.clone()).is_ok());
            assert!(matches!(
                check(capability, text + "a", docs),
                Err(AifmRelayError::InvalidRequest { .. })
            ));
        }
        for (capability, count) in [(Embed, 8), (Rerank, 32)] {
            let send = |size, n| {
                check(
                    capability,
                    String::from("q"),
                    Some(vec!["é".repeat(size); n]),
                )
            };
            assert!(send(2_048, count).is_ok());
            assert!(send(2_049, 1).is_err());
            assert!(send(1, count + 1).is_err());
        }
    }

    #[test]
    fn validate_request_enforces_canonical_openapi_v2_bounds() {
        let base = AifmLlmRelayRequest {
            schema_version: String::from(SCHEMA_LLM_RELAY_REQUEST_V2),
            mission_id: String::from(M_UUID),
            attempt_id: String::from(A_UUID),
            step_id: String::from("step-1"),
            capability: LlmRelayCapability::Generate,
            prompt: String::from("Synthétiser le relevé H25."),
            documents: None,
            max_output_tokens: Some(128),
            provider_id: Some(String::from("openrouter-bounded")),
            workspace_id: None,
            allow_external: true,
        };
        assert!(base.validate().is_ok());

        let mut bad_schema = base.clone();
        bad_schema.schema_version = String::from("aifm.worker-llm-relay-request.v2");
        assert!(matches!(
            bad_schema.validate(),
            Err(AifmRelayError::InvalidRequest { .. })
        ));

        let mut missing_tokens = base.clone();
        missing_tokens.max_output_tokens = None;
        assert!(matches!(
            missing_tokens.validate(),
            Err(AifmRelayError::InvalidRequest { .. })
        ));

        let mut over_tokens = base.clone();
        over_tokens.max_output_tokens = Some(8_193);
        assert!(matches!(
            over_tokens.validate(),
            Err(AifmRelayError::InvalidRequest { .. })
        ));

        let mut rerank_missing_docs = base.clone();
        rerank_missing_docs.capability = LlmRelayCapability::Rerank;
        rerank_missing_docs.max_output_tokens = None;
        assert!(matches!(
            rerank_missing_docs.validate(),
            Err(AifmRelayError::InvalidRequest { .. })
        ));

        rerank_missing_docs.documents = Some(vec![String::from("doc 1")]);
        assert!(rerank_missing_docs.validate().is_ok());

        let mut bad_step = base;
        bad_step.step_id = String::from("BAD_UPPERCASE");
        assert!(matches!(
            bad_step.validate(),
            Err(AifmRelayError::InvalidRequest { .. })
        ));
    }

    #[test]
    fn validate_response_enforces_accounting_and_capability_invariants() {
        let req = AifmLlmRelayRequest {
            schema_version: String::from(SCHEMA_LLM_RELAY_REQUEST_V2),
            mission_id: String::from(M_UUID),
            attempt_id: String::from(A_UUID),
            step_id: String::from("step-1"),
            capability: LlmRelayCapability::Generate,
            prompt: String::from("hello"),
            documents: None,
            max_output_tokens: Some(64),
            provider_id: None,
            workspace_id: None,
            allow_external: true,
        };
        let mut resp = AifmLlmRelayResponse {
            schema_version: String::from(SCHEMA_LLM_RELAY_RESPONSE_V2),
            correlation_id: String::from(C_UUID),
            mission_id: String::from(M_UUID),
            attempt_id: String::from(A_UUID),
            step_id: String::from("step-1"),
            capability: LlmRelayCapability::Generate,
            provider_id: String::from("c14-openai"),
            egress_class: LlmRelayEgressClass::ExternalCloud,
            accounting_status: LlmRelayAccountingStatus::Observed,
            input_tokens: Some(10),
            output_tokens: Some(5),
            receipt_id: String::from(R_UUID),
            output_text: Some(String::from("world")),
            embedding: None,
            embedding_space_id: None,
            scores: None,
        };
        assert!(resp.validate_against_request(&req, C_UUID).is_ok());

        resp.accounting_status = LlmRelayAccountingStatus::Unknown;
        assert!(resp.validate_against_request(&req, C_UUID).is_err());

        resp.input_tokens = None;
        resp.output_tokens = None;
        assert!(resp.validate_against_request(&req, C_UUID).is_ok());

        // Cross-process idempotent replay: cached original non-nil correlation_id differs from
        // current request's X-Correlation-Id header (already verified at transport layer).
        let replay_corr = "0193a8c0-0009-7000-8000-000000000099";
        assert!(resp.validate_against_request(&req, replay_corr).is_ok());

        // Nil body correlation_id must still be rejected fail-closed.
        let mut nil_corr_resp = resp.clone();
        nil_corr_resp.correlation_id = String::from("00000000-0000-0000-0000-000000000000");
        assert!(matches!(
            nil_corr_resp.validate_against_request(&req, replay_corr),
            Err(AifmRelayError::MalformedResponse { .. })
        ));

        // Domain binding mismatch (step_id / mission_id) must still be rejected.
        let mut wrong_step = resp;
        wrong_step.step_id = String::from("other-step");
        assert!(matches!(
            wrong_step.validate_against_request(&req, replay_corr),
            Err(AifmRelayError::MalformedResponse { .. })
        ));
    }

    #[test]
    fn m37_c12_statuses_distinguish_budget_rate_and_unavailable() {
        let reply = |status, code: &str, retryable| {
            let raw = format!(
                r#"{{"code":"{code}","message":"no provider detail","correlation_id":"{C_UUID}","retryable":{retryable}}}"#
            );
            classify_error_reply(status, &HeaderMap::new(), &raw)
        };
        let budget = reply(StatusCode::TOO_MANY_REQUESTS, "BUDGET_EXHAUSTED", false);
        assert!(matches!(
            budget,
            AifmRelayError::BudgetExceeded { status: 429, .. }
        ));
        assert!(!budget.is_retryable());
        assert!(matches!(
            reply(StatusCode::TOO_MANY_REQUESTS, "RATE_LIMITED", false),
            AifmRelayError::RateLimited { .. }
        ));
        assert!(matches!(
            reply(StatusCode::UNAUTHORIZED, "INVALID_TOKEN", false),
            AifmRelayError::Unauthorized { .. }
        ));
        assert!(matches!(
            reply(StatusCode::FORBIDDEN, "MISSION_REVOKED", false),
            AifmRelayError::MissionRevoked { .. }
        ));
        for (status, code, retryable) in [
            (StatusCode::SERVICE_UNAVAILABLE, "C14_UNAVAILABLE", true),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "provider_unavailable_no_external_fallback",
                false,
            ),
            (StatusCode::BAD_GATEWAY, "C14_RELAY_FAILED", false),
            (StatusCode::CONFLICT, "BUDGET_CLOSED", false),
            (StatusCode::FORBIDDEN, "BUDGET_EXPIRED", false),
        ] {
            let error = reply(status, code, retryable);
            assert_eq!(error.is_retryable(), retryable);
            assert!(!error.to_string().contains("no provider detail"));
        }
    }

    #[test]
    fn error_response_parses_v2_closed_envelope_including_lowercase_codes() {
        let raw = format!(
            r#"{{"code":"provider_unavailable_no_external_fallback","message":"local unavailable","correlation_id":"{C_UUID}","retryable":false}}"#
        );
        let parsed = AifmV2ErrorResponse::decode_strict(&raw).expect("valid v2 error");
        assert_eq!(parsed.code, "provider_unavailable_no_external_fallback");
        assert!(!parsed.retryable);

        let legacy = r#"{"schema_version":"aifm.worker-mission-error.v1","code":"INVALID_REQUEST","retryable":false}"#;
        assert!(AifmV2ErrorResponse::decode_strict(legacy).is_err());
    }

    #[test]
    fn relay_base_url_rejects_imds_link_local_unspecified_and_multicast() {
        for bad in [
            "https://169.254.169.254/v1",
            "https://[fe80::1]/v1",
            "https://[::ffff:169.254.169.254]/v1",
            "https://0.0.0.0:8443",
            "https://[::]:8443",
            "https://224.0.0.1:8443",
        ] {
            assert!(
                validate_relay_base_url(bad).is_err(),
                "relay base_url MUST reject forbidden SSRF IP {bad}"
            );
        }
        assert!(validate_relay_base_url("https://aifm-c14.internal:8443").is_ok());
        assert!(validate_relay_base_url("https://127.0.0.1:8443").is_ok());
    }
}
