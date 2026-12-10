// SPDX-License-Identifier: Apache-2.0
//! Resolve immutable chat inputs from the authenticated conversation and exact profile.
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use unleash_domain::{
    ActionId, ActorId, AgentId, InvocationId, ManifestId, ModelPolicy, Revision, SessionId,
    Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    ConversationAssistantRequest, ReasonCode, canonical_sha256, canonicalize_to_vec,
};
use uuid::Uuid;

use super::{ConversationContextMessage, ConversationTurnContext, invalid};
use crate::{
    StoreConfig, StoreError, UnleashStore, WriteCriticality,
    conversations::{SendHumanMessageRequest, SendHumanMessageResult},
    objects::PublishedObjectReference,
    policies_secrets::{SubjectKind, ensure_subject_not_blocked_tx},
};

/// Published immutable input awaiting the atomic message and invocation transaction.
pub struct PreparedConversationTurn {
    pub(super) turn_id: Uuid,
    pub(super) context: ConversationTurnContext,
    pub(super) context_hash: Sha256Digest,
    pub(super) bundle_hash: Sha256Digest,
    pub(super) base_revision: Revision,
    pub(super) references: Vec<PublishedObjectReference>,
}

fn require_allowed(
    req: &SendHumanMessageRequest,
    request: &ConversationAssistantRequest,
) -> Result<(), StoreError> {
    if request.model_policy == ModelPolicy::Forbidden {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ModelCallsForbidden,
            message: "Les appels de modèle sont interdits pour cette question.".into(),
        });
    }
    if req.recipient_agent_id.is_some() || req.scheduled_invocation_id.is_some() {
        return Err(invalid(
            "Une réponse conversationnelle ne peut pas réaffecter un autre agent.",
        ));
    }
    if !(1..=4096).contains(&request.max_output_tokens.unwrap_or(512))
        || !(1..=60_000).contains(&request.timeout_ms.unwrap_or(60_000))
        || request.profile_version == 0
        || req.body_text.trim().is_empty()
    {
        return Err(invalid("Les bornes de la réponse demandée sont invalides."));
    }
    Ok(())
}

pub(super) fn require_source_policy(
    conn: &Connection,
    mission: Option<unleash_domain::MissionId>,
) -> Result<(), StoreError> {
    if let Some(mission) = mission {
        let forbidden:bool=conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_runs a JOIN workflow_runs w ON w.run_id=a.run_id
             WHERE w.mission_id=?1 AND a.model_policy='forbidden')",
            [mission.to_string()],|r|r.get(0))?;
        if forbidden {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::ModelCallsForbidden,
                message:
                    "La mission interdit les appels de modèle, y compris depuis sa conversation."
                        .into(),
            });
        }
    }
    Ok(())
}

pub(super) fn publish(
    store: &UnleashStore,
    turn: Uuid,
    field: &str,
    document: &Value,
) -> Result<(Sha256Digest, PublishedObjectReference), StoreError> {
    let bytes = canonicalize_to_vec(document)?;
    let hash = Sha256Digest::from_bytes(&bytes);
    let handle = store.prepare_object(crate::PrepareObjectRequest {
        object_hash: hash,
        byte_length: bytes.len() as u64,
        media_type: "application/json".into(),
        owner_kind: "conversation_turn".into(),
        owner_id: turn.to_string(),
    })?;
    let result = (|| {
        store.write_prepared_object_bytes(&handle, &bytes)?;
        store.publish_owned_object_reference(crate::PublishObjectReferenceRequest {
            pin_id: handle.pin_id.clone(),
            object_hash: hash,
            object_generation: handle.object_generation,
            owner_kind: "conversation_turn".into(),
            owner_id: turn.to_string(),
            source_field: field.into(),
        })
    })();
    if result.is_err() {
        store.release_pin(&handle.pin_id)?;
    }
    Ok((hash, result?))
}

impl UnleashStore {
    /// Resolve and publish immutable explicit history for a human-authorized assistant answer.
    /// # Errors
    /// Refuses forbidden source policy, mismatched scope, unavailable profile, active turn,
    /// oversized history and an obsolete or blocked principal.
    #[expect(
        clippy::too_many_lines,
        reason = "Retain source, profile and complete history from one consistent snapshot before publication"
    )]
    pub fn prepare_conversation_turn(
        &self,
        req: &SendHumanMessageRequest,
        request: &ConversationAssistantRequest,
    ) -> Result<PreparedConversationTurn, StoreError> {
        require_allowed(req, request)?;
        let conversation_id = req
            .conversation_id
            .ok_or_else(|| invalid("Une identité de conversation est requise."))?;
        let profile_id: Uuid = request
            .profile_id
            .parse()
            .map_err(|_| invalid("Le profil de modèle est introuvable."))?;
        let now = self.config().clock.now_ms();
        let data=self.read_snapshot(|conn,_|{
            require_human(conn,req)?;
            require_source_policy(conn,req.mission_id)?;
            let daemon=crate::commands::read_daemon_state_conn(conn)?;
            if daemon.authority_generation != req.authority_generation || daemon.mode!=unleash_domain::DaemonMode::Ready {
                return Err(StoreError::RecoveryInProgress("Le daemon n'est pas prêt pour une nouvelle réponse.".into()));
            }
            let profile=crate::provider_profiles::resolve(conn,profile_id,request.profile_version)?
                .ok_or_else(||invalid("La version du profil de modèle est introuvable."))?;
            if profile.configuration.project_id.is_some() && profile.configuration.project_id!=req.project_id {
                return Err(StoreError::NotFound("Le profil est hors de ce projet.".into()));
            }
            crate::policies_secrets::ensure_subject_not_blocked_tx(
                conn,
                crate::policies_secrets::SubjectKind::ProviderAccount,
                &profile_id.to_string(),
                req.project_id,
            )?;
            let source_policy=super::source::resolve(conn,self.config(),req,&profile)?;
            let row:Option<(i64,Option<String>,Option<String>)>=conn.query_row(
                "SELECT revision,project_id,mission_id FROM conversations WHERE conversation_id=?1",
                [conversation_id.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
            if let Some((_,project,mission))=&row
                && (project!=&req.project_id.map(|p|p.to_string()) || mission!=&req.mission_id.map(|m|m.to_string())) {
                    return Err(StoreError::NotFound("La conversation est hors du contexte demandé.".into()));
            }
            let active:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM conversation_turns WHERE conversation_id=?1 AND state IN ('queued','running'))",[conversation_id.to_string()],|r|r.get(0))?;
            if active {return Err(StoreError::ContractViolation {reason:None,message:"Une réponse est déjà en cours dans ce fil.".into()});}
            let prior:Option<(String,String)>=conn.query_row("SELECT agent_id,session_id FROM conversation_turns WHERE conversation_id=?1 ORDER BY created_at_ms,turn_id LIMIT 1",[conversation_id.to_string()],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
            let (agent_id,session_id)=if let Some((a,s))=prior {(a.parse()?,s.parse()?)} else {
                (AgentId::from_uuid(self.config().id_generator.new_uuid()),SessionId::from_uuid(self.config().id_generator.new_uuid()))
            };
            let mut messages=Vec::new();
            let mut statement=conn.prepare(
                "SELECT m.body_text,EXISTS(SELECT 1 FROM conversation_turns t WHERE t.response_message_id=m.message_id)
                 FROM conversation_messages m WHERE m.conversation_id=?1 ORDER BY m.created_at_ms,m.rowid")?;
            for row in statement.query_map([conversation_id.to_string()],|r|Ok((r.get::<_,String>(0)?,r.get::<_,bool>(1)?)))? {
                let (content,assistant)=row?;
                messages.push(ConversationContextMessage {role:if assistant {"assistant"}else{"user"}.into(),content});
            }
            messages.push(ConversationContextMessage{role:"user".into(),content:req.body_text.clone()});
            if canonicalize_to_vec(&messages)?.len()>65_536 {return Err(invalid("context_limit_exceeded"));}
            let policy=crate::policies_secrets::read_policy_summary_conn(conn,req.project_id)?;
            let security_policy_digest=crate::policies_secrets::engaged_policy_digest(&policy)?;
            let policy_revision=policy.global_policy.as_ref().map_or(0,|p|p.revision.as_u64())
                .max(policy.project_policy.as_ref().map_or(0,|p|p.revision.as_u64()));
            let scope_revision:i64=if let Some(project)=req.project_id {
                conn.query_row("SELECT revision FROM projects WHERE project_id=?1 AND state='active'",[project.to_string()],|r|r.get(0))?
            }else{
                conn.query_row("SELECT COALESCE((SELECT revision FROM settings WHERE scope_kind='user' AND scope_id='default'),0)",[],|r|r.get(0))?
            };
            Ok((daemon,profile,row.map_or(0,|r|r.0),agent_id,session_id,messages,security_policy_digest,policy_revision,scope_revision,source_policy))
        })?;
        let (
            daemon,
            profile,
            base,
            agent_id,
            session_id,
            messages,
            security_policy_digest,
            policy_revision,
            scope_revision,
            source_policy,
        ) = data;
        crate::provider_profiles::verify_configuration_objects(
            self,
            &profile.configuration,
            profile.configuration_digest,
        )?;
        let turn_id = self.config().id_generator.new_uuid();
        let context = ConversationTurnContext {
            schema_version: 1,
            conversation_id,
            invocation_id: InvocationId::from_uuid(self.config().id_generator.new_uuid()),
            agent_id,
            session_id,
            manifest_id: ManifestId::from_uuid(self.config().id_generator.new_uuid()),
            action_id: ActionId::from_uuid(self.config().id_generator.new_uuid()),
            principal_id: ActorId::new(req.sender_principal_id.clone())?,
            project_id: req.project_id,
            profile: profile.configuration.clone(),
            profile_version_ref: profile.profile_version_ref,
            profile_digest: profile.configuration_digest,
            model_policy: request.model_policy,
            messages,
            max_output_tokens: request.max_output_tokens.unwrap_or(512).min(
                source_policy
                    .as_ref()
                    .map_or(4096, |s| s.limits.max_output_tokens),
            ),
            deadline_ms: TimestampMs::new(
                now.as_i64().saturating_add(
                    i64::try_from(request.timeout_ms.unwrap_or(60_000).min(
                        source_policy.as_ref().map_or(60_000, |s| {
                            s.limits.max_duration_seconds.saturating_mul(1000)
                        }),
                    ))
                    .map_err(|_| invalid("invalid deadline"))?,
                ),
            ),
            authority_generation: daemon.authority_generation,
            daemon_epoch: daemon.daemon_epoch,
            security_policy_digest,
            source_policy,
            policy_revision,
            scope_revision: u64::try_from(scope_revision)
                .map_err(|_| invalid("invalid scope revision"))?,
        };
        let (context_hash, context_ref) =
            publish(self, turn_id, "context", &serde_json::to_value(&context)?)?;
        let bundle = json!({"schema_version":1,"kind":"conversation_assistant",
            "role_version_id":"role.conversation.assistant@1","profile":context.profile,
            "model_policy":context.model_policy,"context_hash":context_hash,"max_output_tokens":context.max_output_tokens,
            "permissions":[],"deadline_ms":context.deadline_ms});
        let (bundle_hash, bundle_ref) = match publish(self, turn_id, "bundle", &bundle) {
            Ok(value) => value,
            Err(error) => {
                self.retire_owned_object_reference(context_ref, "chat_preparation_failed")?;
                return Err(error);
            }
        };
        Ok(PreparedConversationTurn {
            turn_id,
            context,
            context_hash,
            bundle_hash,
            base_revision: Revision::new(
                u64::try_from(base).map_err(|_| invalid("invalid conversation revision"))?,
            ),
            references: vec![context_ref, bundle_ref],
        })
    }

    /// Atomically append the human message and queue its pinned assistant invocation.
    /// # Errors
    /// Refuses a stale preparation and rolls back the message if any turn invariant fails.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "Own the closed command payload at the durable command boundary"
    )]
    pub fn send_human_message_with_assistant(
        &self,
        mut req: SendHumanMessageRequest,
        request: ConversationAssistantRequest,
        policy: &'static dyn crate::decisions::DecisionProgressPolicyPort,
    ) -> Result<SendHumanMessageResult, StoreError> {
        // The explicit text turn is the sole execution caused by this command.
        req.needs_processing = false;
        let digest = canonical_sha256(
            &json!({"command_type":"SendHumanMessage","request":req,"assistant_request":request}),
        )?;
        let replay_request = req.clone();
        let req_for_replay = req.clone();
        let replay = self.execute_in_writer_tx(WriteCriticality::Normal, move |conn, _| {
            crate::conversations::check_command_replay_tx(
                conn,
                &replay_request.actor_id,
                replay_request.command_id,
                replay_request.authority_generation,
                digest,
            )
        })?;
        if replay.is_some() {
            let config = self.config().clone();
            return self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                crate::conversations::tx_send_human_message(
                    tx,
                    &config,
                    now,
                    &req_for_replay,
                    digest,
                    policy,
                    None,
                )
            });
        }
        let prepared = match self.prepare_conversation_turn(&req, &request) {
            Ok(prepared) => prepared,
            Err(original) => {
                let config = self.config().clone();
                return self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    if crate::conversations::check_command_replay_tx(
                        tx,
                        &req.actor_id,
                        req.command_id,
                        req.authority_generation,
                        digest,
                    )?
                    .is_some()
                    {
                        crate::conversations::tx_send_human_message(
                            tx, &config, now, &req, digest, policy, None,
                        )
                    } else {
                        Err(original)
                    }
                });
            }
        };
        let cleanup = prepared.references.clone();
        let config = self.config().clone();
        let result = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            crate::conversations::tx_send_human_message(
                tx,
                &config,
                now,
                &req,
                digest,
                policy,
                Some(&prepared),
            )
        });
        if result.is_err() || result.as_ref().is_ok_and(|result| result.replayed) {
            for reference in cleanup {
                self.retire_owned_object_reference(reference, "chat_preparation_failed")?;
            }
        }
        result
    }
}

pub(crate) fn insert_turn(
    tx: &Transaction<'_>,
    _config: &StoreConfig,
    now: TimestampMs,
    req: &SendHumanMessageRequest,
    result: &SendHumanMessageResult,
    prepared: &PreparedConversationTurn,
) -> Result<(), StoreError> {
    let context = &prepared.context;
    let daemon = crate::commands::read_daemon_state_conn(tx)?;
    if context.authority_generation != daemon.authority_generation
        || context.daemon_epoch != daemon.daemon_epoch
        || context.deadline_ms <= now
        || result.conversation.conversation_id != context.conversation_id
        || result.conversation.revision != prepared.base_revision.next()
    {
        return Err(invalid(
            "La conversation a changé pendant la préparation de la réponse.",
        ));
    }
    require_human(tx, req)?;
    require_source_policy(tx, req.mission_id)?;
    crate::provider_profiles::verify_secret(tx, &context.profile)?;
    let current = crate::provider_profiles::resolve(
        tx,
        context.profile.profile_id,
        context.profile.profile_version,
    )?
    .ok_or_else(|| invalid("La version du profil n'est plus disponible."))?;
    if current.configuration_digest != context.profile_digest {
        return Err(invalid("Le profil a changé."));
    }
    crate::commands::ensure_scope_not_frozen_tx(tx, req.project_id, None, None)?;
    ensure_subject_not_blocked_tx(
        tx,
        SubjectKind::Actor,
        &req.sender_principal_id,
        req.project_id,
    )?;
    let agent = context.agent_id.to_string();
    let session = context.session_id.to_string();
    tx.execute("INSERT OR IGNORE INTO agents(agent_id,level,project_id,state,revision) VALUES(?1,'N+2',?2,'eligible',1)",
        params![agent,req.project_id.map(|p|p.to_string())])?;
    tx.execute("INSERT OR IGNORE INTO sessions(session_id,agent_id,revision,state,created_at_ms) VALUES(?1,?2,0,'open',?3)",
        params![session,agent,now.as_i64()])?;
    let live:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM agents a JOIN sessions s ON s.agent_id=a.agent_id
        WHERE a.agent_id=?1 AND s.session_id=?2 AND a.state IN ('eligible','active','dormant') AND s.state='open')",
        params![agent,session],|r|r.get(0))?;
    if !live {
        return Err(invalid(
            "L'assistant de cette conversation est suspendu ou révoqué.",
        ));
    }
    tx.execute("UPDATE agents SET state='eligible',revision=revision+1 WHERE agent_id=?1 AND state='dormant'",[agent])?;
    tx.execute("INSERT INTO context_manifests(manifest_id,session_id,base_session_revision,content_hash,schema_version,created_at_ms)
        VALUES(?1,?2,(SELECT revision FROM sessions WHERE session_id=?2),?3,1,?4)",
        params![context.manifest_id.to_string(),session,prepared.context_hash.to_string(),now.as_i64()])?;
    tx.execute(
        "UPDATE sessions SET head_manifest_id=?1,revision=revision+1 WHERE session_id=?2",
        params![context.manifest_id.to_string(), session],
    )?;
    tx.execute("INSERT INTO effective_bundles(bundle_hash,schema_version,role_version_id,requested_model_profile_version_id,
        allowed_model_policy_hash,initial_context_manifest_id,scope_id,scope_revision,content_object_hash)
        VALUES(?1,1,'role.conversation.assistant@1',?2,?3,?4,?5,?6,?1)",
        params![prepared.bundle_hash.to_string(),context.profile_version_ref,
            canonical_sha256(&context.model_policy)?.to_string(),context.manifest_id.to_string(),
            req.project_id.map_or_else(||"global".into(),|p|p.to_string()),integer(context.scope_revision)?])?;
    let event = result
        .message
        .causation_event_id
        .ok_or_else(|| invalid("La cause du message est absente."))?;
    tx.execute("INSERT INTO invocations(invocation_id,agent_id,session_id,trigger_event_id,effective_bundle_hash,
        context_manifest_id,state,admission_class,revision,created_at_ms,queued_at_ms)
        VALUES(?1,?2,?3,?4,?5,?6,'queued','work',1,?7,?7)",
        params![context.invocation_id.to_string(),context.agent_id.to_string(),session,event.to_string(),
            prepared.bundle_hash.to_string(),context.manifest_id.to_string(),now.as_i64()])?;
    tx.execute("INSERT INTO conversation_turns(turn_id,conversation_id,message_id,invocation_id,agent_id,session_id,
        action_id,principal_id,command_receipt_id,authority_generation,daemon_epoch,context_json,context_hash,state,created_at_ms)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,'queued',?14)",
        params![prepared.turn_id.to_string(),context.conversation_id.to_string(),result.message.message_id.to_string(),
            context.invocation_id.to_string(),context.agent_id.to_string(),session,context.action_id.to_string(),
            req.sender_principal_id,result.receipt.receipt_id.to_string(),daemon.authority_generation.to_string(),
            integer(daemon.daemon_epoch.as_u64())?,serde_json::to_string(context)?,prepared.context_hash.to_string(),now.as_i64()])?;
    Ok(())
}

fn integer(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| invalid("integer_overflow"))
}

fn require_human(conn: &Connection, req: &SendHumanMessageRequest) -> Result<(), StoreError> {
    let human:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM principals WHERE principal_id=?1 AND actor_id=?2 AND principal_kind='user' AND state='active')",
 params![req.sender_principal_id,req.actor_id.as_str()],|r|r.get(0))?;
    if !human {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: "Seul l'opérateur humain authentifié peut activer cet interlocuteur.".into(),
        });
    }
    Ok(())
}
