// SPDX-License-Identifier: Apache-2.0
//! Bounded assistant turns retained with the conversation ledger (REQ-UI-010, REQ-MODEL-006).
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use unleash_domain::{DataLocality, ModelPolicy};

/// Explicit request for one assistant answer. The daemon resolves and pins all authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ConversationAssistantRequest {
    /// UUID of the configured provider profile.
    pub profile_id: String,
    /// Exact configured profile version, never a floating preference.
    #[ts(type = "number")]
    pub profile_version: u64,
    /// Required model policy. A forbidden request fails before any network.
    #[ts(type = "\"forbidden\" | \"allowed_bounded\"")]
    pub model_policy: ModelPolicy,
    /// Output bound, default 512 tokens and maximum 4096.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null", optional)]
    pub max_output_tokens: Option<u64>,
    /// Total queue and execution deadline, default and maximum 60 seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null", optional)]
    pub timeout_ms: Option<u64>,
}

/// Durable lifecycle of one requested answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ConversationTurnState {
    /// Awaiting its place in the shared execution queue.
    Queued,
    /// Admitted and running one bounded attempt.
    Running,
    /// Complete answer observed and committed.
    Succeeded,
    /// Definitive failure, with no automatic retry.
    Failed,
    /// Stopped before an external dispatch.
    Cancelled,
    /// Dispatch occurred but the external outcome could not be established.
    OutcomeUnknown,
}

/// Observable answer lifecycle and exact provenance, without secret material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ConversationAssistantTurn {
    /// Stable turn identity.
    pub turn_id: String,
    /// Human message that caused this turn.
    pub message_id: String,
    /// Assistant message published after an observed-success receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub response_message_id: Option<String>,
    /// Genuine invocation sharing the global execution pool.
    pub invocation_id: String,
    /// Physical attempt allocated by the admission writer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub attempt_id: Option<String>,
    /// Current durable lifecycle.
    pub state: ConversationTurnState,
    /// Closed reason suitable for localized presentation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub reason: Option<String>,
    /// Exact provider profile requested by the user.
    pub profile_id: String,
    /// Exact retained profile version.
    #[ts(type = "number")]
    pub profile_version: u64,
    /// Exact selected model.
    pub model_id: String,
    /// Required locality, never a placement assertion.
    #[ts(type = "\"local_only\" | \"approved_remote\"")]
    pub data_locality: DataLocality,
    /// Placement actually observed by the daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "\"local_only\" | \"approved_remote\" | null", optional)]
    pub observed_locality: Option<DataLocality>,
    /// Time of admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null", optional)]
    pub started_at_ms: Option<i64>,
    /// Time of the terminal observation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null", optional)]
    pub finished_at_ms: Option<i64>,
    /// Measured duration from admission to terminal observation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null", optional)]
    pub latency_ms: Option<u64>,
    /// Native input counter, absent when unreported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null", optional)]
    pub input_tokens: Option<u64>,
    /// Native output counter, absent when unreported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null", optional)]
    pub output_tokens: Option<u64>,
}
