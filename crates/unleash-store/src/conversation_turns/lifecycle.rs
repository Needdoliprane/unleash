// SPDX-License-Identifier: Apache-2.0
//! Terminal transitions never infer absence of an external effect from a disconnect.
use super::{ConversationResponseObservation, ConversationTurnContext, invalid, read_context};
use crate::{StoreConfig, StoreError, UnleashStore, WriteCriticality};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Map, Value, json};
use unleash_domain::{ActionId, MicrosAmount, ReservationId, Revision, Sequence, TimestampMs};
use unleash_protocol::{EventCausationKind, EventCursor, Sensitivity, canonical_sha256};
use uuid::Uuid;

fn append_event(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    context: &ConversationTurnContext,
    state: &str,
) -> Result<EventCursor, StoreError> {
    let daemon = crate::commands::read_daemon_state_tx(tx)?;
    tx.execute(
        "UPDATE conversations SET revision=revision+1,updated_at_ms=?2 WHERE conversation_id=?1",
        params![context.conversation_id.to_string(), now.as_i64()],
    )?;
    let revision: i64 = tx.query_row(
        "SELECT revision FROM conversations WHERE conversation_id=?1",
        [context.conversation_id.to_string()],
        |r| r.get(0),
    )?;
    let event = config.id_generator.new_uuid();
    let payload = json!({"conversation_id":context.conversation_id,"invocation_id":context.invocation_id,"state":state});
    tx.execute("INSERT INTO events(event_id,stream_id,aggregate_type,aggregate_id,aggregate_revision,event_ordinal,event_type,schema_version,project_id,actor_ref,actor_id,occurred_at_ms,recorded_at_ms,payload_json,payload_state,payload_hash,sensitivity,causation_kind,causation_id,correlation_id)
 VALUES(?1,?2,'conversation',?3,?4,0,'ConversationAssistantTurnChanged',1,?5,'system:conversation','system:conversation',?6,?6,?7,'full',?8,'restricted','external',?9,?1)",
 params![event.to_string(),daemon.stream_id.to_string(),context.conversation_id.to_string(),revision,context.project_id.map(|p|p.to_string()),now.as_i64(),serde_json::to_string(&payload)?,canonical_sha256(&payload)?.to_string(),context.invocation_id.to_string()])?;
    let cursor = EventCursor {
        stream_id: daemon.stream_id,
        sequence: Sequence::new(
            u64::try_from(tx.last_insert_rowid()).map_err(|_| invalid("invalid_sequence"))?,
        ),
    };
    for destination in ["clients", "harness"] {
        tx.execute("INSERT INTO outbox(event_id,destination,state,next_attempt_at_ms,authority_generation,consumer_version,delivery_key) VALUES(?1,?2,'pending',?3,?4,?5,?6)",
 params![event.to_string(),destination,now.as_i64(),daemon.authority_generation.to_string(),config.consumer_version,format!("{event}:{destination}")])?;
    }
    Ok(cursor)
}

pub(crate) fn release_execution(
    tx: &Transaction<'_>,
    now: TimestampMs,
    context: &ConversationTurnContext,
) -> Result<(), StoreError> {
    let reservations: Vec<String> = {
        let mut s=tx.prepare("SELECT reservation_id FROM capacity_reservations WHERE owner_type='agent_invocation' AND owner_id=?1 AND state IN ('held','reconciling')")?;
        s.query_map([context.invocation_id.to_string()], |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    for id in reservations {
        crate::budgets::tx_release_capacity_reservation_verified(
            tx,
            now,
            id.parse::<ReservationId>()?,
        )?;
    }
    tx.execute("UPDATE resource_leases SET state='released' WHERE resource_kind='execution' AND owner_type='agent_invocation' AND owner_id=?1 AND state IN ('held','suspect','reconciling')",[context.invocation_id.to_string()])?;
    Ok(())
}

fn settle_or_release_action_budget_tx(
    tx: &Transaction<'_>,
    action_id: ActionId,
    settle_conservative: bool,
) -> Result<(), StoreError> {
    if settle_conservative {
        // A billable dispatch without an exact native price/usage keeps the conservative reserve
        // charged, rather than inventing zero consumption.
        let maximum: Option<i64> = tx.query_row(
            "SELECT MAX(reserved_micros) FROM budget_reservations WHERE action_id=?1 AND state IN ('held','unknown')",
            [action_id.to_string()],
            |r| r.get(0),
        )?;
        if let Some(maximum) = maximum {
            crate::budgets::tx_settle_action_budget(
                tx,
                action_id,
                MicrosAmount::new(u64::try_from(maximum).map_err(|_| invalid("negative_budget"))?),
            )?;
        }
    } else {
        crate::budgets::tx_release_action_budget_if_open(tx, action_id)?;
    }
    Ok(())
}

fn release_turn_agent_if_clear_tx(
    tx: &Transaction<'_>,
    agent_id: unleash_domain::AgentId,
    action_str: &str,
    turn_str: &str,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE agents
         SET state = 'dormant',
             revision = revision + 1
         WHERE agent_id = ?1
           AND state IN ('blocked', 'active')
           AND NOT EXISTS (
               SELECT 1
               FROM actions a
               JOIN invocations i ON i.invocation_id = a.invocation_id
               WHERE i.agent_id = ?1
                 AND a.action_id != ?2
                 AND (
                     a.state IN ('dispatching', 'in_flight', 'cancel_requested')
                     OR (
                         a.state = 'outcome_unknown'
                         AND (a.disposition IS NULL OR a.disposition = 'accept_risk_retry')
                     )
                 )
           )
           AND NOT EXISTS (
               SELECT 1
               FROM invocation_attempts at
               JOIN invocations i ON i.invocation_id = at.invocation_id
               WHERE i.agent_id = ?1
                 AND at.state IN ('admitted', 'running', 'checkpointing', 'reconciling')
           )
           AND NOT EXISTS (
               SELECT 1
               FROM conversation_turns t
               WHERE t.agent_id = ?1
                 AND t.turn_id != ?3
                 AND t.state IN ('queued', 'running', 'outcome_unknown')
           )",
        params![agent_id.to_string(), action_str, turn_str],
    )?;
    Ok(())
}

fn append_turn_reconciled_event_tx(
    tx: &Transaction<'_>,
    now: TimestampMs,
    context: &ConversationTurnContext,
    terminal_turn_state: &str,
    generated_events: &mut Vec<crate::commands::EventAppendSpec>,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE conversations SET revision = revision + 1, updated_at_ms = ?2 WHERE conversation_id = ?1",
        params![context.conversation_id.to_string(), now.as_i64()],
    )?;
    let conv_revision: i64 = tx.query_row(
        "SELECT revision FROM conversations WHERE conversation_id = ?1",
        [context.conversation_id.to_string()],
        |r| r.get(0),
    )?;
    let mut payload = Map::new();
    payload.insert(
        "conversation_id".to_owned(),
        Value::String(context.conversation_id.to_string()),
    );
    payload.insert(
        "invocation_id".to_owned(),
        Value::String(context.invocation_id.to_string()),
    );
    payload.insert(
        "state".to_owned(),
        Value::String(terminal_turn_state.to_owned()),
    );
    generated_events.push(crate::commands::EventAppendSpec {
        event_type: "ConversationAssistantTurnChanged".to_owned(),
        aggregate_type: crate::commands::AggregateKind::Conversation,
        aggregate_id: context.conversation_id,
        aggregate_revision: Revision::new(u64::try_from(conv_revision).unwrap_or(1)),
        project_id: context.project_id,
        correlation_id: context.invocation_id.as_uuid(),
        causation_kind: EventCausationKind::Command,
        causation_id: None,
        payload,
        sensitivity: Sensitivity::Restricted,
        outbox_destinations: vec!["clients".to_owned(), "harness".to_owned()],
    });
    Ok(())
}

/// Reconciles execution slot, lease, budget, invocation, turn, model call, and agent state
/// when an `outcome_unknown` (or active) conversation action reaches terminal reconciliation (`BUG-P0-1`).
pub(crate) fn reconcile_action_turn_tx(
    tx: &Transaction<'_>,
    now: TimestampMs,
    action_id: ActionId,
    confirmed_success: bool,
    transport_state: &str,
    reason: &str,
    generated_events: &mut Vec<crate::commands::EventAppendSpec>,
) -> Result<(), StoreError> {
    let action_str = action_id.to_string();
    let row: Option<(String, String)> = tx
        .query_row(
            "SELECT turn_id, state FROM conversation_turns WHERE action_id = ?1",
            [&action_str],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((turn_str, turn_state)) = row else {
        return Ok(());
    };
    if !matches!(turn_state.as_str(), "outcome_unknown" | "running") {
        return Ok(());
    }
    let turn_id: Uuid = turn_str.parse().map_err(|_| invalid("invalid_turn"))?;
    let context = read_context(tx, turn_id)?;

    tx.execute(
        "UPDATE action_dispatches
         SET ended_at_ms = COALESCE(ended_at_ms, ?1),
             transport_state = ?2
         WHERE action_id = ?3 AND ended_at_ms IS NULL",
        params![now.as_i64(), transport_state, &action_str],
    )?;

    settle_or_release_action_budget_tx(tx, action_id, confirmed_success)?;
    release_execution(tx, now, &context)?;

    let attempt_state = if confirmed_success { "ended" } else { "failed" };
    tx.execute(
        "UPDATE invocation_attempts
         SET state = ?2,
             ended_at_ms = COALESCE(ended_at_ms, ?3)
         WHERE invocation_id = ?1
           AND state IN ('admitted', 'running', 'reconciling')",
        params![
            context.invocation_id.to_string(),
            attempt_state,
            now.as_i64()
        ],
    )?;

    let inv_state = if confirmed_success {
        "completed"
    } else {
        "failed"
    };
    tx.execute(
        "UPDATE invocations
         SET state = ?2,
             revision = revision + 1,
             terminal_at_ms = COALESCE(terminal_at_ms, ?3)
         WHERE invocation_id = ?1
           AND state NOT IN ('completed', 'failed', 'cancelled')",
        params![context.invocation_id.to_string(), inv_state, now.as_i64()],
    )?;

    let terminal_turn_state = if confirmed_success {
        "succeeded"
    } else {
        "failed"
    };
    let terminal_reason = (!confirmed_success).then_some(reason);
    tx.execute(
        "UPDATE conversation_turns
         SET state = ?2,
             reason = ?3,
             finished_at_ms = ?4
         WHERE turn_id = ?1",
        params![
            &turn_str,
            terminal_turn_state,
            terminal_reason,
            now.as_i64()
        ],
    )?;

    tx.execute(
        "UPDATE model_calls
         SET state = ?2,
             revision = revision + 1
         WHERE action_id = ?1",
        params![&action_str, terminal_turn_state],
    )?;

    release_turn_agent_if_clear_tx(tx, context.agent_id, &action_str, &turn_str)?;
    append_turn_reconciled_event_tx(tx, now, &context, terminal_turn_state, generated_events)?;
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "Conclude receipt, message, budget and execution hold in one atomic writer transaction"
)]
pub(crate) fn finish_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    turn: Uuid,
    reason: &str,
) -> Result<EventCursor, StoreError> {
    let context = read_context(tx, turn)?;
    let (state,cancel,output,response):(String,bool,Option<String>,Option<String>)=tx.query_row(
 "SELECT state,cancel_requested,output_json,response_message_id FROM conversation_turns WHERE turn_id=?1",[turn.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    if !matches!(state.as_str(), "queued" | "running") {
        return Err(invalid("conversation_turn_terminal"));
    }
    let action: Option<String> = tx
        .query_row(
            "SELECT state FROM actions WHERE action_id=?1",
            [context.action_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    let dispatched: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM broker_dispatches WHERE action_id=?1)",
        [context.action_id.to_string()],
        |r| r.get(0),
    )?;
    let observed = output
        .as_deref()
        .map(serde_json::from_str::<ConversationResponseObservation>)
        .transpose()?;
    let transport_success = action.as_deref() == Some("observed_success");
    let success = transport_success && observed.as_ref().is_some_and(|o| o.terminal == "complete");
    let certain_failure = action.as_deref() == Some("observed_failure") || transport_success;
    let terminal = if success {
        "succeeded"
    } else if dispatched && !certain_failure {
        "outcome_unknown"
    } else if cancel {
        "cancelled"
    } else {
        "failed"
    };
    let reason = if terminal == "failed" && transport_success {
        match observed.as_ref().map(|o| o.terminal.as_str()) {
            Some("truncated") => "conversation_output_truncated",
            Some("refusal") => "conversation_model_refusal",
            Some("invalid_contract") => "conversation_invalid_contract",
            _ if reason == "conversation_finished" => "conversation_execution_failed",
            _ => reason,
        }
    } else if terminal == "outcome_unknown" && reason == "conversation_finished" {
        "conversation_outcome_unknown"
    } else if terminal == "failed" && reason == "conversation_finished" {
        "conversation_execution_failed"
    } else {
        reason
    };
    if success {
        let retained = output.ok_or_else(|| invalid("conversation_response_missing"))?;
        let observation: ConversationResponseObservation = serde_json::from_str(&retained)?;
        let receipt:Option<(String,Option<String>)>=tx.query_row(
    "SELECT json_extract(phase_json,'$.phase.receipt.state'),json_extract(phase_json,'$.phase.receipt.output_digest') FROM broker_phase_records WHERE action_id=?1 AND json_extract(phase_json,'$.phase.receipt.dispatch_id')=?2 ORDER BY action_revision DESC LIMIT 1",
    params![context.action_id.to_string(),observation.dispatch_id.to_string()],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        if !receipt.is_some_and(|(s, d)| {
            s == "observed_success"
                && d.as_deref() == Some(observation.outcome_digest.to_string().as_str())
        }) {
            return Err(invalid("conversation_response_receipt_mismatch"));
        }
        if response.is_some() {
            return Err(invalid("conversation_response_already_released"));
        }
        let principal = format!("agent:conversation:{}", context.agent_id);
        tx.execute("INSERT OR IGNORE INTO principals(principal_id,principal_kind,actor_id,state,created_at_ms) VALUES(?1,'agent',?1,'active',?2)",params![principal,now.as_i64()])?;
        let message = config.id_generator.new_uuid();
        tx.execute("INSERT INTO conversation_messages(message_id,conversation_id,sender_principal_id,audience,body_text,visible_to_n2,needs_processing,scheduled_invocation_id,created_at_ms) VALUES(?1,?2,?3,'project',?4,1,0,?5,?6)",
  params![message.to_string(),context.conversation_id.to_string(),principal,observation.text,context.invocation_id.to_string(),now.as_i64()])?;
        tx.execute(
            "UPDATE conversation_turns SET response_message_id=?2 WHERE turn_id=?1",
            params![turn.to_string(), message.to_string()],
        )?;
    }
    if terminal == "outcome_unknown" {
        tx.execute("UPDATE actions SET state='outcome_unknown',revision=revision+1,updated_at_ms=?2 WHERE action_id=?1 AND state IN ('dispatching','in_flight','cancel_requested')",params![context.action_id.to_string(),now.as_i64()])?;
        tx.execute("UPDATE capacity_reservations SET state='reconciling' WHERE owner_type='agent_invocation' AND owner_id=?1 AND state='held'",[context.invocation_id.to_string()])?;
        tx.execute("UPDATE resource_leases SET state='reconciling' WHERE resource_kind='execution' AND owner_type='agent_invocation' AND owner_id=?1 AND state IN ('held','suspect')",[context.invocation_id.to_string()])?;
        tx.execute(
            "UPDATE budget_reservations SET state='unknown' WHERE action_id=?1 AND state='held'",
            [context.action_id.to_string()],
        )?;
        tx.execute("UPDATE invocation_attempts SET state='reconciling' WHERE invocation_id=?1 AND state IN ('admitted','running')",[context.invocation_id.to_string()])?;
    } else {
        release_execution(tx, now, &context)?;
        if dispatched {
            settle_or_release_action_budget_tx(tx, context.action_id, true)?;
        } else {
            tx.execute("UPDATE actions SET state='denied',revision=revision+1,updated_at_ms=?2 WHERE action_id=?1 AND state IN ('prepared','authorizing','authorized','approval_required')",params![context.action_id.to_string(),now.as_i64()])?;
            settle_or_release_action_budget_tx(tx, context.action_id, false)?;
        }
        tx.execute("UPDATE invocation_attempts SET state=?2,ended_at_ms=?3 WHERE invocation_id=?1 AND state IN ('admitted','running','reconciling')",
   params![context.invocation_id.to_string(),if success {"ended"}else{"failed"},now.as_i64()])?;
    }
    tx.execute(
        "UPDATE conversation_turns SET state=?2,reason=?3,finished_at_ms=?4 WHERE turn_id=?1",
        params![
            turn.to_string(),
            terminal,
            if success { None } else { Some(reason) },
            now.as_i64()
        ],
    )?;
    tx.execute("UPDATE invocations SET state=?2,revision=revision+1,terminal_at_ms=?3 WHERE invocation_id=?1",
 params![context.invocation_id.to_string(),if success {"completed"}else if terminal=="outcome_unknown" {"reconciling"}else if cancel {"cancelled"}else{"failed"},if terminal=="outcome_unknown"{None}else{Some(now.as_i64())}])?;
    tx.execute(
        "UPDATE model_calls SET state=?2,revision=revision+1 WHERE action_id=?1",
        params![context.action_id.to_string(), terminal],
    )?;
    tx.execute("UPDATE agents SET state=?2,revision=revision+1 WHERE agent_id=?1 AND state IN ('active','eligible')",params![context.agent_id.to_string(),if terminal=="outcome_unknown"{"blocked"}else{"dormant"}])?;
    append_event(tx, config, now, &context, terminal)
}

impl UnleashStore {
    /// Bind the native frozen request before authorization. The retained context is not rewritten.
    /// # Errors
    /// Refuses a second, divergent request or a stale admission.
    pub fn bind_conversation_request(
        &self,
        turn: Uuid,
        digest: unleash_domain::Sha256Digest,
    ) -> Result<(), StoreError> {
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal,move|tx,now|{
   let context=read_context(tx,turn)?;
   super::admission::check_live(tx,&context,now)?;
   let prior:Option<String>=tx.query_row("SELECT transport_digest FROM conversation_turns WHERE turn_id=?1 AND state='running'",[turn.to_string()],|r|r.get(0))?;
   if let Some(prior)=prior {return if prior==digest.to_string(){Ok(())}else{Err(invalid("conversation_request_immutable"))};}
   let changed=tx.execute("UPDATE actions SET payload_hash=?2 WHERE action_id=?1 AND state='prepared' AND payload_hash=?3",
   params![context.action_id.to_string(),digest.to_string(),canonical_sha256(&context)?.to_string()])?;
   if changed!=1 {return Err(invalid("conversation_action_not_prepared"));}
   tx.execute("UPDATE conversation_turns SET transport_digest=?2 WHERE turn_id=?1",params![turn.to_string(),digest.to_string()])?;
   let model_call:String=tx.query_row("SELECT model_call_id FROM model_calls WHERE action_id=?1",[context.action_id.to_string()],|r|r.get(0))?;
   let context_hash:String=tx.query_row("SELECT context_hash FROM conversation_turns WHERE turn_id=?1",[turn.to_string()],|r|r.get(0))?;
   tx.execute("INSERT INTO model_call_manifests(manifest_id,model_call_id,manifest_kind,ordinal,context_manifest_id,provider_id,resolved_model_id,capabilities_hash,allowed_model_policy_hash,request_payload_hash,content_object_hash,created_at_ms)
   VALUES(?1,?2,'request',1,?3,?4,?5,?6,?7,?8,?9,?10)",params![config.id_generator.new_uuid().to_string(),model_call,context.manifest_id.to_string(),serde_json::to_value(context.profile.payload.provider_kind())?.as_str(),context.profile.payload.model(),canonical_sha256(&context.profile.payload.declared_capabilities())?.to_string(),canonical_sha256(&context.model_policy)?.to_string(),digest.to_string(),context_hash,now.as_i64()])?;
   Ok(())
  })
    }
    /// Stage a complete response before the broker commits its success receipt.
    /// # Errors
    /// Refuses unbounded output, a foreign dispatch or a divergent second observation.
    pub fn record_conversation_response(
        &self,
        turn: Uuid,
        observation: ConversationResponseObservation,
    ) -> Result<(), StoreError> {
        if (observation.terminal == "complete" && observation.text.trim().is_empty())
            || observation.text.len() > 1_048_576
        {
            return Err(invalid("conversation_response_bounds"));
        }
        let document = serde_json::to_value(&observation)?;
        let (hash, reference) = super::preparation::publish(self, turn, "response", &document)?;
        let config = self.config().clone();
        let result=self.execute_in_writer_tx(WriteCriticality::Critical,move|tx,now|{
   let context=read_context(tx,turn)?;
   let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM actions a JOIN broker_dispatches d USING(action_id) WHERE a.action_id=?1 AND d.dispatch_id=?2 AND a.state IN ('dispatching','in_flight'))",params![context.action_id.to_string(),observation.dispatch_id.to_string()],|r|r.get(0))?;
   if !valid {return Err(invalid("conversation_response_foreign_dispatch"));}
   let serialized=serde_json::to_string(&observation)?;
   let prior:Option<String>=tx.query_row("SELECT output_json FROM conversation_turns WHERE turn_id=?1",[turn.to_string()],|r|r.get(0))?;
   if let Some(prior)=prior {return if prior==serialized {Ok(())}else{Err(invalid("conversation_response_immutable"))};}
   tx.execute("UPDATE conversation_turns SET output_json=?2,response_object_hash=?3 WHERE turn_id=?1 AND state='running'",params![turn.to_string(),serialized,hash.to_string()])?;
   let (model_call,request):(String,String)=tx.query_row("SELECT mc.model_call_id,m.manifest_id FROM model_calls mc JOIN model_call_manifests m USING(model_call_id) WHERE mc.action_id=?1 AND m.manifest_kind='request'",[context.action_id.to_string()],|r|Ok((r.get(0)?,r.get(1)?)))?;
   let native: String=tx.query_row("SELECT transport_digest FROM conversation_turns WHERE turn_id=?1",[turn.to_string()],|r|r.get(0))?;
   tx.execute("INSERT INTO model_call_manifests(manifest_id,model_call_id,manifest_kind,ordinal,parent_manifest_id,context_manifest_id,provider_id,resolved_model_id,capabilities_hash,allowed_model_policy_hash,request_payload_hash,result_object_hash,content_object_hash,created_at_ms)
    VALUES(?1,?2,'result',1,?3,?4,?5,?6,?7,?8,?9,?10,?10,?11)",
    params![config.id_generator.new_uuid().to_string(),model_call,request,context.manifest_id.to_string(),serde_json::to_value(context.profile.payload.provider_kind())?.as_str(),observation.reported_model.as_deref().unwrap_or(context.profile.payload.model()),canonical_sha256(&context.profile.payload.declared_capabilities())?.to_string(),canonical_sha256(&context.model_policy)?.to_string(),native,hash.to_string(),now.as_i64()])?;
   Ok(())
  });
        if result.is_err() {
            self.retire_owned_object_reference(reference, "chat_observation_failed")?;
        }
        result
    }
    /// Conclude a turn from durable broker facts. An unobserved dispatched call remains unknown.
    /// # Errors
    /// Refuses invalid terminal replay or a missing success observation.
    pub fn finish_conversation_turn(
        &self,
        turn: Uuid,
        reason: String,
    ) -> Result<EventCursor, StoreError> {
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            finish_tx(tx, &config, now, turn, &reason)
        })
    }
    /// Reconcile queued/in-flight work after restart, never automatically redispatching a prompt.
    /// # Errors
    /// Returns storage errors; uncertainty retains its capacity and budget reservations.
    pub fn recover_conversation_turns(&self) -> Result<Vec<EventCursor>, StoreError> {
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Critical,move|tx,now|{
   let turns:Vec<String>={let mut s=tx.prepare("SELECT turn_id FROM conversation_turns WHERE state IN ('queued','running') ORDER BY created_at_ms,turn_id")?;s.query_map([],|r|r.get(0))?.collect::<Result<_,_>>()?};
   turns.into_iter().map(|id|finish_tx(tx,&config,now,id.parse().map_err(|_|invalid("invalid_turn"))?,"daemon_restart_no_automatic_retry")).collect()
  })
    }
}

impl UnleashStore {
    /// Bind the native OS listener identity before local admission, without network I/O.
    /// # Errors
    /// Refuses a foreign endpoint, stale observation or changed process identity.
    pub fn bind_conversation_local_server(
        &self,
        turn: Uuid,
        peer: crate::UserManagedLocalPeerObservation,
    ) -> Result<(), StoreError> {
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let context = read_context(tx, turn)?;
            super::admission::check_live(tx, &context, now)?;
            let destination = context.profile.payload.endpoint_destination().map_err(|_| invalid("invalid_endpoint"))?;
            if context.profile.payload.locality() != unleash_domain::DataLocality::LocalOnly
                || !peer.endpoint.ip().is_loopback() || peer.endpoint.port() != destination.port()
                || !crate::is_allowlisted_ollama_executable_basename(&peer.executable_basename)
                || peer.process.pid == 0 || peer.process.boot_identity.is_empty() || peer.process.start_identity.is_empty()
                || peer.observed_at_ms > now || now.as_i64().saturating_sub(peer.observed_at_ms.as_i64()) > 10_000 {
                return Err(invalid("inference_locality_unknown"));
            }
            let key = canonical_sha256(&(&peer.process.boot_identity, peer.process.pid, &peer.process.start_identity))?.to_string();
            let prior: Option<String> = tx.query_row("SELECT local_server_key FROM conversation_turns WHERE turn_id=?1", [turn.to_string()], |r|r.get(0))?;
            if prior.as_ref().is_some_and(|prior|prior != &key) { return Err(invalid("conversation_local_server_changed")); }
            tx.execute("UPDATE conversation_turns SET local_server_key=?2 WHERE turn_id=?1 AND local_server_key IS NULL", params![turn.to_string(),key])?;
            Ok(())
        })
    }
    /// Persist the OS listener and native show observations made by the daemon observer.
    /// This internal Rust port is never exposed as a client command.
    /// # Errors
    /// Refuses an unrelated endpoint, executable identity or stale observation.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "Consume the native show evidence at its one-shot durable adoption boundary"
    )]
    pub fn adopt_conversation_local_attestation(
        &self,
        turn: Uuid,
        peer: crate::UserManagedLocalPeerObservation,
        show: crate::UserManagedLocalShowEvidence,
    ) -> Result<unleash_domain::Sha256Digest, StoreError> {
        let config = self.config().clone();
        let (context, _) = self.conversation_turn_context(turn)?;
        let destination = context
            .profile
            .payload
            .endpoint_destination()
            .map_err(|_| invalid("invalid_endpoint"))?;
        if !peer.endpoint.ip().is_loopback()
            || peer.endpoint.port() != destination.port()
            || !crate::is_allowlisted_ollama_executable_basename(&peer.executable_basename)
            || peer.process.pid == 0
            || peer.process.boot_identity.is_empty()
            || peer.process.start_identity.is_empty()
        {
            return Err(invalid("inference_locality_unknown"));
        }
        let document = json!({"profile_digest":context.profile_digest,"model_id":context.profile.payload.model(),
 "peer":{"endpoint":peer.endpoint,"process":{"pid":peer.process.pid,"pgid":peer.process.pgid,"owner_uid":peer.process.owner_uid,
 "boot_identity":peer.process.boot_identity,"start_identity":peer.process.start_identity},
 "identity_backend":peer.identity_backend,"executable_basename":peer.executable_basename,"executable_digest":peer.executable_digest},
 "show":{"show_endpoint":show.show_endpoint,"response_digest":show.response_digest},"observed_at_ms":peer.observed_at_ms});
        let (hash, reference) =
            super::preparation::publish(self, turn, "local_attestation", &document)?;
        let result=self.execute_in_writer_tx(WriteCriticality::Normal,move|tx,now|{
 super::admission::check_live(tx,&context,now)?;
 if peer.observed_at_ms>now || now.as_i64().saturating_sub(peer.observed_at_ms.as_i64())>10_000 {return Err(invalid("stale_local_attestation"));}
 let server_key = canonical_sha256(&(&peer.process.boot_identity, peer.process.pid, &peer.process.start_identity))?.to_string();
 let pinned:Option<String>=tx.query_row("SELECT local_server_key FROM conversation_turns WHERE turn_id=?1",[turn.to_string()],|r|r.get(0))?;
 if pinned.as_deref()!=Some(server_key.as_str()) {return Err(invalid("conversation_local_server_changed"));}
 let prior:Option<String>=tx.query_row("SELECT local_attestation_json FROM conversation_turns WHERE turn_id=?1",[turn.to_string()],|r|r.get(0))?;
 let serialized=serde_json::to_string(&document)?;
 if let Some(prior)=prior {return if prior==serialized{Ok(hash)}else{Err(invalid("local_attestation_immutable"))};}
 tx.execute("UPDATE conversation_turns SET local_attestation_json=?2 WHERE turn_id=?1 AND state='running'",params![turn.to_string(),serialized])?;
 let principal="system:conversation-turn-admission";
 tx.execute("INSERT INTO evidence(evidence_id,kind,snapshot_ref,object_hash,producer_id,observed_at_ms,schema_version,availability) VALUES(?1,'observation',?2,?3,?4,?5,1,'available')",
 params![config.id_generator.new_uuid().to_string(),format!("conversation-local:{turn}"),hash.to_string(),principal,peer.observed_at_ms.as_i64()])?;
 Ok(hash)
 });
        if result.is_err() {
            self.retire_owned_object_reference(reference, "chat_local_attestation_failed")?;
        }
        result
    }
}
