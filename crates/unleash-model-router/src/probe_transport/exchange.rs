// SPDX-License-Identifier: Apache-2.0
//! Frontière de l'échange HTTP+SSE d'une sonde de génération : une requête, une réponse
//! complète, jamais de reprise (REQ-MODEL-007, REQ-MODEL-015).
//!
//! Classe les refus avant génération (400, 401, 403, 404, 413, 415, 422) en échecs certains
//! sans effet, conserve l'indice borné de limitation 429 sans deuxième POST, préserve l'issue
//! sémantique terminale, le modèle rapporté et des compteurs d'usage disjoints, et garde toute
//! autre erreur ou interruption en issue inconnue à réconcilier.

use std::collections::BTreeMap;
use std::time::Duration;

use reqwest::header::HeaderValue;
use unleash_domain::Sha256Digest;
use unleash_protocol::{
    PlacementClass, ProviderTlsConfig, canonical_sha256,
    provider_probe::{
        ProbeTerminalKind, ProbeUsage, REMOTE_PROBE_MAX_RESPONSE_BYTES, RemoteProbeDialect,
    },
};

use crate::StreamError;
use crate::anthropic::{AnthropicOutcome, AnthropicStream};
use crate::anthropic_transport::ANTHROPIC_VERSION;
use crate::gemini::{GeminiOutcome, GeminiStream};
use crate::openai::{OpenAiOutcome, OpenAiStream};
use crate::provider_answer::{ProviderAnswer, ProviderRefusal, classify_provider_answer};
use crate::tls::{ProviderTransportSecurity, build_provider_http_client_with_fixture_roots};
use crate::transport::{RetryAfter, is_allowed_gemini_query, parse_retry_after};

use super::ProbeTlsRoots;

/// Résultat non achevé de l'échange HTTP+SSE d'une sonde.
#[derive(Debug)]
pub(super) enum ExchangeFailure {
    /// Refus certain avant toute génération (400/401/403/404/413/415/422), sans corps brut.
    Refused {
        status: u16,
        refusal: ProviderRefusal,
    },
    /// Limitation 429 observée avec délai borné ; issue reste inconnue et aucune reprise ici.
    RateLimited { retry_after: RetryAfter },
    /// Toute autre erreur réseau, 5xx, 3xx ou coupure de flux ; l'effet reste à réconcilier.
    Unknown,
}

/// Ce que l'échange a réellement observé lorsqu'il se termine ; jamais la réponse elle-même.
pub(super) struct Exchanged {
    /// Empreinte du corps HTTP borné effectivement reçu.
    pub(super) body_digest: Sha256Digest,
    /// Empreinte canonique de l'issue décodée.
    pub(super) outcome_digest: Sha256Digest,
    /// Issue sémantique fermée distincte du simple statut HTTP 200.
    pub(super) terminal_kind: ProbeTerminalKind,
    /// Identité de modèle rapportée par le fournisseur, si présente.
    pub(super) reported_model: Option<String>,
    /// Usage disjoint normalisé ; `None` quand non rapporté ou incohérent.
    pub(super) usage: Option<ProbeUsage>,
    /// Vrai si le fournisseur a rapporté des compteurs arithmétiquement incohérents.
    pub(super) usage_incoherent: bool,
}

/// Requête figée présentée à l'échange : route autorisée, corps natif, authentification et
/// bornes temporelles retenues par l'admission.
pub(super) struct FrozenExchange<'a> {
    /// Route native canonique autorisée par le placement.
    pub(super) url: &'a reqwest::Url,
    /// Dialecte qualifié de la sonde.
    pub(super) dialect: RemoteProbeDialect,
    /// Octets canoniques du corps natif.
    pub(super) body: &'a [u8],
    /// En-tête d'authentification du dialecte, marqué sensible, ou `None` sans clé API (mTLS).
    pub(super) credential: Option<HeaderValue>,
    /// En-tête d'authentification personnalisé optionnel (`ProviderAuthentication::CustomHeader`).
    pub(super) custom_auth_header: Option<&'a str>,
    /// Force `Authorization: Bearer` (ex. Vertex AI `OAuth2` sur `GoogleGeminiNative`, `CDX-UNL-020`).
    pub(super) use_bearer_auth: bool,
    /// Configuration TLS/mTLS optionnelle du profil (CA privée PEM et identité mTLS).
    pub(super) tls: Option<&'a ProviderTlsConfig>,
    /// En-têtes HTTP non-secrets optionnels propagés depuis le profil validé (`CDX-UNL-020`).
    pub(super) extra_headers: &'a BTreeMap<String, String>,
    /// Classe de placement effective du profil (`CDX-UNL-020`).
    pub(super) placement: PlacementClass,
    /// Délai d'établissement de la connexion, en millisecondes.
    pub(super) connect_ms: u64,
    /// Délai de l'échange entier, en millisecondes.
    pub(super) total_ms: u64,
}

fn apply_probe_auth(
    request: reqwest::RequestBuilder,
    url: &reqwest::Url,
    dialect: RemoteProbeDialect,
    credential: Option<HeaderValue>,
    custom_auth_header: Option<&str>,
    use_bearer_auth: bool,
) -> Result<reqwest::RequestBuilder, ExchangeFailure> {
    if dialect == RemoteProbeDialect::GoogleGeminiNative && !is_allowed_gemini_query(url) {
        return Err(ExchangeFailure::Unknown);
    }
    let Some(credential) = credential else {
        return Ok(if dialect == RemoteProbeDialect::AnthropicMessages {
            request.header("anthropic-version", ANTHROPIC_VERSION)
        } else {
            request
        });
    };
    if let Some(header_name) = custom_auth_header {
        let name = reqwest::header::HeaderName::from_bytes(header_name.as_bytes())
            .map_err(|_| ExchangeFailure::Unknown)?;
        let req = if dialect == RemoteProbeDialect::AnthropicMessages {
            request.header("anthropic-version", ANTHROPIC_VERSION)
        } else {
            request
        };
        return Ok(req.header(name, credential));
    }
    if use_bearer_auth {
        let req = if dialect == RemoteProbeDialect::AnthropicMessages {
            request.header("anthropic-version", ANTHROPIC_VERSION)
        } else {
            request
        };
        return Ok(req.header(reqwest::header::AUTHORIZATION, credential));
    }
    Ok(match dialect {
        RemoteProbeDialect::OpenaiResponses | RemoteProbeDialect::OpenaiChatCompletions => {
            request.header(reqwest::header::AUTHORIZATION, credential)
        }
        RemoteProbeDialect::AnthropicMessages => request
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("x-api-key", credential),
        RemoteProbeDialect::GoogleGeminiNative => request.header("x-goog-api-key", credential),
    })
}

/// Échange unique vers la route autorisée : aucun proxy, aucune redirection suivie, aucun essai
/// renouvelé, borné par le temps restant, les bornes de l'admission et la taille de réponse.
pub(super) async fn exchange(
    frozen: FrozenExchange<'_>,
    remaining_ms: u64,
    roots: &ProbeTlsRoots,
) -> Result<Exchanged, ExchangeFailure> {
    let FrozenExchange {
        url,
        dialect,
        body,
        credential,
        custom_auth_header,
        use_bearer_auth,
        tls,
        extra_headers,
        placement,
        connect_ms,
        total_ms,
    } = frozen;
    let effective_placement = match placement {
        PlacementClass::LocalLoopback => PlacementClass::SelfHostedPrivate,
        other => other,
    };
    let security = ProviderTransportSecurity {
        placement: effective_placement,
        tls: tls.cloned(),
        connect_timeout: Duration::from_millis(connect_ms),
        request_timeout: Duration::from_millis(remaining_ms.min(total_ms)),
        extra_headers: extra_headers.clone(),
        allow_loopback_for_tests: roots.is_pinned() || cfg!(test),
    };
    if placement == PlacementClass::SelfHostedPrivate
        && !crate::tls::url_literal_ip_allowed(url, placement, security.allow_loopback_for_tests)
    {
        return Err(ExchangeFailure::Unknown);
    }
    let client = build_provider_http_client_with_fixture_roots(&security, roots.pinned_certs())
        .map_err(|_| ExchangeFailure::Unknown)?;
    let request = client
        .post(url.clone())
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_vec());
    let request = apply_probe_auth(
        request,
        url,
        dialect,
        credential,
        custom_auth_header,
        use_bearer_auth,
    )?;
    // Une redirection n'est jamais suivie : le client la refuse et son issue reste inconnue.
    let mut response = request.send().await.map_err(|_| ExchangeFailure::Unknown)?;
    let status = response.status().as_u16();
    if status == 429 {
        return Err(ExchangeFailure::RateLimited {
            retry_after: parse_retry_after(response.headers()),
        });
    }
    if let ProviderAnswer::Refused { refusal, status } = classify_provider_answer(status) {
        return Err(ExchangeFailure::Refused { status, refusal });
    }
    if !response.status().is_success() {
        return Err(ExchangeFailure::Unknown);
    }
    let event_stream = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("text/event-stream"));
    if !event_stream
        || response
            .content_length()
            .is_some_and(|length| length > REMOTE_PROBE_MAX_RESPONSE_BYTES as u64)
    {
        return Err(ExchangeFailure::Unknown);
    }
    let mut decoder = Decoder::new(dialect).map_err(|_| ExchangeFailure::Unknown)?;
    let mut received = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ExchangeFailure::Unknown)?
    {
        if received.len().saturating_add(chunk.len()) > REMOTE_PROBE_MAX_RESPONSE_BYTES {
            return Err(ExchangeFailure::Unknown);
        }
        decoder.push(&chunk).map_err(|_| ExchangeFailure::Unknown)?;
        received.extend_from_slice(&chunk);
    }
    let outcome = decoder.finish()?;
    Ok(Exchanged {
        body_digest: Sha256Digest::from_bytes(&received),
        outcome_digest: outcome.outcome_digest,
        terminal_kind: outcome.terminal_kind,
        reported_model: outcome.reported_model,
        usage: outcome.usage,
        usage_incoherent: outcome.usage_incoherent,
    })
}

struct DecodedOutcome {
    outcome_digest: Sha256Digest,
    terminal_kind: ProbeTerminalKind,
    reported_model: Option<String>,
    usage: Option<ProbeUsage>,
    usage_incoherent: bool,
}

/// Usage disjoint normalisé d'un flux `OpenAI Responses` ; `input_tokens` inclut `cached_tokens`
/// sur le fil Responses : on soustrait `cached` pour obtenir l'entrée non cachée (F012-R03).
/// Si `cached > input_tokens`, le compteur est incohérent (`usage_incoherent = true`, usage `None`).
fn responses_usage(outcome: &OpenAiOutcome) -> (Option<ProbeUsage>, bool) {
    let Some(usage) = (match outcome {
        OpenAiOutcome::Success { usage, .. }
        | OpenAiOutcome::Refusal { usage, .. }
        | OpenAiOutcome::Truncated { usage }
        | OpenAiOutcome::InvalidSchema { usage } => usage.as_ref(),
    }) else {
        return (None, false);
    };
    let uncached_input = match usage.cache {
        Some(cached) => match usage.input.checked_sub(cached) {
            Some(uncached) => uncached,
            None => return (None, true),
        },
        None => usage.input,
    };
    (
        Some(ProbeUsage {
            input: Some(uncached_input),
            cached_input: usage.cache,
            cache_write: usage.cache_write,
            output: Some(usage.output),
            reasoning: usage.reasoning,
        }),
        false,
    )
}

/// Compteurs d'un flux `Anthropic Messages` ; déjà disjoints des catégories de cache sur le fil.
/// Ce dialecte ne rapporte pas de compteur de raisonnement : il reste absent, jamais zéro.
fn messages_usage(outcome: &AnthropicOutcome) -> Option<ProbeUsage> {
    let usage = match outcome {
        AnthropicOutcome::Success { usage, .. }
        | AnthropicOutcome::Refusal { usage, .. }
        | AnthropicOutcome::Truncated { usage, .. }
        | AnthropicOutcome::InvalidSchema { usage, .. } => usage,
    };
    if usage.input.is_none()
        && usage.cache_read.is_none()
        && usage.cache_creation.is_none()
        && usage.output.is_none()
    {
        return None;
    }
    Some(ProbeUsage {
        input: usage.input,
        cached_input: usage.cache_read,
        cache_write: usage.cache_creation,
        output: usage.output,
        reasoning: None,
    })
}

/// Compteurs d'un flux `Google Gemini Native` (`usageMetadata`) ; `cachedContentTokenCount`
/// et `thoughtsTokenCount` sont préservés distinctement sans fabrication de zéro.
fn gemini_usage(outcome: &GeminiOutcome) -> (Option<ProbeUsage>, bool) {
    let usage = match outcome {
        GeminiOutcome::Complete { usage, .. }
        | GeminiOutcome::Truncated { usage, .. }
        | GeminiOutcome::Refusal { usage, .. }
        | GeminiOutcome::InvalidSchema { usage, .. } => usage,
    };
    if usage.prompt_tokens.is_none()
        && usage.candidates_tokens.is_none()
        && usage.cached_content_tokens.is_none()
        && usage.thoughts_tokens.is_none()
    {
        return (None, false);
    }
    let uncached_input = match (usage.prompt_tokens, usage.cached_content_tokens) {
        (Some(prompt), Some(cached)) => match prompt.checked_sub(cached) {
            Some(uncached) => Some(uncached),
            None => return (None, true),
        },
        (prompt, _) => prompt,
    };
    (
        Some(ProbeUsage {
            input: uncached_input,
            cached_input: usage.cached_content_tokens,
            cache_write: None,
            output: usage.candidates_tokens,
            reasoning: usage.thoughts_tokens,
        }),
        false,
    )
}

/// Décodeur borné du dialecte de la sonde.
enum Decoder {
    Responses(OpenAiStream),
    Messages(AnthropicStream),
    ChatCompletions(crate::SseDecoder, Vec<serde_json::Value>),
    GeminiNative(GeminiStream),
}

impl Decoder {
    fn new(dialect: RemoteProbeDialect) -> Result<Self, StreamError> {
        match dialect {
            RemoteProbeDialect::OpenaiResponses => {
                Ok(Self::Responses(OpenAiStream::new(BTreeMap::new())?))
            }
            RemoteProbeDialect::AnthropicMessages => {
                Ok(Self::Messages(AnthropicStream::new(BTreeMap::new())?))
            }
            RemoteProbeDialect::OpenaiChatCompletions => {
                Ok(Self::ChatCompletions(crate::SseDecoder::new(), Vec::new()))
            }
            RemoteProbeDialect::GoogleGeminiNative => {
                Ok(Self::GeminiNative(GeminiStream::new(BTreeMap::new())?))
            }
        }
    }

    fn push(&mut self, bytes: &[u8]) -> Result<(), StreamError> {
        match self {
            Self::Responses(stream) => stream.push(bytes),
            Self::Messages(stream) => stream.push(bytes),
            Self::ChatCompletions(sse, frames) => {
                for ev in sse.push(bytes)? {
                    if ev.data.trim() == "[DONE]" {
                        continue;
                    }
                    let val: serde_json::Value =
                        serde_json::from_str(&ev.data).map_err(|_| StreamError::InvalidEvent)?;
                    frames.push(val);
                }
                Ok(())
            }
            Self::GeminiNative(stream) => stream.push(bytes).map(|_| ()),
        }
    }

    /// Issue finie de la réponse : son empreinte canonique, la variante terminale, le modèle
    /// rapporté et l'usage disjoint normalisé. Une réponse sans issue finie est inconnue.
    fn finish(&mut self) -> Result<DecodedOutcome, ExchangeFailure> {
        let decoded = match self {
            Self::Responses(stream) => {
                let reported_model = stream.reported_model().map(str::to_owned);
                stream
                    .finish()
                    .map_err(|_| ExchangeFailure::Unknown)?
                    .map(|outcome| {
                        let terminal_kind = match &outcome {
                            OpenAiOutcome::Success { .. } => ProbeTerminalKind::Complete,
                            OpenAiOutcome::Refusal { .. } => ProbeTerminalKind::Refusal,
                            OpenAiOutcome::Truncated { .. } => ProbeTerminalKind::Truncated,
                            OpenAiOutcome::InvalidSchema { .. } => {
                                ProbeTerminalKind::InvalidContract
                            }
                        };
                        let (usage, usage_incoherent) = responses_usage(&outcome);
                        (
                            crate::transport::output_value(&outcome),
                            terminal_kind,
                            reported_model,
                            usage,
                            usage_incoherent,
                        )
                    })
            }
            Self::Messages(stream) => {
                let reported_model = stream.reported_model().map(str::to_owned);
                stream
                    .finish()
                    .map_err(|_| ExchangeFailure::Unknown)?
                    .map(|outcome| {
                        let terminal_kind = match &outcome {
                            AnthropicOutcome::Success { .. } => ProbeTerminalKind::Complete,
                            AnthropicOutcome::Refusal { .. } => ProbeTerminalKind::Refusal,
                            AnthropicOutcome::Truncated { .. } => ProbeTerminalKind::Truncated,
                            AnthropicOutcome::InvalidSchema { .. } => {
                                ProbeTerminalKind::InvalidContract
                            }
                        };
                        (
                            crate::anthropic_transport::output_value(&outcome),
                            terminal_kind,
                            reported_model,
                            messages_usage(&outcome),
                            false,
                        )
                    })
            }
            Self::ChatCompletions(sse, frames) => {
                sse.finish().map_err(|_| ExchangeFailure::Unknown)?;
                Some(decode_chat_completions_probe(frames)?)
            }
            Self::GeminiNative(stream) => {
                let reported_model = stream.reported_model().map(str::to_owned);
                stream
                    .finish()
                    .map_err(|_| ExchangeFailure::Unknown)?
                    .map(|outcome| {
                        let terminal_kind = match &outcome {
                            GeminiOutcome::Complete { .. } => ProbeTerminalKind::Complete,
                            GeminiOutcome::Refusal { .. } => ProbeTerminalKind::Refusal,
                            GeminiOutcome::Truncated { .. } => ProbeTerminalKind::Truncated,
                            GeminiOutcome::InvalidSchema { .. } => {
                                ProbeTerminalKind::InvalidContract
                            }
                        };
                        let (usage, usage_incoherent) = gemini_usage(&outcome);
                        (
                            crate::gemini_transport::output_value(&outcome),
                            terminal_kind,
                            reported_model,
                            usage,
                            usage_incoherent,
                        )
                    })
            }
        };
        let (value, terminal_kind, reported_model, usage, usage_incoherent) =
            decoded.ok_or(ExchangeFailure::Unknown)?;
        let outcome_digest = canonical_sha256(&value).map_err(|_| ExchangeFailure::Unknown)?;
        Ok(DecodedOutcome {
            outcome_digest,
            terminal_kind,
            reported_model,
            usage,
            usage_incoherent,
        })
    }
}

type DecodedProbeTuple = (
    serde_json::Value,
    ProbeTerminalKind,
    Option<String>,
    Option<ProbeUsage>,
    bool,
);

fn decode_chat_completions_probe(
    frames: &[serde_json::Value],
) -> Result<DecodedProbeTuple, ExchangeFailure> {
    let mut text = String::new();
    let mut reported_model: Option<String> = None;
    let mut finish_reason: Option<String> = None;
    let mut usage: Option<ProbeUsage> = None;
    for frame in frames {
        if reported_model.is_none() {
            reported_model = frame
                .get("model")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
        }
        if let Some(choices) = frame.get("choices").and_then(serde_json::Value::as_array)
            && let Some(first) = choices.first()
        {
            if let Some(delta_text) = first
                .get("delta")
                .and_then(|d| d.get("content"))
                .and_then(serde_json::Value::as_str)
            {
                text.push_str(delta_text);
            }
            if let Some(fr) = first
                .get("finish_reason")
                .and_then(serde_json::Value::as_str)
            {
                finish_reason = Some(fr.to_owned());
            }
        }
        if let Some(u) = frame.get("usage").and_then(serde_json::Value::as_object) {
            let input = u.get("prompt_tokens").and_then(serde_json::Value::as_u64);
            let output = u
                .get("completion_tokens")
                .and_then(serde_json::Value::as_u64);
            if input.is_some() || output.is_some() {
                usage = Some(ProbeUsage {
                    input,
                    cached_input: u
                        .get("prompt_tokens_details")
                        .and_then(|d| d.get("cached_tokens"))
                        .and_then(serde_json::Value::as_u64),
                    cache_write: None,
                    output,
                    reasoning: u
                        .get("completion_tokens_details")
                        .and_then(|d| d.get("reasoning_tokens"))
                        .and_then(serde_json::Value::as_u64),
                });
            }
        }
    }
    let terminal = match finish_reason.as_deref() {
        Some("stop" | "tool_calls") => ProbeTerminalKind::Complete,
        Some("length") => ProbeTerminalKind::Truncated,
        Some("content_filter") => ProbeTerminalKind::Refusal,
        _ => return Err(ExchangeFailure::Unknown),
    };
    Ok((
        serde_json::json!({ "text": text, "finish_reason": finish_reason }),
        terminal,
        reported_model,
        usage,
        false,
    ))
}
