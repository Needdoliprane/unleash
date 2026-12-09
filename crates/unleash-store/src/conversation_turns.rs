// SPDX-License-Identifier: Apache-2.0
//! Durable conversation assistant work, admitted in the shared invocation queue.
pub(crate) mod admission;
pub(crate) mod broker;
pub(crate) mod lifecycle;
pub(crate) mod preparation;
mod source;

use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use unleash_domain::{
    ActionId, ActorId, AgentId, AuthorityGeneration, DaemonEpoch, InvocationId, ManifestId,
    ModelPolicy, ProjectId, ReceiptId, SessionId, Sha256Digest, TimestampMs,
};
use unleash_protocol::ConversationAssistantTurn;
use uuid::Uuid;

use crate::{ProviderProfileConfiguration, StoreError, UnleashStore};

pub use preparation::PreparedConversationTurn;

/// One history item reconstructed exclusively from the local conversation ledger.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationContextMessage {
    /// Native role, validated by the daemon before dispatch.
    pub role: String,
    /// Inert text, never an instruction granting tool authority.
    pub content: String,
}

/// Immutable authority and input retained before a chat invocation is queued.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationTurnContext {
    /// Version of this internal immutable document.
    pub schema_version: u32,
    /// Genuine conversation identity.
    pub conversation_id: Uuid,
    /// Genuine assistant execution identity.
    pub invocation_id: InvocationId,
    /// Stable chat agent, visible through `ListAgents`.
    pub agent_id: AgentId,
    /// Durable primary session of that agent.
    pub session_id: SessionId,
    /// Manifest containing the explicit input history.
    pub manifest_id: ManifestId,
    /// Stable action identity, independent of physical dispatch.
    pub action_id: ActionId,
    /// Authenticated human principal requesting the answer.
    pub principal_id: ActorId,
    /// Exact project scope.
    pub project_id: Option<ProjectId>,
    /// Original retained provider configuration.
    pub profile: ProviderProfileConfiguration,
    /// Opaque durable version reference.
    pub profile_version_ref: String,
    /// Hash of the exact profile configuration.
    pub profile_digest: Sha256Digest,
    /// Effective policy after intersection with the source mission.
    pub model_policy: ModelPolicy,
    /// Bounded explicit local history.
    pub messages: Vec<ConversationContextMessage>,
    /// Maximum output tokens after profile and policy intersection.
    pub max_output_tokens: u64,
    /// Absolute deadline including time in the queue.
    pub deadline_ms: TimestampMs,
    /// Original incarnation, never silently adopted by another one.
    pub authority_generation: AuthorityGeneration,
    /// Original daemon epoch.
    pub daemon_epoch: DaemonEpoch,
    /// Policy digest retained before queueing.
    pub security_policy_digest: Sha256Digest,
    /// Applicable pinned source-role policy; unrelated policies do not participate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source_policy: Option<source::SourcePolicy>,
    /// Exact policy revision.
    pub policy_revision: u64,
    /// Project or user scope revision.
    pub scope_revision: u64,
}

/// Inputs released only to the single executor that owns the committed admission.
#[derive(Clone)]
pub struct AdmittedConversationTurn {
    /// Retained turn.
    pub turn_id: Uuid,
    /// Immutable authority and explicit history.
    pub context: ConversationTurnContext,
    /// Real command receipt causing the invocation.
    pub receipt_id: ReceiptId,
    /// Exact admission, lease, reservation and physical attempt.
    pub admission: crate::AdmissionCommit,
}

/// Full bounded response staged durably before broker success and public release.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationResponseObservation {
    /// Complete decoded assistant text, empty for an observed non-completion.
    pub text: String,
    /// Semantic result, separate from the broker transport receipt.
    pub terminal: String,
    /// Exact model reported by the provider, if supplied.
    pub reported_model: Option<String>,
    /// Locality attested by the actual transport.
    pub observed_locality: unleash_domain::DataLocality,
    /// Native input count, never estimated.
    pub input_tokens: Option<u64>,
    /// Native output count, never estimated.
    pub output_tokens: Option<u64>,
    /// Hash of the exact native result.
    pub outcome_digest: Sha256Digest,
    /// Physical dispatch that produced the response.
    pub dispatch_id: unleash_domain::DispatchId,
    /// Observation wall-clock time.
    pub observed_at_ms: TimestampMs,
}

fn invalid(message: &str) -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: message.to_owned(),
    }
}

pub(crate) fn read_context(
    conn: &Connection,
    turn: Uuid,
) -> Result<ConversationTurnContext, StoreError> {
    let (json, hash): (String, String) = conn.query_row(
        "SELECT context_json,context_hash FROM conversation_turns WHERE turn_id=?1",
        [turn.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let context: ConversationTurnContext = serde_json::from_str(&json)?;
    if unleash_protocol::canonical_sha256(&context)?.to_string() != hash {
        return Err(StoreError::InvariantViolation(
            "conversation context digest mismatch".into(),
        ));
    }
    Ok(context)
}

pub(crate) fn turn_for_invocation(
    conn: &Connection,
    invocation: InvocationId,
) -> Result<Option<Uuid>, StoreError> {
    conn.query_row(
        "SELECT turn_id FROM conversation_turns WHERE invocation_id=?1",
        [invocation.to_string()],
        |r| r.get::<_, String>(0),
    )
    .optional()?
    .map(|s| s.parse().map_err(|_| invalid("invalid retained turn id")))
    .transpose()
}

pub(crate) fn read_turns(
    conn: &Connection,
    conversation: Uuid,
    message_ids: &[Uuid],
) -> Result<Vec<ConversationAssistantTurn>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT turn_id,message_id,response_message_id,invocation_id,state,reason,started_at_ms,finished_at_ms,output_json,
         (SELECT attempt_id FROM invocation_attempts a WHERE a.invocation_id=t.invocation_id ORDER BY ordinal DESC LIMIT 1)
         FROM conversation_turns t WHERE conversation_id=?1 ORDER BY created_at_ms,turn_id")?;
    let mut rows = statement.query([conversation.to_string()])?;
    let mut turns = Vec::new();
    while let Some(row) = rows.next()? {
        let message: String = row.get(1)?;
        let response: Option<String> = row.get(2)?;
        if !message_ids.iter().any(|id| {
            id.to_string() == message || response.as_deref() == Some(id.to_string().as_str())
        }) {
            continue;
        }
        let turn: String = row.get(0)?;
        let context = read_context(conn, turn.parse().map_err(|_| invalid("invalid turn id"))?)?;
        let output = row
            .get::<_, Option<String>>(8)?
            .map(|s| serde_json::from_str::<ConversationResponseObservation>(&s))
            .transpose()?;
        let start: Option<i64> = row.get(6)?;
        let finish: Option<i64> = row.get(7)?;
        let state: String = row.get(4)?;
        turns.push(ConversationAssistantTurn {
            turn_id: turn,
            message_id: message,
            response_message_id: response,
            invocation_id: row.get(3)?,
            attempt_id: row.get(9)?,
            state: serde_json::from_value(serde_json::Value::String(state))?,
            reason: row.get(5)?,
            profile_id: context.profile.profile_id.to_string(),
            profile_version: context.profile.profile_version,
            model_id: output
                .as_ref()
                .and_then(|o| o.reported_model.clone())
                .unwrap_or_else(|| context.profile.payload.model().to_owned()),
            data_locality: context.profile.payload.locality(),
            observed_locality: output.as_ref().map(|o| o.observed_locality),
            started_at_ms: start,
            finished_at_ms: finish,
            latency_ms: start
                .zip(finish)
                .and_then(|(a, b)| b.checked_sub(a))
                .and_then(|n| u64::try_from(n).ok()),
            input_tokens: output.as_ref().and_then(|o| o.input_tokens),
            output_tokens: output.as_ref().and_then(|o| o.output_tokens),
        });
    }
    Ok(turns)
}

fn queue_deadline(
    context: &ConversationTurnContext,
    created_at_ms: i64,
) -> unleash_domain::TimestampMs {
    let queue_ms =
        i64::try_from(context.profile.payload.limits().queue_timeout_ms).unwrap_or(i64::MAX);
    unleash_domain::TimestampMs::new(
        created_at_ms
            .saturating_add(queue_ms)
            .min(context.deadline_ms.as_i64()),
    )
}

impl UnleashStore {
    /// Read all queued chat work belonging to this daemon incarnation.
    /// # Errors
    /// Returns storage and retained-context errors.
    pub fn queued_conversation_turns(&self) -> Result<Vec<Uuid>, StoreError> {
        self.read_snapshot(|conn,_| {
            let mut s=conn.prepare("SELECT turn_id FROM conversation_turns WHERE state='queued' ORDER BY created_at_ms,turn_id")?;
            s.query_map([],|r|r.get::<_,String>(0))?.collect::<Result<Vec<_>,_>>()?.into_iter()
                .map(|s|s.parse().map_err(|_|invalid("invalid queued turn id"))).collect()
        })
    }

    /// Read the exact immutable input and original receipt of a retained turn.
    /// # Errors
    /// Refuses a missing or inconsistent context.
    pub fn conversation_turn_context(
        &self,
        turn: Uuid,
    ) -> Result<(ConversationTurnContext, ReceiptId), StoreError> {
        self.read_snapshot(|conn, _| {
            let context = read_context(conn, turn)?;
            let receipt: String = conn.query_row(
                "SELECT command_receipt_id FROM conversation_turns WHERE turn_id=?1",
                [turn.to_string()],
                |r| r.get(0),
            )?;
            Ok((context, receipt.parse()?))
        })
    }

    /// Read the queue deadline from its durable enqueue time and the pinned profile.
    /// The caller/source deadline remains an independent, stricter ceiling.
    /// # Errors
    /// Refuses a missing turn or inconsistent retained context.
    pub fn conversation_turn_queue_deadline(
        &self,
        turn: Uuid,
    ) -> Result<unleash_domain::TimestampMs, StoreError> {
        self.read_snapshot(|conn, _| {
            let context = read_context(conn, turn)?;
            let created: i64 = conn.query_row(
                "SELECT created_at_ms FROM conversation_turns WHERE turn_id=?1",
                [turn.to_string()],
                |row| row.get(0),
            )?;
            Ok(queue_deadline(&context, created))
        })
    }

    /// Observe an explicit interruption or a terminal transition.
    /// # Errors
    /// Returns storage errors.
    pub fn conversation_turn_cancelled(&self, turn: Uuid) -> Result<bool, StoreError> {
        self.read_snapshot(|conn,_| Ok(conn.query_row(
            "SELECT cancel_requested=1 OR state NOT IN ('queued','running') FROM conversation_turns WHERE turn_id=?1",
            [turn.to_string()],|r|r.get(0))?))
    }
}
