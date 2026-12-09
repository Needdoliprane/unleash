// SPDX-License-Identifier: Apache-2.0
//! Classification of a provider's answer to one request: its status line and the model it names.
//!
//! A status line that states a refusal before any generation is a certain failure. Availability
//! faults and ambiguous statuses establish nothing. Only the broker journals an outcome; nothing
//! here authorizes a retry. REQ-MODEL-007, REQ-MODEL-012.

use unleash_domain::{ActionId, DispatchId};

/// Refusal a provider states with an HTTP status, before generating anything.
///
/// Only the statuses arbitrated on 30 November 2026 are certain. Every other status received
/// after sending leaves the issue unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderRefusal {
    /// Credentials were rejected (401).
    AuthenticationRefused,
    /// Credentials were accepted; this model or endpoint is not allowed to this account (403).
    AccessRefused,
    /// The requested model does not exist or is not available to this account (404).
    ModelUnavailable,
    /// The request itself was rejected before being processed (400, 413, 415, 422).
    RequestRejected,
}

impl ProviderRefusal {
    /// Closed reason carried in the broker receipt. It never holds provider text.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::AuthenticationRefused => "provider_authentication_refused",
            Self::AccessRefused => "provider_access_refused",
            Self::ModelUnavailable => "provider_model_unavailable",
            Self::RequestRejected => "provider_request_rejected",
        }
    }
}

/// What the status line of a provider's answer establishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderAnswer {
    /// 2xx: the request is accepted and its stream must still be read to the end.
    Accepted,
    /// The provider refused before generating: a certain failure without effect.
    Refused {
        /// Closed motive.
        refusal: ProviderRefusal,
        /// Status received.
        status: u16,
    },
    /// Nothing is established. A rate limit, an availability fault, a timeout and every other
    /// status received after sending keep the issue unknown; the transports observe a rate
    /// limit separately.
    Undecided,
}

/// Classify the status line of a provider's answer.
///
/// Only 400, 401, 403, 404, 413, 415 and 422 state a certain refusal. A rate limit (429), an
/// availability fault, a timeout and every other status received after sending leave the issue
/// unknown: the transports observe a rate limit separately, and a bounded wait is a runtime
/// decision (REQ-MODEL-007).
#[must_use]
pub const fn classify_provider_answer(status: u16) -> ProviderAnswer {
    match status {
        200..=299 => ProviderAnswer::Accepted,
        401 => ProviderAnswer::Refused {
            refusal: ProviderRefusal::AuthenticationRefused,
            status,
        },
        403 => ProviderAnswer::Refused {
            refusal: ProviderRefusal::AccessRefused,
            status,
        },
        404 => ProviderAnswer::Refused {
            refusal: ProviderRefusal::ModelUnavailable,
            status,
        },
        400 | 413 | 415 | 422 => ProviderAnswer::Refused {
            refusal: ProviderRefusal::RequestRejected,
            status,
        },
        // Every other status leaves the issue unknown: an effect may be possible, and a bounded
        // wait after a rate limit is a runtime decision.
        _ => ProviderAnswer::Undecided,
    }
}

/// A refusal stated by the provider, attributed to the dispatch that received it. It is a local
/// observation, neither a durable receipt nor a retry grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefusedByProvider {
    /// Action owning the dispatch.
    pub action_id: ActionId,
    /// Dispatch that received the refusal.
    pub dispatch_id: DispatchId,
    /// Status received.
    pub status: u16,
    /// Closed motive.
    pub refusal: ProviderRefusal,
}

/// The provider named another model than the one requested.
///
/// A signal for the call record, never a failure by itself: an alias may resolve to another
/// reported identifier (REQ-MODEL-017). What counts as a divergence for a qualification is a
/// qualification decision, not a transport one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDivergence {
    requested: String,
    reported: String,
}

impl ModelDivergence {
    /// Build the divergence of one answer. `None` when the provider named the requested model,
    /// or named none.
    #[must_use]
    pub fn between(requested: &str, reported: Option<&str>) -> Option<Self> {
        let reported = reported.filter(|reported| *reported != requested)?;
        Some(Self {
            requested: requested.to_owned(),
            reported: reported.to_owned(),
        })
    }

    /// Model named in the request.
    #[must_use]
    pub fn requested(&self) -> &str {
        &self.requested
    }

    /// Model named by the provider's answer.
    #[must_use]
    pub fn reported(&self) -> &str {
        &self.reported
    }
}
