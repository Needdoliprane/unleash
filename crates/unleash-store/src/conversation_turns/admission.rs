// SPDX-License-Identifier: Apache-2.0
//! Chat-specific authority and budget checks around the common scheduling policy.
use super::{ConversationTurnContext, invalid, read_context, turn_for_invocation};
use crate::{
    AdmissionCommit, AdmissionUnit, BudgetAccountCharge, BudgetReservationRequest, DaemonStateRow,
    PricingCheckStatus, StoreConfig, StoreError,
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use unleash_domain::{InvocationId, MicrosAmount, TimestampMs};
use unleash_protocol::{ReasonCode, canonical_sha256};

pub(crate) fn check_live(
    conn: &Connection,
    context: &ConversationTurnContext,
    now: TimestampMs,
) -> Result<(), StoreError> {
    if context.model_policy == unleash_domain::ModelPolicy::Forbidden {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ModelCallsForbidden,
            message: "Les appels de modèle sont interdits.".into(),
        });
    }
    let human:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM principals WHERE principal_id=?1 AND principal_kind='user' AND state='active')",[context.principal_id.as_str()],|r|r.get(0))?;
    if !human {
        return Err(invalid("conversation_operator_unavailable"));
    }

    let queued_at: Option<i64> = conn
        .query_row(
            "SELECT created_at_ms FROM conversation_turns WHERE invocation_id=?1 AND state='queued'",
            [context.invocation_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if queued_at.is_some_and(|created| super::queue_deadline(context, created) <= now) {
        return Err(invalid("conversation_queue_timeout"));
    }

    let daemon = crate::commands::read_daemon_state_conn(conn)?;
    if context.authority_generation != daemon.authority_generation
        || context.daemon_epoch != daemon.daemon_epoch
        || context.deadline_ms <= now
    {
        return Err(invalid("conversation_turn_expired"));
    }
    let row:Option<(String,Option<String>,bool)>=conn.query_row(
        "SELECT c.state,c.mission_id,t.cancel_requested FROM conversation_turns t JOIN conversations c USING(conversation_id)
         WHERE t.invocation_id=?1 AND t.state IN ('queued','running')",
        [context.invocation_id.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    let Some((state, mission, cancel)) = row else {
        return Err(invalid("conversation_turn_terminal"));
    };
    if state != "open" || cancel {
        return Err(invalid("conversation_turn_cancelled"));
    }
    super::preparation::require_source_policy(conn, mission.map(|s| s.parse()).transpose()?)?;
    let current = crate::provider_profiles::resolve(
        conn,
        context.profile.profile_id,
        context.profile.profile_version,
    )?
    .ok_or_else(|| invalid("conversation_profile_unavailable"))?;
    if current.configuration_digest != context.profile_digest {
        return Err(invalid("conversation_profile_changed"));
    }
    if let Some(source) = &context.source_policy {
        super::source::validate(conn, source, context.project_id, &current)?;
    }
    let policy = crate::policies_secrets::read_policy_summary_conn(conn, context.project_id)?;
    if crate::policies_secrets::engaged_policy_digest(&policy)? != context.security_policy_digest {
        return Err(invalid("conversation_policy_changed"));
    }
    let agent_live:bool=conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM agents a JOIN sessions s ON s.agent_id=a.agent_id
        WHERE a.agent_id=?1 AND s.session_id=?2 AND a.state IN ('eligible','active') AND s.state='open')",
        params![context.agent_id.to_string(),context.session_id.to_string()],|r|r.get(0))?;
    if !agent_live {
        return Err(invalid("conversation_assistant_unavailable"));
    }
    Ok(())
}

pub(crate) fn bundle_is_active(
    conn: &Connection,
    config: &StoreConfig,
    bundle: &str,
) -> Result<Option<bool>, StoreError> {
    let turn:Option<String>=conn.query_row(
        "SELECT t.turn_id FROM conversation_turns t JOIN invocations i ON i.invocation_id=t.invocation_id WHERE i.effective_bundle_hash=?1",
        [bundle],|r|r.get(0)).optional()?;
    let Some(turn) = turn else {
        return Ok(None);
    };
    let context = read_context(
        conn,
        turn.parse().map_err(|_| invalid("invalid retained turn"))?,
    )?;
    match check_live(conn, &context, config.clock.now_ms()) {
        Ok(()) => Ok(Some(true)),
        Err(StoreError::InvalidArgument { .. } | StoreError::CapabilityDenied { .. }) => {
            Ok(Some(false))
        }
        Err(error) => Err(error),
    }
}

fn applicable_accounts(
    conn: &Connection,
    context: &ConversationTurnContext,
) -> Result<Vec<(String, String)>, StoreError> {
    let provider = serde_json::to_value(context.profile.payload.provider_kind())?
        .as_str()
        .ok_or_else(|| invalid("provider identity unavailable"))?
        .to_owned();
    let mut statement=conn.prepare(
        "SELECT account_id,scope_type FROM budget_accounts WHERE currency='USD'
        AND (scope_type='global' OR scope_type='project' AND scope_id=?1 OR scope_type='provider' AND scope_id=?2)
        ORDER BY account_id")?;
    Ok(statement
        .query_map(
            params![context.project_id.map(|p| p.to_string()), provider],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .collect::<Result<Vec<_>, _>>()?)
}

pub(crate) fn budget_proposal(
    conn: &Connection,
    config: &StoreConfig,
    context: &ConversationTurnContext,
    hash: unleash_domain::Sha256Digest,
) -> Result<Vec<BudgetReservationRequest>, StoreError> {
    let accounts = applicable_accounts(conn, context)?;
    if context.profile.payload.locality() == unleash_domain::DataLocality::LocalOnly {
        for (account, _) in accounts {
            let exhausted:bool=conn.query_row("SELECT spent_micros>limit_micros-reserved_micros FROM budget_accounts WHERE account_id=?1",[&account],|r|r.get(0))?;
            if exhausted {
                return Err(StoreError::BudgetExhausted {
                    account_id: account,
                });
            }
        }
        return Ok(Vec::new());
    }
    let Some((entry, _stale_policy)) =
        crate::provider_profiles::resolve_effective_price(conn, config, &context.profile)?
    else {
        return Err(StoreError::PricingUnknown {
            model_id: context.profile.payload.model().into(),
        });
    };
    if entry.currency != "USD" {
        return Err(StoreError::PricingUnknown {
            model_id: context.profile.payload.model().into(),
        });
    }
    let Some(input) = entry.input_micros_per_million else {
        return Err(StoreError::PricingUnknown {
            model_id: context.profile.payload.model().into(),
        });
    };
    let Some(output) = entry.output_micros_per_million else {
        return Err(StoreError::PricingUnknown {
            model_id: context.profile.payload.model().into(),
        });
    };
    if entry.valid_until_ms
        < u64::try_from(context.deadline_ms.as_i64()).map_err(|_| invalid("invalid deadline"))?
    {
        return Err(StoreError::PricingStale {
            pricing_version: context.profile_version_ref.clone(),
        });
    }
    let input_bytes = unleash_protocol::canonicalize_to_vec(&context.messages)?.len() as u128;
    let rate = [
        Some(input),
        entry.cached_input_micros_per_million,
        entry.cache_write_micros_per_million,
    ]
    .into_iter()
    .flatten()
    .max()
    .unwrap_or(input);
    let amount = (input_bytes * u128::from(rate)
        + u128::from(context.max_output_tokens) * u128::from(output))
    .div_ceil(1_000_000);
    let max_micros = MicrosAmount::new(
        u64::try_from(amount).map_err(|_| invalid("conversation_budget_overflow"))?,
    );
    if !accounts.iter().any(|a| a.1 == "global")
        || (requires_project_budget_account(context.project_id, max_micros)
            && !accounts.iter().any(|a| a.1 == "project"))
    {
        return Err(StoreError::BudgetExhausted {
            account_id: "required_conversation_budget".into(),
        });
    }
    if context
        .source_policy
        .as_ref()
        .is_some_and(|s| max_micros.as_u64() > s.limits.max_cost_microusd)
    {
        return Err(StoreError::BudgetExhausted {
            account_id: "source_role_model_policy".into(),
        });
    }
    Ok(vec![BudgetReservationRequest {
        action_id: context.action_id,
        model_id: context.profile.payload.model().into(),
        pricing_version: context.profile_version_ref.clone(),
        pricing_status: PricingCheckStatus::Valid,
        max_request_hash: hash,
        charges: accounts
            .into_iter()
            .map(|(id, _)| {
                Ok(BudgetAccountCharge {
                    account_id: id.parse()?,
                    max_micros,
                })
            })
            .collect::<Result<Vec<_>, StoreError>>()?,
    }])
}

pub(crate) fn validate_budgets(
    conn: &Connection,
    config: &StoreConfig,
    invocation: InvocationId,
    budgets: &[BudgetReservationRequest],
) -> Result<(), StoreError> {
    let Some(turn) = turn_for_invocation(conn, invocation)? else {
        return Ok(());
    };
    let context = read_context(conn, turn)?;
    check_live(conn, &context, config.clock.now_ms())?;
    let hash: String = conn.query_row(
        "SELECT context_hash FROM conversation_turns WHERE turn_id=?1",
        [turn.to_string()],
        |r| r.get(0),
    )?;
    let expected = budget_proposal(conn, config, &context, hash.parse()?)?;
    if expected != budgets {
        return Err(invalid("conversation_budget_binding_mismatch"));
    }
    if context.profile.payload.locality() == unleash_domain::DataLocality::LocalOnly {
        let server: Option<String> = conn.query_row(
            "SELECT local_server_key FROM conversation_turns WHERE turn_id=?1",
            [turn.to_string()],
            |r| r.get(0),
        )?;
        let key = server
            .ok_or_else(|| invalid("inference_locality_unknown"))?
            .parse()?;
        if crate::provider_probe_generation::placement::occupied_slots(conn, Some(key))? >= 1 {
            return Err(StoreError::CapacityBlocked(
                "Le serveur local est occupé ou son issue reste inconnue.".into(),
            ));
        }
    }
    let active:i64=conn.query_row(
        "SELECT COUNT(*) FROM conversation_turns t WHERE t.state IN ('running','outcome_unknown') AND json_extract(t.context_json,'$.profile.profile_id')=?1",
        [context.profile.profile_id.to_string()],|r|r.get(0))?;
    if u64::try_from(active).unwrap_or(u64::MAX) >= context.profile.payload.limits().max_inflight {
        return Err(StoreError::CapacityBlocked(
            "Le profil de modèle a atteint sa limite simultanée.".into(),
        ));
    }
    Ok(())
}

pub(crate) fn on_admitted(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    daemon: &DaemonStateRow,
    commit: &AdmissionCommit,
) -> Result<(), StoreError> {
    let AdmissionUnit::Invocation(invocation) = commit.unit else {
        return Ok(());
    };
    let Some(turn) = turn_for_invocation(tx, invocation)? else {
        return Ok(());
    };
    let context = read_context(tx, turn)?;
    check_live(tx, &context, now)?;
    let attempt = commit
        .attempt_id
        .ok_or_else(|| invalid("conversation_attempt_missing"))?;
    tx.execute("INSERT INTO actions(action_id,origin_kind,invocation_id,attempt_id,action_type,payload_hash,
        policy_revision,resource_lease_id,authority_generation,daemon_epoch,fence,state,reconcile_strategy,revision,created_at_ms,project_id,scope_key)
        VALUES(?1,'invocation',?2,?3,?13,?4,?5,?6,?7,?8,?9,'prepared','observe_then_decide',0,?10,?11,?12)",
        params![context.action_id.to_string(),invocation.to_string(),attempt.to_string(),
            canonical_sha256(&context)?.to_string(),integer(context.policy_revision)?,commit.lease.lease_id.to_string(),
            daemon.authority_generation.to_string(),integer(daemon.daemon_epoch.as_u64())?,integer(commit.lease.fence.as_u64())?,now.as_i64(),
            context.project_id.map(|p|p.to_string()),context.project_id.map_or_else(||"global".into(),|p|p.to_string()),
            if context.profile.payload.locality()==unleash_domain::DataLocality::LocalOnly {"model.ollama.chat"} else {"model.conversation.remote"}])?;
    let trigger: String = tx.query_row(
        "SELECT trigger_event_id FROM invocations WHERE invocation_id=?1",
        [invocation.to_string()],
        |r| r.get(0),
    )?;
    tx.execute("INSERT INTO model_calls(model_call_id,action_id,owner_kind,invocation_id,trigger_event_id,state,revision)
        VALUES(?1,?2,'invocation',?3,?4,'prepared',1)",
        params![config.id_generator.new_uuid().to_string(),context.action_id.to_string(),invocation.to_string(),trigger])?;
    tx.execute("UPDATE conversation_turns SET state='running',started_at_ms=?2 WHERE turn_id=?1 AND state='queued'",params![turn.to_string(),now.as_i64()])?;
    tx.execute(
        "UPDATE agents SET state='active',revision=revision+1 WHERE agent_id=?1",
        [context.agent_id.to_string()],
    )?;
    Ok(())
}

const fn requires_project_budget_account(
    project_id: Option<unleash_domain::ProjectId>,
    max_micros: MicrosAmount,
) -> bool {
    project_id.is_some() && max_micros.as_u64() > 0
}

fn integer(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| invalid("integer_overflow"))
}

impl crate::UnleashStore {
    /// Rank this retained turn in the common queue and atomically reserve its real attempt.
    /// No reservation is made if the common policy selects a different executor.
    /// # Errors
    /// Refuses revoked authority, expired input, unavailable pricing and stale queue snapshots.
    pub fn admit_conversation_turn<F, R>(
        &self,
        turn: uuid::Uuid,
        decide: F,
    ) -> Result<(Option<super::AdmittedConversationTurn>, R), StoreError>
    where
        F: FnOnce(
                &crate::ExecutionAdmissionSnapshot,
                AdmissionUnit,
                Vec<BudgetReservationRequest>,
            ) -> Result<(crate::AdmissionDecision, R), StoreError>
            + Send
            + 'static,
        R: Send + 'static,
    {
        let pool = self.global_execution_pool_id()?;
        let initial = self.execution_admission_snapshot(pool)?;
        let (_, inventories) = self.prepare_scheduled_assignments(pool, initial.token)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(crate::WriteCriticality::Normal,move|tx,now|{
            let context=read_context(tx,turn)?;
            check_live(tx,&context,now)?;
            let daemon=crate::commands::read_daemon_state_tx(tx)?;
            let principal="system:conversation-turn-admission";
            tx.execute("INSERT OR IGNORE INTO principals(principal_id,principal_kind,actor_id,state,created_at_ms) VALUES(?1,'system',?1,'active',?2)",
                params![principal,now.as_i64()])?;
            crate::decisions::refresh_queued_manager_wakeup_eligibility_tx(tx,&config,&daemon,now,true)?;
            let mut snapshot=crate::admission::read_snapshot(tx,&config,pool,now)?;
            let unit=AdmissionUnit::Invocation(context.invocation_id);
            let candidate=snapshot.queued.iter().find(|c|c.unit==unit)
                .ok_or_else(||invalid("conversation_turn_not_queued"))?;
            let hash:String=tx.query_row("SELECT context_hash FROM conversation_turns WHERE turn_id=?1",[turn.to_string()],|r|r.get(0))?;
            crate::admission::record_eligibility(tx,now,&crate::AdmissionEligibilityObservation{
                evidence_id:config.id_generator.new_uuid(),observer_principal_id:principal.into(),
                object_hash:hash.parse()?,unit,unit_revision:candidate.revision,
                source_revision:snapshot.source_revision,authority_generation:daemon.authority_generation,
                daemon_epoch:daemon.daemon_epoch,valid_until:context.deadline_ms,urgency:crate::AdmissionUrgency::Ordinary,
            })?;
            snapshot=crate::admission::read_snapshot(tx,&config,pool,now)?;
            let all_lack=inventories.apply(tx,&daemon,now,&mut snapshot)?;
            let proposal=budget_proposal(tx,&config,&context,hash.parse()?)?;
            let (outcome,report)=crate::admission::commit_selection(tx,&config,now,&daemon,&snapshot,all_lack,move|snap|decide(snap,unit,proposal))?;
            let admitted=match outcome {
                crate::AdmissionOutcome::Unchanged=>None,
                crate::AdmissionOutcome::Admitted(commit)=>{
                    if commit.unit!=unit {return Err(invalid("conversation_executor_cannot_claim_peer"));}
                    let receipt:String=tx.query_row("SELECT command_receipt_id FROM conversation_turns WHERE turn_id=?1",[turn.to_string()],|r|r.get(0))?;
                    Some(super::AdmittedConversationTurn{turn_id:turn,context,receipt_id:receipt.parse()?,admission:*commit})
                }
            };
            Ok((admitted,report))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::requires_project_budget_account;
    use unleash_domain::{MicrosAmount, ProjectId};

    #[test]
    fn zero_cost_project_chat_does_not_require_separate_project_budget() {
        let project = ProjectId::from_u128(0x132);
        assert!(!requires_project_budget_account(
            Some(project),
            MicrosAmount::new(0)
        ));
        assert!(requires_project_budget_account(
            Some(project),
            MicrosAmount::new(1)
        ));
        assert!(!requires_project_budget_account(
            None,
            MicrosAmount::new(500)
        ));
    }
}
