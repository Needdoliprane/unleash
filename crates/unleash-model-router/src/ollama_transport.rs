// SPDX-License-Identifier: Apache-2.0
//! Single authorized native Ollama Chat exchange. The caller retains ownership
//! of admission, placement evidence and final resource disposition.

mod show;
pub use show::{OllamaShowError, OllamaShowVerification, verify_local_ollama_show};

use crate::MAX_TOOLS;
use crate::connect_transport::{
    FrozenConnectRequest, OwnedLoopbackPeer, SystemResolver, resolve_loopback_peer,
};
use crate::conversation_transport::{ConversationLimits, timing::PhaseClock};
use crate::inventory_transport::http::{read_ndjson_body, read_ndjson_body_observed};
use crate::ollama::{OllamaNativeDurations, OllamaOutcome, OllamaStream};
use crate::transport::{BrokerDispatch, ProfileRef};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
#[cfg(test)]
use tokio::io::DuplexStream;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::Instant;
use unleash_action_broker::{
    ActionBrokerError, ActionExecutionFailure, ActionExecutionResult, ActionExecutorPort,
    ActionIntent, ActionReceipt, AuthorizationDecision, BoxFuture, EffectsClass, ExecutorKind,
    NormalizedResourceRef, ResolvedSecret, SleepPort, SystemClockAndTimer,
};
use unleash_domain::{
    ActionId, ActionState, ClockPort, DataLocality, DispatchId, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    canonical_sha256, canonicalize_to_vec, parse_json_value_strict,
    provider_probe::{
        OLLAMA_CHAT_MAX_RESPONSE_BYTES, OllamaChatPlacement, OllamaChatRequestBinding,
        admitted_ollama_chat_digest, ollama_chat_body,
    },
};

const MAX_BODY: usize = 65_536;
const MANAGED_PROVIDER_PROBE_VERB: &str = "model.provider_probe";

/// Broker verb for a native chat request.
pub const OLLAMA_CHAT_VERB: &str = "model.ollama.chat";

/// Caller-provided limits for one generation probe.
#[derive(Debug, Clone, Copy)]
pub struct OllamaChatLimits {
    /// Maximum time to establish the verified channel, in milliseconds.
    pub connect_ms: u64,
    /// Maximum generation time in milliseconds, starting when the verified
    /// channel is ready (REQ-MODEL-016).
    pub total_ms: u64,
    /// Maximum generated tokens.
    pub output_tokens: u64,
}

/// Failure detected before a usable broker result was obtained.
#[derive(Debug, thiserror::Error)]
pub enum OllamaChatError {
    /// Invalid request or action binding.
    #[error("invalid Ollama Chat request")]
    InvalidRequest,
    /// Unable to build the canonical identity.
    #[error("Ollama Chat digest unavailable")]
    DigestUnavailable,
    /// The result could not be obtained (outcome uncertain).
    #[error("Ollama Chat result unavailable")]
    Unavailable,
    /// Definite pre-send or server-rejected failure with no unrecorded generation effect (`F-RES-01`).
    #[error("Ollama Chat confirmed failure without effect: {0}")]
    ConfirmedNoEffect(String),
}

/// Canal mémoire dont l'établissement peut être piloté par le temps simulé.
#[cfg(test)]
pub(crate) type FixtureChannelFuture = BoxFuture<'static, Result<DuplexStream, OllamaChatError>>;

/// Immutable native chat request bound to an expected loopback process.
pub struct FrozenOllamaChatRequest {
    target: FrozenConnectRequest,
    model: String,
    body: Vec<u8>,
    body_digest: Sha256Digest,
    connect_ms: u64,
    generation_ms: u64,
    digest: Sha256Digest,
    placement_expiry: Option<TimestampMs>,
    conversation_limits: Option<ConversationLimits>,
    decoder: Mutex<Option<OllamaStream>>,
}

impl fmt::Debug for FrozenOllamaChatRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FrozenOllamaChatRequest")
            .finish_non_exhaustive()
    }
}

impl FrozenOllamaChatRequest {
    /// Freeze explicit conversational history using a real admitted local placement.
    ///
    /// The caller must obtain placement evidence from the application authority and
    /// the peer identity from its OS process owner. No probe prompt is substituted.
    /// The verified socket path rechecks the actual process before transmitting.
    /// # Errors
    /// Rejects invalid history, limits, peer identity, canonical body or placement.
    pub fn from_conversation(
        placement: &OllamaChatPlacement,
        profile: ProfileRef,
        peer: OwnedLoopbackPeer,
        model: &str,
        history: &crate::conversation_transport::ConversationHistory,
        limits: crate::conversation_transport::ConversationLimits,
    ) -> Result<Self, OllamaChatError> {
        limits
            .validate()
            .map_err(|_| OllamaChatError::InvalidRequest)?;
        let native = peer.process_identity();
        if placement.process_id != native.pid
            || placement.boot_identity != native.boot_identity.as_str()
            || placement.process_start_identity != native.start_identity.as_str()
        {
            return Err(OllamaChatError::InvalidRequest);
        }
        let body = history
            .ollama_body(model, limits)
            .map_err(|_| OllamaChatError::InvalidRequest)?;
        let body = canonicalize_to_vec(&body).map_err(|_| OllamaChatError::DigestUnavailable)?;
        let mut request = Self::freeze(
            &placement.endpoint,
            profile,
            peer,
            model,
            OllamaChatLimits {
                connect_ms: limits.connect_ms,
                total_ms: limits.total_ms,
                output_tokens: limits.output_tokens,
            },
            body,
            BTreeMap::new(),
        )?;
        request.digest = canonical_sha256(&json!({
            "schema":"unleash.ollama_conversation.v1",
            "native_request_digest":request.digest,
            "limits":limits
        }))
        .map_err(|_| OllamaChatError::DigestUnavailable)?;
        request.digest = admitted_ollama_chat_digest(request.digest, placement)
            .map_err(|_| OllamaChatError::DigestUnavailable)?;
        request.placement_expiry = Some(placement.valid_until_ms);
        request.conversation_limits = Some(limits);
        Ok(request)
    }

    /// Exact canonical body, without process or secret material.
    /// # Errors
    /// Returns an error if frozen canonical bytes cannot be decoded.
    pub fn request_body(&self) -> Result<Value, OllamaChatError> {
        serde_json::from_slice(&self.body).map_err(|_| OllamaChatError::InvalidRequest)
    }

    /// Freeze a request for the placement selected by a durable admission.
    /// The caller obtains the peer from the managed process owner and the
    /// placement from the Store. The binding does not grant a dispatch permit.
    /// # Errors
    /// Rejects incompatible request, endpoint or process inputs.
    pub fn from_admitted_body(
        placement: &OllamaChatPlacement,
        profile: ProfileRef,
        peer: OwnedLoopbackPeer,
        model: &str,
        limits: OllamaChatLimits,
        body: Vec<u8>,
        expected_body_hash: Sha256Digest,
    ) -> Result<Self, OllamaChatError> {
        let native = peer.process_identity();
        if placement.process_id != native.pid
            || placement.boot_identity != native.boot_identity.as_str()
            || placement.process_start_identity != native.start_identity.as_str()
        {
            return Err(OllamaChatError::InvalidRequest);
        }
        let mut request = Self::from_published_body(
            &placement.endpoint,
            profile,
            peer,
            model,
            limits,
            body,
            expected_body_hash,
        )?;
        request.digest = admitted_ollama_chat_digest(request.digest, placement)
            .map_err(|_| OllamaChatError::DigestUnavailable)?;
        request.placement_expiry = Some(placement.valid_until_ms);
        Ok(request)
    }

    /// Use a canonical body previously published by the Store for a text probe.
    /// The caller supplies the expected hash from the durable probe context.
    ///
    /// # Errors
    /// Rejects unsupported input or a body divergent from its frozen identity.
    pub fn from_published_body(
        endpoint: &str,
        profile: ProfileRef,
        peer: OwnedLoopbackPeer,
        model: &str,
        limits: OllamaChatLimits,
        body: Vec<u8>,
        expected_body_hash: Sha256Digest,
    ) -> Result<Self, OllamaChatError> {
        if !(1..=512).contains(&limits.output_tokens)
            || body.is_empty()
            || body.len() > MAX_BODY
            || Sha256Digest::from_bytes(&body) != expected_body_hash
        {
            return Err(OllamaChatError::InvalidRequest);
        }
        let encoded = std::str::from_utf8(&body).map_err(|_| OllamaChatError::InvalidRequest)?;
        let document =
            parse_json_value_strict(encoded).map_err(|_| OllamaChatError::InvalidRequest)?;
        let prompt = document
            .pointer("/messages/0/content")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .ok_or(OllamaChatError::InvalidRequest)?;
        let contracts = BTreeMap::new();
        let canonical = canonicalize_to_vec(&ollama_chat_body(
            model,
            prompt,
            limits.output_tokens,
            &contracts,
        ))
        .map_err(|_| OllamaChatError::DigestUnavailable)?;
        if canonical != body {
            return Err(OllamaChatError::InvalidRequest);
        }
        Self::freeze(endpoint, profile, peer, model, limits, body, contracts)
    }

    /// Freeze one local native chat request.
    ///
    /// # Errors
    /// Rejects invalid endpoints, bounds and input.
    pub fn new(
        endpoint: &str,
        profile: ProfileRef,
        peer: OwnedLoopbackPeer,
        model: &str,
        prompt: &str,
        limits: OllamaChatLimits,
        contracts: BTreeMap<String, Value>,
    ) -> Result<Self, OllamaChatError> {
        if !(1..=512).contains(&limits.output_tokens)
            || contracts.len() > MAX_TOOLS
            || prompt.trim().is_empty()
            || prompt.len() > MAX_BODY
        {
            return Err(OllamaChatError::InvalidRequest);
        }
        let body = canonicalize_to_vec(&ollama_chat_body(
            model,
            prompt,
            limits.output_tokens,
            &contracts,
        ))
        .map_err(|_| OllamaChatError::DigestUnavailable)?;
        if body.len() > MAX_BODY {
            return Err(OllamaChatError::InvalidRequest);
        }
        Self::freeze(endpoint, profile, peer, model, limits, body, contracts)
    }

    fn freeze(
        endpoint: &str,
        profile: ProfileRef,
        peer: OwnedLoopbackPeer,
        model: &str,
        limits: OllamaChatLimits,
        body: Vec<u8>,
        contracts: BTreeMap<String, Value>,
    ) -> Result<Self, OllamaChatError> {
        let url = reqwest::Url::parse(endpoint).map_err(|_| OllamaChatError::InvalidRequest)?;
        if url.scheme() != "http"
            || url.path() != "/api/chat"
            || !(1..=4096).contains(&limits.output_tokens)
            || !(1..=limits.total_ms).contains(&limits.connect_ms)
            || body.len() > crate::transport::MAX_EXPLICIT_BODY
        {
            return Err(OllamaChatError::InvalidRequest);
        }
        let body_digest = Sha256Digest::from_bytes(&body);
        let request_digest = OllamaChatRequestBinding {
            endpoint: url.as_str(),
            profile_id: &profile.id,
            profile_version: profile.version,
            profile_digest: profile.digest,
            connect_ms: limits.connect_ms,
            total_ms: limits.total_ms,
            body_digest,
        }
        .digest()
        .map_err(|_| OllamaChatError::DigestUnavailable)?;
        let digest = peer
            .bind_digest(request_digest)
            .map_err(|_| OllamaChatError::DigestUnavailable)?;
        // REQ-MODEL-016 : la cible de connexion porte le seul délai de connexion.
        // Le délai de génération démarre quand le canal est qualifié.
        let target =
            FrozenConnectRequest::new_owned_loopback(endpoint, profile, limits.connect_ms, peer)
                .map_err(|_| OllamaChatError::InvalidRequest)?;
        let decoder =
            OllamaStream::new(model, contracts).map_err(|_| OllamaChatError::InvalidRequest)?;
        Ok(Self {
            target,
            model: model.to_owned(),
            body,
            body_digest,
            connect_ms: limits.connect_ms,
            generation_ms: limits.total_ms,
            digest,
            placement_expiry: None,
            conversation_limits: None,
            decoder: Mutex::new(Some(decoder)),
        })
    }

    /// Native transport digest, also used by the direct chat broker intent.
    pub const fn payload_digest(&self) -> Sha256Digest {
        self.digest
    }

    /// Model and endpoint resources for the broker intent.
    pub fn resources(&self) -> Vec<NormalizedResourceRef> {
        vec![
            NormalizedResourceRef::ModelTarget {
                provider: "ollama".into(),
                model_id: self.model.clone(),
                locality: DataLocality::LocalOnly,
            },
            self.target.resource(),
        ]
    }
}

/// Exact attribution of a completed HTTP body.
#[derive(Debug, Clone)]
pub struct OllamaChatObservation {
    /// Action owning the exchange.
    pub action_id: ActionId,
    /// Physical dispatch.
    pub dispatch_id: DispatchId,
    /// Digest of the authorized request.
    pub request_digest: Sha256Digest,
    /// Digest of the bounded HTTP body.
    pub response_digest: Sha256Digest,
    /// Canonical digest of the observed outcome.
    pub outcome_digest: Sha256Digest,
    /// Native timing counters reported by Ollama on the terminal frame (F012-R05).
    pub durations: Option<OllamaNativeDurations>,
    /// Local time at which the response was observed.
    pub observed_at_ms: TimestampMs,
}

/// Adopts the observation and outcome before broker success is published.
pub trait OllamaChatObservationPort: Send + Sync {
    /// Acknowledge exact adoption or preserve an unknown outcome.
    fn persist<'a>(
        &'a self,
        observation: &'a OllamaChatObservation,
        outcome: &'a OllamaOutcome,
    ) -> BoxFuture<'a, Result<(), OllamaChatError>>;
}

/// Output admitted for release by the exact broker receipt.
pub struct OllamaChatResult {
    /// Bound observation.
    pub observation: OllamaChatObservation,
    /// Decoded native result.
    pub outcome: OllamaOutcome,
}

/// Broker receipt and optionally released output.
pub struct OllamaChatExecution {
    /// Broker response to this attempt.
    pub receipt: Result<ActionReceipt, ActionBrokerError>,
    /// Output after successful adoption and receipt verification.
    pub result: Option<OllamaChatResult>,
}

/// Identity supplied to the owner of the managed dispatch permit after the broker commits.
#[derive(Debug)]
pub struct ManagedOllamaDispatch {
    action_id: ActionId,
    dispatch_id: DispatchId,
    request_digest: Sha256Digest,
}

impl ManagedOllamaDispatch {
    /// Action recorded by the broker.
    #[must_use]
    pub const fn action_id(&self) -> ActionId {
        self.action_id
    }

    /// Dispatch recorded by the broker.
    #[must_use]
    pub const fn dispatch_id(&self) -> DispatchId {
        self.dispatch_id
    }

    /// Native digest bound to the admitted body and exact placement.
    #[must_use]
    pub const fn request_digest(&self) -> Sha256Digest {
        self.request_digest
    }
}

type TakeManagedPermit<'a> =
    Box<dyn FnOnce(ManagedOllamaDispatch) -> Result<(), OllamaChatError> + Send + 'a>;

enum ExecutionRoute<'a> {
    Chat,
    Managed(Mutex<Option<TakeManagedPermit<'a>>>),
}

impl ExecutionRoute<'_> {
    fn intent_binding(&self, request: &FrozenOllamaChatRequest) -> (&'static str, Sha256Digest) {
        match self {
            Self::Chat => (OLLAMA_CHAT_VERB, request.digest),
            Self::Managed(_) => (MANAGED_PROVIDER_PROBE_VERB, request.body_digest),
        }
    }

    fn take_permit(&self, dispatch: ManagedOllamaDispatch) -> Result<(), OllamaChatError> {
        let Self::Managed(permit) = self else {
            return Ok(());
        };
        let take = permit
            .lock()
            .map_err(|_| OllamaChatError::Unavailable)?
            .take()
            .ok_or(OllamaChatError::Unavailable)?;
        take(dispatch)
    }
}

/// Canal HTTP/1.1 déjà établi : socket loopback vérifié, ou son double de test.
enum Channel {
    Tcp(TcpStream),
    #[cfg(test)]
    Duplex(DuplexStream),
}

impl AsyncRead for Channel {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(socket) => Pin::new(socket).poll_read(cx, buf),
            #[cfg(test)]
            Self::Duplex(stream) => Pin::new(stream).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Channel {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Tcp(socket) => Pin::new(socket).poll_write(cx, buf),
            #[cfg(test)]
            Self::Duplex(stream) => Pin::new(stream).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(socket) => Pin::new(socket).poll_flush(cx),
            #[cfg(test)]
            Self::Duplex(stream) => Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(socket) => Pin::new(socket).poll_shutdown(cx),
            #[cfg(test)]
            Self::Duplex(stream) => Pin::new(stream).poll_shutdown(cx),
        }
    }
}

struct Executor<'a> {
    request: FrozenOllamaChatRequest,
    route: ExecutionRoute<'a>,
    action: ActionId,
    clock: Arc<dyn ClockPort>,
    /// Minuteur de génération à partir du canal qualifié.
    timer: Arc<dyn SleepPort>,
    port: &'a dyn OllamaChatObservationPort,
    stage: Mutex<Option<OllamaChatResult>>,
    /// Double de test substitué au socket loopback vérifié.
    #[cfg(test)]
    fixture: Mutex<Option<FixtureChannelFuture>>,
}

impl Executor<'_> {
    /// Échéance d'autorisation du dispatch : la plus proche de l'action et de
    /// la décision. Elle borne l'échange entier.
    fn authority_expiry(intent: &ActionIntent, decision: &AuthorizationDecision) -> TimestampMs {
        decision.expiry.map_or(intent.action_deadline, |expiry| {
            expiry.min(intent.action_deadline)
        })
    }

    /// L'autorisation du dispatch est encore vivante.
    fn authorized(&self, intent: &ActionIntent, decision: &AuthorizationDecision) -> bool {
        self.clock.now_ms() < Self::authority_expiry(intent, decision)
    }

    /// La preuve de placement est fraîche (REQ-MODEL-015). Elle conditionne
    /// l'établissement du canal, où l'identité du pair est vérifiée. Le writer
    /// la publie pour le délai de connexion ; elle ne borne donc pas la
    /// génération engagée sur le canal ainsi vérifié, dont le bail reste réconcilié
    /// par le writer.
    fn placed(&self) -> bool {
        self.request
            .placement_expiry
            .is_none_or(|expiry| self.clock.now_ms() < expiry)
    }

    /// Le canal peut être établi : placement frais et autorisation vivante.
    fn live(&self, intent: &ActionIntent, decision: &AuthorizationDecision) -> bool {
        self.placed() && self.authorized(intent, decision)
    }

    /// Autorisation restante, commune à la connexion et à la génération.
    fn remaining_authority_ms(
        &self,
        intent: &ActionIntent,
        decision: &AuthorizationDecision,
    ) -> Option<u64> {
        Self::authority_expiry(intent, decision)
            .as_i64()
            .checked_sub(self.clock.now_ms().as_i64())
            .and_then(|remaining| u64::try_from(remaining).ok())
            .filter(|remaining| *remaining > 0)
    }

    fn bound(
        &self,
        intent: &ActionIntent,
        decision: &AuthorizationDecision,
        secrets: &[ResolvedSecret],
    ) -> bool {
        let (verb, payload_digest) = self.route.intent_binding(&self.request);
        intent.action_id == self.action
            && decision.action_id == self.action
            && intent.verb == verb
            && intent.effects_class == EffectsClass::ModelDispatch
            && intent.payload_digest == payload_digest
            && decision.payload_digest == payload_digest
            && intent.scope_revision == decision.scope_revision
            && intent.policy_revision == decision.policy_revision
            && decision.executor == ExecutorKind::Unleash
            && intent.resource_refs == self.request.resources()
            && intent.secret_refs.is_empty()
            && secrets.is_empty()
            && self.authorized(intent, decision)
            // The managed writer records an expired placement against the committed dispatch.
            && (matches!(&self.route, ExecutionRoute::Managed(_)) || self.placed())
    }

    /// Établit le canal : socket loopback vérifié dans le produit, double de
    /// test lorsqu'un canal est substitué à la vérification native.
    async fn channel(
        &self,
        connect_deadline: Instant,
        live: &(dyn Fn() -> bool + Sync),
    ) -> Result<Channel, OllamaChatError> {
        #[cfg(test)]
        {
            let fixture = self
                .fixture
                .lock()
                .map_err(|_| OllamaChatError::Unavailable)?
                .take();
            if let Some(channel) = fixture {
                let stream = tokio::time::timeout_at(connect_deadline, channel)
                    .await
                    .map_err(|_| OllamaChatError::Unavailable)??;
                if !live() || Instant::now() >= connect_deadline {
                    return Err(OllamaChatError::Unavailable);
                }
                return Ok(Channel::Duplex(stream));
            }
        }
        let target = &self.request.target;
        let socket = tokio::time::timeout_at(connect_deadline, async {
            let peer = resolve_loopback_peer(target, &SystemResolver).await?;
            target.open_socket(peer, connect_deadline, live).await
        })
        .await
        .map_err(|_| OllamaChatError::Unavailable)?
        .map_err(|_| OllamaChatError::ConfirmedNoEffect(String::from("ollama_connect_failed")))?;
        if !live() || Instant::now() >= connect_deadline {
            return Err(OllamaChatError::Unavailable);
        }
        Ok(Channel::Tcp(socket))
    }

    /// Transfère la requête sur le canal établi, normalise la réponse et fait
    /// adopter l'observation. Une réponse incomplète n'est jamais un résultat.
    async fn transfer(
        &self,
        dispatch_id: DispatchId,
        can_send: &(dyn Fn() -> bool + Sync),
        live: &(dyn Fn() -> bool + Sync),
        mut channel: Channel,
        mut decoder: OllamaStream,
        phase: Option<&PhaseClock>,
    ) -> Result<OllamaChatResult, OllamaChatError> {
        let head = format!(
            "POST /api/chat HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nAccept: application/x-ndjson\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
            self.request.target.http_authority(),
            self.request.body.len()
        );
        let mut wire = head.into_bytes();
        wire.extend_from_slice(&self.request.body);
        if !can_send() || !live() {
            return Err(OllamaChatError::ConfirmedNoEffect(String::from(
                "ollama_connect_deadline_before_send",
            )));
        }
        channel
            .write_all(&wire)
            .await
            .map_err(|_| OllamaChatError::Unavailable)?;
        let bytes = if let Some(clock) = phase {
            let mut observer = |chunk: &[u8]| {
                use crate::inventory_transport::InventoryError;
                clock
                    .ensure_live()
                    .map_err(|()| InventoryError::Unavailable)?;
                decoder
                    .push(chunk)
                    .map_err(|_| InventoryError::InvalidResponse)?;
                if decoder.observed_content() {
                    clock
                        .content_observed()
                        .map_err(|()| InventoryError::Unavailable)?;
                }
                clock
                    .ensure_live()
                    .map_err(|()| InventoryError::Unavailable)
            };
            read_ndjson_body_observed(&mut channel, OLLAMA_CHAT_MAX_RESPONSE_BYTES, &mut observer)
                .await
        } else {
            read_ndjson_body(&mut channel, OLLAMA_CHAT_MAX_RESPONSE_BYTES).await
        }
        .map_err(|err| match err {
            crate::inventory_transport::http::NdjsonReadError::HttpError(code) => {
                OllamaChatError::ConfirmedNoEffect(format!("ollama_http_error_{code}"))
            }
            crate::inventory_transport::http::NdjsonReadError::Other(_) => {
                OllamaChatError::Unavailable
            }
        })?;
        channel
            .shutdown()
            .await
            .map_err(|_| OllamaChatError::Unavailable)?;
        drop(channel);
        if phase.is_none() {
            decoder
                .push(&bytes)
                .map_err(|_| OllamaChatError::Unavailable)?;
        }
        let outcome = decoder.finish().map_err(|_| OllamaChatError::Unavailable)?;
        if matches!(outcome, OllamaOutcome::Failed { .. }) {
            return Err(OllamaChatError::ConfirmedNoEffect(String::from(
                "ollama_generation_failed",
            )));
        }
        let response_digest = Sha256Digest::from_bytes(&bytes);
        let outcome_digest = canonical_sha256(&json!({
            "schema":"unleash.ollama_chat_observation.v1","action_id":self.action,
            "dispatch_id":dispatch_id,"request_digest":self.request.digest,
            "response_digest":response_digest,"outcome":outcome
        }))
        .map_err(|_| OllamaChatError::DigestUnavailable)?;
        let observation = OllamaChatObservation {
            action_id: self.action,
            dispatch_id,
            request_digest: self.request.digest,
            response_digest,
            outcome_digest,
            durations: outcome.durations(),
            observed_at_ms: self.clock.now_ms(),
        };
        if !live() {
            return Err(OllamaChatError::Unavailable);
        }
        if let Some(clock) = phase {
            clock
                .ensure_live()
                .map_err(|()| OllamaChatError::Unavailable)?;
        }
        self.port.persist(&observation, &outcome).await?;
        if let Some(clock) = phase {
            clock
                .ensure_live()
                .map_err(|()| OllamaChatError::Unavailable)?;
        }
        Ok(OllamaChatResult {
            observation,
            outcome,
        })
    }

    /// Échange unique : établir le canal sur un placement frais, puis générer
    /// sous la seule autorisation du dispatch et le délai de génération.
    async fn exchange(
        &self,
        dispatch_id: DispatchId,
        intent: &ActionIntent,
        decision: &AuthorizationDecision,
        authority_deadline: Instant,
        decoder: OllamaStream,
    ) -> Result<(OllamaChatResult, Option<Instant>), OllamaChatError> {
        let total_deadline = if let Some(limits) = self.request.conversation_limits {
            authority_deadline.min(Instant::now() + Duration::from_millis(limits.total_ms))
        } else {
            authority_deadline
        };
        let connect_deadline =
            total_deadline.min(Instant::now() + Duration::from_millis(self.request.connect_ms));
        let can_send = || self.live(intent, decision) && Instant::now() < connect_deadline;
        if !can_send() {
            return Err(OllamaChatError::Unavailable);
        }
        let channel = self.channel(connect_deadline, &can_send).await?;
        if let Some(limits) = self.request.conversation_limits {
            // No load-complete event exists on this channel. Until validated text,
            // load and first-content ceilings conservatively bound the same interval.
            let phase = PhaseClock::new(limits, total_deadline)
                .map_err(|()| OllamaChatError::Unavailable)?;
            let generate = || self.authorized(intent, decision) && phase.ensure_live().is_ok();
            let transfer = self.transfer(
                dispatch_id,
                &can_send,
                &generate,
                channel,
                decoder,
                Some(&phase),
            );
            let observed = phase
                .bound(transfer)
                .await
                .map_err(|()| OllamaChatError::Unavailable)??;
            let deadline = phase
                .deadline()
                .map_err(|()| OllamaChatError::Unavailable)?;
            return Ok((observed, Some(deadline)));
        }

        // REQ-MODEL-016 : le canal qualifié ouvre le budget propre à la génération.
        let generation_start = Instant::now();
        let generation_window = Duration::from_millis(
            self.remaining_authority_ms(intent, decision)
                .ok_or(OllamaChatError::Unavailable)?
                .min(self.request.generation_ms),
        );
        let generation_deadline = generation_start
            .checked_add(generation_window)
            .ok_or(OllamaChatError::Unavailable)?
            .min(authority_deadline);
        let generate = || self.authorized(intent, decision) && Instant::now() < generation_deadline;
        let transfer = self.transfer(dispatch_id, &can_send, &generate, channel, decoder, None);
        let observed = tokio::select! {
            biased;
            () = self.timer.sleep(generation_window) => return Err(OllamaChatError::Unavailable),
            result = transfer => result?,
        };
        if !generate() {
            return Err(OllamaChatError::Unavailable);
        }
        Ok((observed, None))
    }
}

impl ActionExecutorPort for Executor<'_> {
    fn execute_action<'a>(
        &'a self,
        dispatch_id: DispatchId,
        intent: &'a ActionIntent,
        decision: &'a AuthorizationDecision,
        secrets: &'a [ResolvedSecret],
    ) -> BoxFuture<'a, Result<ActionExecutionResult, ActionExecutionFailure>> {
        Box::pin(async move {
            if !self.bound(intent, decision, secrets) {
                return Err(ActionExecutionFailure::ConfirmedFailureNoEffect {
                    dispatch_id,
                    reason: "ollama_chat_binding_rejected".into(),
                });
            }
            self.route
                .take_permit(ManagedOllamaDispatch {
                    action_id: self.action,
                    dispatch_id,
                    request_digest: self.request.digest,
                })
                .map_err(|_| ActionExecutionFailure::ConfirmedFailureNoEffect {
                    dispatch_id,
                    reason: "ollama_chat_managed_permit_unavailable".into(),
                })?;
            let unknown = || ActionExecutionFailure::OutcomeUnknown {
                dispatch_id,
                reason: "ollama_chat_outcome_unknown".into(),
            };
            let decoder = self
                .request
                .decoder
                .lock()
                .map_err(|_| unknown())?
                .take()
                .ok_or_else(unknown)?;
            let window = self
                .remaining_authority_ms(intent, decision)
                .ok_or_else(unknown)?;
            let authority_deadline = Instant::now()
                .checked_add(Duration::from_millis(window))
                .ok_or_else(unknown)?;
            let (observed, phase_deadline) = Box::pin(tokio::time::timeout_at(
                authority_deadline,
                self.exchange(dispatch_id, intent, decision, authority_deadline, decoder),
            ))
            .await
            .map_err(|_| unknown())?
            .map_err(|err| match err {
                OllamaChatError::ConfirmedNoEffect(reason) => {
                    ActionExecutionFailure::ConfirmedFailureNoEffect {
                        dispatch_id,
                        reason,
                    }
                }
                _ => unknown(),
            })?;
            if !self.authorized(intent, decision)
                || Instant::now() >= authority_deadline
                || phase_deadline.is_some_and(|deadline| Instant::now() >= deadline)
            {
                return Err(unknown());
            }
            let execution = ActionExecutionResult {
                dispatch_id,
                provider_request_id: None,
                output_digest: observed.observation.outcome_digest,
                observed_at_ms: observed.observation.observed_at_ms,
            };
            *self.stage.lock().map_err(|_| unknown())? = Some(observed);
            // Staging is private; only a still-live executor result may become
            // the broker's success receipt, even if finalization consumed time.
            if !self.authorized(intent, decision)
                || Instant::now() >= authority_deadline
                || phase_deadline.is_some_and(|deadline| Instant::now() >= deadline)
            {
                return Err(unknown());
            }
            Ok(execution)
        })
    }
}

/// Execute a frozen request through the caller's broker.
///
/// # Errors
/// Returns an error for a mismatched intent or unavailable staging.
pub async fn execute(
    request: FrozenOllamaChatRequest,
    dispatch: BrokerDispatch<'_>,
    port: &dyn OllamaChatObservationPort,
) -> Result<OllamaChatExecution, OllamaChatError> {
    execute_inner(
        request,
        dispatch,
        port,
        ExecutionRoute::Chat,
        #[cfg(test)]
        None,
        Arc::new(SystemClockAndTimer::new()),
    )
    .await
}

/// Send an admitted Ollama request through the managed probe's broker and journal.
///
/// Use the local broker whose journal commits the managed transport marker. Its permit
/// owner must take the exact live Store permit when `take_permit` receives the committed
/// identity, and retain it for observation. The callback runs once before opening a
/// channel and uses only the permit already handed off by the journal.
///
/// # Errors
/// Rejects a missing admission binding, a mismatched intent or unavailable staging.
/// A failure to take the exact permit is reported by the broker before any send.
///
/// # Cancellation safety
/// After the dispatch commit, cancellation requires reconciliation before another attempt.
pub async fn execute_managed<'a>(
    request: FrozenOllamaChatRequest,
    dispatch: BrokerDispatch<'_>,
    port: &'a dyn OllamaChatObservationPort,
    take_permit: impl FnOnce(ManagedOllamaDispatch) -> Result<(), OllamaChatError> + Send + 'a,
) -> Result<OllamaChatExecution, OllamaChatError> {
    execute_inner(
        request,
        dispatch,
        port,
        ExecutionRoute::Managed(Mutex::new(Some(Box::new(take_permit)))),
        #[cfg(test)]
        None,
        Arc::new(SystemClockAndTimer::new()),
    )
    .await
}

/// Exécute sur un canal déjà établi, substitué à la vérification native du
/// socket, avec les minuteurs déterministes de la fixture.
#[cfg(test)]
pub(crate) async fn execute_fixture(
    request: FrozenOllamaChatRequest,
    dispatch: BrokerDispatch<'_>,
    port: &dyn OllamaChatObservationPort,
    channel: FixtureChannelFuture,
    timer: Arc<dyn SleepPort>,
) -> Result<OllamaChatExecution, OllamaChatError> {
    execute_inner(
        request,
        dispatch,
        port,
        ExecutionRoute::Chat,
        Some(channel),
        timer,
    )
    .await
}

/// Exécute la route managée sur le même double de canal que le chat direct.
#[cfg(test)]
pub(crate) async fn execute_managed_fixture<'a>(
    request: FrozenOllamaChatRequest,
    dispatch: BrokerDispatch<'_>,
    port: &'a dyn OllamaChatObservationPort,
    take_permit: impl FnOnce(ManagedOllamaDispatch) -> Result<(), OllamaChatError> + Send + 'a,
    channel: FixtureChannelFuture,
    timer: Arc<dyn SleepPort>,
) -> Result<OllamaChatExecution, OllamaChatError> {
    execute_inner(
        request,
        dispatch,
        port,
        ExecutionRoute::Managed(Mutex::new(Some(Box::new(take_permit)))),
        Some(channel),
        timer,
    )
    .await
}

async fn execute_inner<'a>(
    request: FrozenOllamaChatRequest,
    dispatch: BrokerDispatch<'_>,
    port: &'a dyn OllamaChatObservationPort,
    route: ExecutionRoute<'a>,
    #[cfg(test)] channel: Option<FixtureChannelFuture>,
    timer: Arc<dyn SleepPort>,
) -> Result<OllamaChatExecution, OllamaChatError> {
    let (_, payload_digest) = route.intent_binding(&request);
    if (matches!(&route, ExecutionRoute::Managed(_)) && request.placement_expiry.is_none())
        || request
            .placement_expiry
            .is_some_and(|expiry| dispatch.clock.now_ms() >= expiry)
        || dispatch.broker.action_has_secret_refs(dispatch.action) != Some(false)
        || !dispatch
            .broker
            .action_audit(dispatch.action)
            .is_some_and(|audit| {
                audit.payload_digest == payload_digest
                    && audit.decision_ref.as_ref() == Some(dispatch.decision)
            })
    {
        return Err(OllamaChatError::InvalidRequest);
    }
    let executor = Executor {
        request,
        route,
        action: dispatch.action,
        clock: dispatch.clock,
        timer,
        port,
        stage: Mutex::new(None),
        #[cfg(test)]
        fixture: Mutex::new(channel),
    };
    let receipt = dispatch
        .broker
        .execute_authorized(
            dispatch.action,
            dispatch.decision,
            dispatch.fence,
            dispatch.authority,
            &executor,
            dispatch.secrets,
        )
        .await;
    let state = dispatch.broker.action_state(dispatch.action);
    let result = executor
        .stage
        .into_inner()
        .map_err(|_| OllamaChatError::Unavailable)?
        .filter(|observed| {
            let observation = &observed.observation;
            state == Some(ActionState::ObservedSuccess)
                && receipt.as_ref().is_ok_and(|receipt| {
                    receipt.state == ActionState::ObservedSuccess
                        && receipt.action_id == observation.action_id
                        && receipt.dispatch_id == observation.dispatch_id
                        && receipt.output_digest == Some(observation.outcome_digest)
                })
        });
    Ok(OllamaChatExecution { receipt, result })
}
