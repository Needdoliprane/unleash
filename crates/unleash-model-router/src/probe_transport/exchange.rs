//! Frontière de l'échange HTTP+SSE d'une sonde de génération : une requête, une réponse
//! complète, jamais de reprise (REQ-MODEL-007, REQ-MODEL-015).
//!
//! Cette frontière est volontairement minimale : elle ne reprend rien sur un 429 et ne classe
//! aucun refus 4xx. Tout statut non 2xx, toute réponse inexploitable, tronquée ou hors bornes
//! rend une issue inconnue, jamais un succès ni un échec certain. La reprise bornée et le
//! classement certain / inconnu des réponses appartiennent à l'échange commun de la crate.

use std::collections::BTreeMap;
use std::time::Duration;

use reqwest::header::HeaderValue;
use unleash_domain::Sha256Digest;
use unleash_protocol::{
    canonical_sha256,
    provider_probe::{ProbeUsage, REMOTE_PROBE_MAX_RESPONSE_BYTES, RemoteProbeDialect},
};

use crate::StreamError;
use crate::anthropic::{AnthropicOutcome, AnthropicStream};
use crate::anthropic_transport::ANTHROPIC_VERSION;
use crate::openai::{OpenAiOutcome, OpenAiStream};
use crate::transport::https_client_builder;

use super::ProbeTlsRoots;

/// L'échange n'a pas établi d'issue certaine ; l'effet reste à réconcilier.
#[derive(Debug)]
pub(super) struct Unknown;

/// Ce que l'échange a réellement observé lorsqu'il se termine ; jamais la réponse elle-même.
pub(super) struct Exchanged {
    /// Empreinte du corps HTTP borné effectivement reçu.
    pub(super) body_digest: Sha256Digest,
    /// Empreinte canonique de l'issue décodée.
    pub(super) outcome_digest: Sha256Digest,
    /// Usage rapporté par le fournisseur ; `None` quand il ne l'a pas rapporté.
    pub(super) usage: Option<ProbeUsage>,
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
    /// En-tête d'authentification du dialecte, marqué sensible.
    pub(super) credential: HeaderValue,
    /// Délai d'établissement de la connexion, en millisecondes.
    pub(super) connect_ms: u64,
    /// Délai de l'échange entier, en millisecondes.
    pub(super) total_ms: u64,
}

/// Échange unique vers la route autorisée : aucun proxy, aucune redirection suivie, aucun essai
/// renouvelé, borné par le temps restant, les bornes de l'admission et la taille de réponse.
pub(super) async fn exchange(
    frozen: FrozenExchange<'_>,
    remaining_ms: u64,
    roots: &ProbeTlsRoots,
) -> Result<Exchanged, Unknown> {
    let FrozenExchange {
        url,
        dialect,
        body,
        credential,
        connect_ms,
        total_ms,
    } = frozen;
    let client = roots
        .apply(
            https_client_builder(remaining_ms.min(total_ms))
                .connect_timeout(Duration::from_millis(connect_ms)),
        )
        .build()
        .map_err(|_| Unknown)?;
    let request = client
        .post(url.clone())
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_vec());
    let request = match dialect {
        RemoteProbeDialect::OpenaiResponses => {
            request.header(reqwest::header::AUTHORIZATION, credential)
        }
        RemoteProbeDialect::AnthropicMessages => request
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("x-api-key", credential),
    };
    // Une redirection n'est jamais suivie : le client la refuse et son issue reste inconnue.
    let mut response = request.send().await.map_err(|_| Unknown)?;
    if !response.status().is_success() {
        return Err(Unknown);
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
        return Err(Unknown);
    }
    let mut decoder = Decoder::new(dialect).map_err(|_| Unknown)?;
    let mut received = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Unknown)? {
        if received.len().saturating_add(chunk.len()) > REMOTE_PROBE_MAX_RESPONSE_BYTES {
            return Err(Unknown);
        }
        decoder.push(&chunk).map_err(|_| Unknown)?;
        received.extend_from_slice(&chunk);
    }
    let (outcome_digest, usage) = decoder.finish().map_err(|_| Unknown)?;
    Ok(Exchanged {
        body_digest: Sha256Digest::from_bytes(&received),
        outcome_digest,
        usage,
    })
}

/// Usage rapporté par un flux Responses ; `None` quand le fournisseur n'en a pas rapporté.
fn responses_usage(outcome: &OpenAiOutcome) -> Option<ProbeUsage> {
    let usage = match outcome {
        OpenAiOutcome::Success { usage, .. }
        | OpenAiOutcome::Refusal { usage, .. }
        | OpenAiOutcome::Truncated { usage }
        | OpenAiOutcome::InvalidSchema { usage } => usage.as_ref()?,
    };
    Some(ProbeUsage {
        input: Some(usage.input),
        cached_input: usage.cache,
        cache_write: usage.cache_write,
        output: Some(usage.output),
        reasoning: usage.reasoning,
    })
}

/// Compteurs d'un flux Messages ; absents quand le fournisseur ne les a pas rapportés.
/// Ce dialecte ne rapporte pas de compteur de raisonnement : il reste absent, jamais zéro.
fn messages_usage(outcome: &AnthropicOutcome) -> ProbeUsage {
    let usage = match outcome {
        AnthropicOutcome::Success { usage, .. }
        | AnthropicOutcome::Refusal { usage, .. }
        | AnthropicOutcome::Truncated { usage, .. }
        | AnthropicOutcome::InvalidSchema { usage, .. } => usage,
    };
    ProbeUsage {
        input: usage.input,
        cached_input: usage.cache_read,
        cache_write: usage.cache_creation,
        output: usage.output,
        reasoning: None,
    }
}

/// Décodeur borné du dialecte de la sonde.
enum Decoder {
    Responses(OpenAiStream),
    Messages(AnthropicStream),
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
        }
    }

    fn push(&mut self, bytes: &[u8]) -> Result<(), StreamError> {
        match self {
            Self::Responses(stream) => stream.push(bytes),
            Self::Messages(stream) => stream.push(bytes),
        }
    }

    /// Issue finie de la réponse : son empreinte canonique et l'usage rapporté. Une réponse
    /// sans issue finie est une issue inconnue.
    fn finish(&mut self) -> Result<(Sha256Digest, Option<ProbeUsage>), Unknown> {
        let decoded = match self {
            Self::Responses(stream) => stream
                .finish()
                .map_err(|_| Unknown)?
                .map(|outcome| {
                    (
                        crate::transport::output_value(&outcome),
                        responses_usage(&outcome),
                    )
                }),
            Self::Messages(stream) => stream
                .finish()
                .map_err(|_| Unknown)?
                .map(|outcome| {
                    (
                        crate::anthropic_transport::output_value(&outcome),
                        Some(messages_usage(&outcome)),
                    )
                }),
        };
        let (value, usage) = decoded.ok_or(Unknown)?;
        canonical_sha256(&value)
            .map(|digest| (digest, usage))
            .map_err(|_| Unknown)
    }
}
